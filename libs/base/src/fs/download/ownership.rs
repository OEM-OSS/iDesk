//! One immutable registration per private overwrite. Only this directory is
//! enumerated. Neither the destination nor ordinary resume files are scanned.
use super::{read_digest, sidecars, OwnedFile, StagingPair};
use hbb_common::{
    anyhow::anyhow, bail, sha2::{Digest, Sha256}, uuid::Uuid, ResultType,
};
use serde_derive::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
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

fn active_targets() -> &'static Mutex<HashSet<PathBuf>> {
    static ACTIVE: OnceLock<Mutex<HashSet<PathBuf>>> = OnceLock::new();
    ACTIVE.get_or_init(Default::default)
}

fn target_lock_path(target: &Path) -> ResultType<PathBuf> {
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
    let key = Sha256::digest(path.as_os_str().as_encoded_bytes());
    Ok(ensure_registry()?.join(format!("target-{key:x}.lock")))
}

// This file is persistent. Unlinking it on Unix could let another process
// acquire a new inode for the same target before the old lock is released.
#[derive(Debug)]
pub(super) struct TargetLock(OwnedFile);

impl TargetLock {
    pub(super) fn acquire(target: &Path) -> ResultType<Self> {
        let path = target_lock_path(target)?;
        if !active_targets().lock().unwrap_or_else(|e| e.into_inner()).insert(path.clone()) {
            bail!("Download target already in use");
        }
        match lock_file(path.clone(), false, true) {
            Ok(file) => Ok(Self(file)),
            Err(err) => {
                active_targets().lock().unwrap_or_else(|e| e.into_inner()).remove(&path);
                Err(err)
            }
        }
    }

    pub(super) fn verify(&self, target: &Path) -> ResultType<()> {
        if target_lock_path(target)? != self.0.path {
            bail!("Download target changed");
        }
        self.0.verify()
    }
}

impl Drop for TargetLock {
    fn drop(&mut self) {
        drop(self.0.file.take());
        active_targets().lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0.path);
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
            // A hard link installs the full record without replacing a stranger.
            fs::hard_link(&registration.0.path, &path)?;
            fs::remove_file(&registration.0.path)?;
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
                    let _ = recover(&entry.path());
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::download::DownloadState;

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
        let path = target_lock_path(&target).unwrap();
        assert_eq!(path, target_lock_path(&alias).unwrap());
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("target-") && name.ends_with(".lock"));
        assert_eq!(name.len(), "target-.lock".len() + 64);
        assert!(TargetLock::acquire(&alias).is_err());
        assert!(lock_file(path.clone(), false, true).is_err());
        assert!(recover(&path).is_err());
        assert!(path.is_file());
        let id = pair.target_lock.0.id;
        let independent = TargetLock::acquire(&fixture.root.join("another")).unwrap();
        drop(DownloadState::holding(pair));
        let os_only = lock_file(path.clone(), false, true).unwrap();
        assert_eq!(os_only.id, id);
        assert!(TargetLock::acquire(&target).is_err());
        drop(os_only);
        let next = TargetLock::acquire(&target).unwrap();
        assert_eq!(next.0.id, id);
        drop((next, independent));
        assert!(path.is_file());
        assert_eq!(fs::read(target).unwrap(), b"existing");
    }

    #[cfg(unix)]
    #[test]
    fn registration_never_replaces_a_preexisting_record_or_exposes_a_pending_name_to_recovery() {
        let (fixture, pair) = Fixture::new();
        let id = Uuid::new_v4();
        let path = registry().join(id.to_string());
        fs::write(&path, b"other").unwrap();
        assert!(Registration::create(id, &pair).is_err());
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
