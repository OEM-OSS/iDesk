//! One immutable registration per private overwrite. Only this directory is
//! enumerated. Neither the destination nor ordinary resume files are scanned.
use super::{read_digest, sidecars, OwnedFile, StagingPair};
use hbb_common::{
    anyhow::anyhow, bail, sha2::{Digest, Sha256}, uuid::Uuid, ResultType,
};
use serde_derive::{Deserialize, Serialize};
use std::{
    collections::{hash_map::Entry, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, OnceLock},
};

const MAX_RECORD_BYTES: u64 = 256 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    nonce: String,
    directory: PathBuf,
    staging_id: (u64, u64),
    digest_id: (u64, u64),
}

// Keep the record locked through publication, even on Windows where the
// staging writer must be closed before the final rename.
#[derive(Debug)]
pub(super) struct Registration(OwnedFile);

#[cfg(not(test))]
fn registry() -> PathBuf {
    hbb_common::config::Config::path("private-transfers")
}

#[cfg(test)]
fn registry() -> PathBuf {
    static ROOT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| std::env::temp_dir().join(format!("idesk-staging-{}", Uuid::new_v4())))
        .clone()
}

fn check_directory(root: &Path) -> ResultType<()> {
    let meta = root.symlink_metadata()?;
    if !root.is_absolute() || !meta.is_dir() {
        bail!("Invalid staging registry");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o077 != 0 {
            bail!("Insecure staging registry");
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & winapi::um::winnt::FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("Invalid staging registry");
        }
    }
    Ok(())
}

fn ensure_registry() -> ResultType<PathBuf> {
    let root = registry();
    if !root.is_absolute() {
        bail!("Missing staging registry directory");
    }
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.recursive(true).create(&root)?;
    check_directory(&root)?;
    Ok(root)
}

fn locked(path: PathBuf, create: bool) -> ResultType<OwnedFile> {
    lock_file(path, create, false)
}

fn lock_file(path: PathBuf, create_new: bool, persistent: bool) -> ResultType<OwnedFile> {
    if !create_new && !persistent && !path.symlink_metadata()?.is_file() {
        bail!("Invalid staging file");
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(create_new).create(persistent);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use winapi::um::{
            winbase::FILE_FLAG_OPEN_REPARSE_POINT,
            winnt::{FILE_SHARE_DELETE, FILE_SHARE_READ},
        };
        let share = if persistent { FILE_SHARE_READ } else { FILE_SHARE_READ | FILE_SHARE_DELETE };
        options.share_mode(share)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let owned = OwnedFile::open(&options, path)?;
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        if unsafe { libc::flock(owned.file()?.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
    }
    owned.verify()?;
    Ok(owned)
}

fn normalized_target(target: &Path) -> ResultType<PathBuf> {
    let path = match target.canonicalize() {
        Ok(path) => path,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let parent = target.parent().ok_or_else(|| anyhow!("Missing target directory"))?;
            let parent = if parent.as_os_str().is_empty() { Path::new(".") } else { parent };
            let name = target.file_name().ok_or_else(|| anyhow!("Missing target name"))?;
            parent.canonicalize()?.join(name)
        }
        Err(err) => return Err(err.into()),
    };
    #[cfg(any(windows, target_os = "macos"))]
    let path = PathBuf::from(path.to_string_lossy().to_lowercase());
    Ok(path)
}

fn target_bucket(normalized: &Path) -> u8 {
    Sha256::digest(normalized.as_os_str().as_encoded_bytes())[0]
}

fn bucket_path(root: &Path, bucket: u8) -> PathBuf {
    root.join(format!("target-bucket-{bucket:02x}.lock"))
}

// A process may hold multiple distinct targets in the same bucket. Keep one
// OS handle until the last of them leaves, and never unlink the bucket inode.
#[derive(Default)]
struct TargetLocks {
    active_targets: HashSet<PathBuf>,
    buckets: HashMap<u8, (usize, OwnedFile)>,
}

fn target_locks() -> MutexGuard<'static, TargetLocks> {
    static LOCKS: OnceLock<Mutex<TargetLocks>> = OnceLock::new();
    LOCKS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

impl TargetLocks {
    fn reserve(&mut self, target: &Path, bucket: u8, path: PathBuf) -> ResultType<()> {
        if self.active_targets.contains(target) {
            bail!("Download target already in use");
        }
        match self.buckets.entry(bucket) {
            Entry::Occupied(mut entry) => {
                let (count, file) = entry.get_mut();
                if file.path != path {
                    bail!("Staging registry changed");
                }
                file.verify()?;
                *count += 1;
            }
            Entry::Vacant(entry) => {
                entry.insert((1, lock_file(path, false, true)?));
            }
        }
        self.active_targets.insert(target.to_owned());
        Ok(())
    }

    fn release(&mut self, target: &Path, bucket: u8) {
        if self.active_targets.remove(target) {
            if let Entry::Occupied(mut entry) = self.buckets.entry(bucket) {
                entry.get_mut().0 -= 1;
                if entry.get().0 == 0 {
                    entry.remove();
                }
            }
        }
    }
}

#[derive(Debug)]
pub(super) struct TargetLock {
    target: PathBuf,
    bucket: u8,
}

impl TargetLock {
    pub(super) fn acquire(target: &Path) -> ResultType<Self> {
        let target = normalized_target(target)?;
        let bucket = target_bucket(&target);
        let path = bucket_path(&ensure_registry()?, bucket);
        target_locks().reserve(&target, bucket, path)?;
        Ok(Self { target, bucket })
    }

    pub(super) fn verify(&self, target: &Path) -> ResultType<()> {
        if normalized_target(target)? != self.target {
            bail!("Download target changed");
        }
        let path = bucket_path(&ensure_registry()?, self.bucket);
        let locks = target_locks();
        let (_, file) = locks.buckets.get(&self.bucket)
            .ok_or_else(|| anyhow!("Missing target lock"))?;
        if !locks.active_targets.contains(&self.target) || file.path != path {
            bail!("Download target changed");
        }
        file.verify()
    }
}

impl Drop for TargetLock {
    fn drop(&mut self) {
        target_locks().release(&self.target, self.bucket);
    }
}

// Keep the flock on the same inode. In particular, Android must never
// attempt link(2), even if the kernel rejects the exclusive rename.
#[cfg(unix)]
fn publish_registration(pending: &OwnedFile, path: &Path) -> ResultType<()> {
    #[cfg(any(target_os = "linux", target_os = "android", target_os = "macos", target_os = "ios"))]
    {
        use std::{ffi::CString, os::unix::ffi::OsStrExt};

        let src = CString::new(pending.path.as_os_str().as_bytes())?;
        let dst = CString::new(path.as_os_str().as_bytes())?;
        // Both NUL-terminated paths live through the call. The source is
        // locked and verified, and the destination must not be replaced.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let result = unsafe {
            const RENAME_NOREPLACE: libc::c_uint = 1;
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                src.as_ptr(),
                libc::AT_FDCWD,
                dst.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        let result = unsafe {
            const RENAME_EXCL: libc::c_uint = 0x0000_0004;
            libc::renamex_np(src.as_ptr(), dst.as_ptr(), RENAME_EXCL)
        };
        if result == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        #[cfg(not(target_os = "linux"))]
        return Err(err.into());
        #[cfg(target_os = "linux")]
        if !matches!(err.raw_os_error(), Some(libc::ENOSYS | libc::EINVAL)) {
            return Err(err.into());
        }
    }

    // Other Unix systems and Linux without exclusive rename support.
    #[cfg(not(any(target_os = "android", target_os = "macos", target_os = "ios")))]
    {
        use std::os::unix::fs::MetadataExt;

        fs::hard_link(&pending.path, path)?;
        if let Err(err) = fs::remove_file(&pending.path) {
            // Restore a single link for Drop only if both names still
            // identify our locked inode. Never remove a replacement.
            let ours = |name: &Path| {
                name.symlink_metadata().is_ok_and(|m| {
                    m.is_file() && m.nlink() == 2 && (m.dev(), m.ino()) == pending.id
                })
            };
            if ours(&pending.path) && ours(path) {
                let _ = fs::remove_file(path);
            }
            return Err(err.into());
        }
        Ok(())
    }
}

impl Registration {
    pub(super) fn create(id: Uuid, pair: &StagingPair) -> ResultType<Self> {
        let root = ensure_registry()?;
        let record = Record {
            nonce: id.to_string(),
            directory: pair.data.path.parent().ok_or_else(|| anyhow!("Missing staging directory"))?
                .canonicalize()?,
            staging_id: pair.data.id,
            digest_id: pair.digest.id,
        };
        let bytes = serde_json::to_vec(&record)?;
        if bytes.len() as u64 > MAX_RECORD_BYTES {
            bail!("Staging record too large");
        }
        let path = root.join(&record.nonce);
        // Windows denies competing writers atomically on create. On Unix
        // flock follows open, so publish the name only after writing under lock.
        #[cfg(windows)]
        let registration = Self(locked(path, true)?);
        #[cfg(unix)]
        let mut registration = Self(locked(root.join(format!(".pending-{id}")), true)?);
        registration.0.file()?.write_all(&bytes)?;
        registration.0.file()?.sync_all()?;
        #[cfg(unix)]
        {
            registration.0.verify()?;
            publish_registration(&registration.0, &path)?;
            registration.0.path = path;
            registration.0.verify()?;
        }
        Ok(registration)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        let _ = self.0.remove();
    }
}

fn recover(path: &Path) -> ResultType<()> {
    let nonce = path.file_name().and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("Invalid staging record name"))?;
    let uuid = Uuid::parse_str(nonce)?;
    if uuid.get_version_num() != 4 || uuid.to_string() != nonce {
        bail!("Invalid staging record name");
    }
    let registration = locked(path.to_owned(), false)?;
    let file = registration.file()?;
    if file.metadata()?.len() > MAX_RECORD_BYTES {
        bail!("Staging record too large");
    }
    let record: Record = serde_json::from_reader(file.take(MAX_RECORD_BYTES + 1))?;
    if record.nonce != nonce || !record.directory.is_absolute()
        || record.directory.canonicalize()? != record.directory
    {
        bail!("Staging location changed");
    }
    // Derive both names from a canonical UUID. The record cannot name an
    // arbitrary file, a wildcard, or either half of a normal resume pair.
    let (data_path, digest_path) = sidecars(&record.directory.join(format!(".idesk-{nonce}")))?;
    let data = locked(data_path, false)?;
    let digest = locked(digest_path, false)?;
    if data.id != record.staging_id || digest.id != record.digest_id
        || read_digest(digest.file()?)?.staging_id != Some(data.id)
    {
        bail!("Staging ownership changed");
    }
    // Keep all three exclusive locks until removal. If the filesystem cannot
    // delete an open file, leave it in place rather than reopening a race.
    registration.verify()?;
    digest.verify()?;
    for owned in [&data, &digest, &registration] {
        owned.verify()?;
        fs::remove_file(&owned.path)?;
    }
    Ok(())
}

fn cleanup_entry(path: &Path) -> ResultType<()> {
    // Quick #80 used one empty file per SHA-256. Bucket files and partial
    // registration names must never be considered obsolete locks.
    let legacy = path.file_name().and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("target-"))
        .and_then(|name| name.strip_suffix(".lock"))
        .is_some_and(|hash| hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()));
    if !legacy {
        return recover(path);
    }
    // Keep the exclusive lock through unlink. OwnedFile::remove would release
    // it before deleting on Windows, allowing a legacy writer to race cleanup.
    let guard = locked(path.to_owned(), false)?;
    if guard.file()?.metadata()?.len() != 0 {
        bail!("Unexpected legacy lock contents");
    }
    guard.verify()?;
    fs::remove_file(&guard.path)?;
    Ok(())
}

pub fn cleanup_staging() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let root = registry();
    if !root.is_absolute() {
        return;
    }
    STARTED.call_once(move || {
        // Resolving a recorded destination on an offline share may block.
        let _ = std::thread::spawn(move || {
            if check_directory(&root).is_err() {
                return;
            }
            if let Ok(entries) = fs::read_dir(root) {
                for entry in entries.flatten() {
                    // Busy, malformed or replaced entries are left untouched.
                    let _ = cleanup_entry(&entry.path());
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::download::DownloadState;

    struct Temporary(PathBuf);

    impl Temporary {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("idesk-locks-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn collision(&self) -> (PathBuf, PathBuf, u8) {
            let mut seen = HashMap::new();
            // 257 distinct names necessarily collide in a one-byte namespace.
            for index in 0..=256 {
                let target = self.0.join(format!("item-{index}"));
                let normalized = normalized_target(&target).unwrap();
                let bucket = target_bucket(&normalized);
                assert_eq!(bucket, Sha256::digest(normalized.as_os_str().as_encoded_bytes())[0]);
                if let Some(first) = seen.insert(bucket, target.clone()) {
                    return (first, target, bucket);
                }
            }
            unreachable!()
        }
    }

    impl Drop for Temporary {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    struct Fixture {
        root: PathBuf,
        record: PathBuf,
        data: PathBuf,
        digest: PathBuf,
    }

    impl Fixture {
        fn new() -> (Self, StagingPair) {
            let root = std::env::temp_dir().join(format!("idesk-test-{}", Uuid::new_v4()));
            fs::create_dir(&root).unwrap();
            let target = root.join("destination");
            fs::write(&target, b"existing").unwrap();
            let pair = StagingPair::open(target, 7, None, 0, true).unwrap();
            let fixture = Self {
                root,
                record: pair.ownership.as_ref().unwrap().0.path.clone(),
                data: pair.data.path.clone(),
                digest: pair.digest.path.clone(),
            };
            (fixture, pair)
        }

        fn interrupt() -> Self {
            let (fixture, mut pair) = Self::new();
            // Release all OS locks but leave the registration as after a crash.
            pair.ownership.as_mut().unwrap().0.path.clear();
            drop(pair);
            assert!(fixture.record.is_file());
            fixture
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.record);
            fs::remove_dir_all(&self.root).unwrap();
        }
    }

    #[test]
    fn target_guard_excludes_process_and_os_contenders_and_reuses_the_same_inode() {
        let (fixture, pair) = Fixture::new();
        let target = fixture.root.join("destination");
        let alias = fixture.root.join(".").join("destination");
        let bucket = pair.target_lock.bucket;
        let path = bucket_path(&registry(), bucket);
        assert_eq!(normalized_target(&target).unwrap(), normalized_target(&alias).unwrap());
        assert_eq!(bucket, target_bucket(&normalized_target(&alias).unwrap()));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert_eq!(name, format!("target-bucket-{bucket:02x}.lock"));
        assert_eq!(name.len(), "target-bucket-.lock".len() + 2);
        assert!(TargetLock::acquire(&alias).is_err());
        assert!(lock_file(path.clone(), false, true).is_err());
        assert!(recover(&path).is_err());
        assert!(path.is_file());
        let id = target_locks().buckets[&bucket].1.id;
        let independent = TargetLock::acquire(&fixture.root.join("another")).unwrap();
        drop(DownloadState::holding(pair));
        let next = TargetLock::acquire(&target).unwrap();
        next.verify(&target).unwrap();
        assert_eq!(target_locks().buckets[&next.bucket].1.id, id);
        drop((next, independent));
        assert!(path.is_file());
        assert_eq!(fs::read(target).unwrap(), b"existing");
    }

    #[test]
    fn same_bucket_allows_distinct_files_but_never_substitutes_one_target_for_another() {
        let temp = Temporary::new();
        let (first, second, bucket) = temp.collision();
        let a = TargetLock::acquire(&first).unwrap();
        let b = TargetLock::acquire(&second).unwrap();
        assert_eq!((a.bucket, b.bucket), (bucket, bucket));
        a.verify(&first).unwrap();
        b.verify(&second).unwrap();
        assert!(a.verify(&second).is_err());
        assert!(TargetLock::acquire(&first).is_err());
        drop(a);
        b.verify(&second).unwrap();
        assert!(TargetLock::acquire(&second).is_err());
        assert!(TargetLock::acquire(&first).is_ok());
        assert!(lock_file(bucket_path(&registry(), bucket), false, true).is_err());
    }

    #[test]
    fn shared_bucket_releases_only_the_last_reference_and_retries_after_os_contention() {
        // Use an isolated registry so other parallel tests cannot hold this bucket.
        let temp = Temporary::new();
        let (first, second, bucket) = temp.collision();
        let path = bucket_path(&temp.0, bucket);
        let mut locks = TargetLocks::default();
        locks.reserve(&first, bucket, path.clone()).unwrap();
        let id = locks.buckets[&bucket].1.id;
        locks.reserve(&second, bucket, path.clone()).unwrap();
        assert!(locks.reserve(&second, bucket, path.clone()).is_err());
        assert_eq!(locks.buckets[&bucket].0, 2);
        assert_eq!(locks.active_targets.len(), 2);
        locks.release(&first, bucket);
        assert_eq!(locks.buckets[&bucket].0, 1);
        assert!(lock_file(path.clone(), false, true).is_err());
        locks.release(&second, bucket);
        assert!(locks.buckets.is_empty() && locks.active_targets.is_empty());
        let os_only = lock_file(path.clone(), false, true).unwrap();
        assert_eq!(os_only.id, id);
        assert!(locks.reserve(&first, bucket, path.clone()).is_err());
        assert!(locks.buckets.is_empty() && locks.active_targets.is_empty());
        drop(os_only);
        locks.reserve(&first, bucket, path.clone()).unwrap();
        assert_eq!(locks.buckets[&bucket].1.id, id);
        locks.release(&first, bucket);
        assert!(path.is_file());
    }

    #[test]
    fn cleanup_only_removes_unlocked_empty_legacy_lock_files_with_exact_names() {
        let temp = Temporary::new();
        let hex = "1a".repeat(32);
        let old = temp.0.join(format!("target-{hex}.lock"));
        let active = lock_file(old.clone(), false, true).unwrap();
        assert!(cleanup_entry(&old).is_err());
        assert!(old.is_file());
        drop(active);
        cleanup_entry(&old).unwrap();
        assert!(!old.exists());

        for name in [
            format!("target-{}.lock", &hex[..63]),
            format!("target-{hex}0.lock"),
            format!("target-{}g.lock", &hex[..63]),
            format!("target-{hex}.lock.bak"),
            format!("other-{hex}.lock"),
        ] {
            let path = temp.0.join(name);
            fs::write(&path, b"").unwrap();
            assert!(cleanup_entry(&path).is_err());
            assert!(path.is_file());
        }
        for bucket in 0..=u8::MAX {
            let path = bucket_path(&temp.0, bucket);
            assert_eq!(path, temp.0.join(format!("target-bucket-{bucket:02x}.lock")));
            fs::write(&path, b"").unwrap();
            assert!(cleanup_entry(&path).is_err());
            assert!(path.is_file());
        }
        fs::write(&old, b"unrelated data").unwrap();
        assert!(cleanup_entry(&old).is_err());
        assert_eq!(fs::read(&old).unwrap(), b"unrelated data");
        fs::write(&old, b"").unwrap();
        let other = temp.0.join("other");
        fs::hard_link(&old, &other).unwrap();
        assert!(cleanup_entry(&old).is_err());
        assert!(old.is_file() && other.is_file());
        #[cfg(unix)]
        {
            fs::remove_file(&old).unwrap();
            std::os::unix::fs::symlink(&other, &old).unwrap();
            assert!(cleanup_entry(&old).is_err());
            assert!(old.symlink_metadata().unwrap().file_type().is_symlink() && other.is_file());
        }
    }

    #[cfg(unix)]
    #[test]
    fn registration_publishes_the_locked_record_with_a_single_name() {
        use std::os::unix::fs::MetadataExt;

        let (fixture, pair) = Fixture::new();
        let owned = &pair.ownership.as_ref().unwrap().0;
        let record: Record = serde_json::from_slice(&fs::read(&fixture.record).unwrap()).unwrap();
        assert_eq!(fixture.record, registry().join(&record.nonce));
        assert_eq!((record.staging_id, record.digest_id), (pair.data.id, pair.digest.id));
        assert!(!registry().join(format!(".pending-{}", record.nonce)).exists());
        let published = fixture.record.symlink_metadata().unwrap();
        assert_eq!(published.nlink(), 1);
        assert_eq!((published.dev(), published.ino()), owned.id);
        assert!(locked(fixture.record.clone(), false).is_err());
        drop(DownloadState::holding(pair));
        assert!(!fixture.record.exists());
    }

    #[cfg(unix)]
    #[test]
    fn registration_never_replaces_a_preexisting_record_or_exposes_a_pending_name_to_recovery() {
        let (fixture, pair) = Fixture::new();
        let id = Uuid::new_v4();
        let path = registry().join(id.to_string());
        fs::write(&path, b"other").unwrap();
        let result = Registration::create(id, &pair);
        assert!(result.is_err());
        let err = result.unwrap_err();
        assert_eq!(err.downcast_ref::<std::io::Error>().unwrap().raw_os_error(), Some(libc::EEXIST));
        assert_eq!(fs::read(&path).unwrap(), b"other");
        let pending = registry().join(format!(".pending-{id}"));
        assert!(!pending.exists());
        fs::write(&pending, b"").unwrap();
        assert!(recover(&pending).is_err());
        assert!(pending.is_file() && fixture.data.is_file() && fixture.digest.is_file());
        fs::remove_file(path).unwrap();
        fs::remove_file(pending).unwrap();
        drop(DownloadState::holding(pair));
    }

    #[test]
    fn registration_lasts_through_writer_close_and_is_removed_on_cancel_and_drop() {
        for cancel in [true, false] {
            let (fixture, mut pair) = Fixture::new();
            assert_eq!(fixture.record.parent(), Some(registry().as_path()));
            assert!(recover(&fixture.record).is_err());
            pair.close_writers();
            assert!(recover(&fixture.record).is_err());
            assert!(fixture.record.exists() && fixture.data.exists() && fixture.digest.exists());
            let mut state = DownloadState::holding(pair);
            if cancel {
                state.cancel();
            }
            drop(state);
            assert!(!fixture.record.exists() && !fixture.data.exists() && !fixture.digest.exists());
            assert_eq!(fs::read(fixture.root.join("destination")).unwrap(), b"existing");
        }
    }

    #[test]
    fn recovery_removes_only_the_registered_unlocked_pair() {
        let fixture = Fixture::interrupt();
        let unregistered = fixture.root.join(format!(".idesk-{}.download", Uuid::new_v4()));
        let ordinary = fixture.root.join("destination.download");
        fs::write(&ordinary, b"resume").unwrap();
        fs::write(&unregistered, b"unregistered").unwrap();
        for path in [&fixture.data, &fixture.digest] {
            let _guard = locked(path.clone(), false).unwrap();
            assert!(recover(&fixture.record).is_err());
            assert!(fixture.record.exists() && fixture.data.exists() && fixture.digest.exists());
        }
        recover(&fixture.record).unwrap();
        assert!(!fixture.record.exists() && !fixture.data.exists() && !fixture.digest.exists());
        assert_eq!(fs::read(unregistered).unwrap(), b"unregistered");
        assert_eq!(fs::read(ordinary).unwrap(), b"resume");
        assert_eq!(fs::read(fixture.root.join("destination")).unwrap(), b"existing");
    }

    #[test]
    fn recovery_rejects_replaced_halves_forged_names_and_mismatched_staging_ids() {
        for case in ["data", "digest", "nonce", "metadata", "link"] {
            let fixture = Fixture::interrupt();
            match case {
                "data" | "digest" => {
                    let path = if case == "data" { &fixture.data } else { &fixture.digest };
                    fs::rename(path, fixture.root.join("moved")).unwrap();
                    fs::copy(fixture.root.join("moved"), path).unwrap();
                }
                "nonce" => {
                    let mut record: Record = serde_json::from_slice(&fs::read(&fixture.record).unwrap()).unwrap();
                    record.nonce = "../destination".into();
                    fs::write(&fixture.record, serde_json::to_vec(&record).unwrap()).unwrap();
                }
                "metadata" => {
                    let mut digest = read_digest(&fs::File::open(&fixture.digest).unwrap()).unwrap();
                    digest.staging_id.as_mut().unwrap().1 ^= 1;
                    fs::write(&fixture.digest, serde_json::to_vec(&digest).unwrap()).unwrap();
                }
                _ => fs::hard_link(&fixture.data, fixture.root.join("link")).unwrap(),
            }
            assert!(recover(&fixture.record).is_err(), "{}", case);
            assert!(fixture.data.exists() && fixture.digest.exists());
            assert_eq!(fs::read(fixture.root.join("destination")).unwrap(), b"existing");
        }
    }
}
