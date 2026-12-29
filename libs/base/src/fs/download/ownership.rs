//! One immutable registration per private overwrite. Only this directory is
//! enumerated. Neither the destination nor ordinary resume files are scanned.
use super::{read_digest, sidecars, OwnedFile, StagingPair};
use hbb_common::{anyhow::anyhow, bail, uuid::Uuid, ResultType};
use serde_derive::{Deserialize, Serialize};
use std::{
    fs::{self, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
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

fn locked(path: PathBuf, create: bool) -> ResultType<OwnedFile> {
    if !create && !path.symlink_metadata()?.is_file() {
        bail!("Invalid staging file");
    }
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(create);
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
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE)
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

impl Registration {
    pub(super) fn create(id: Uuid, pair: &StagingPair) -> ResultType<Self> {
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
        let registration = Self(locked(root.join(&record.nonce), true)?);
        registration.0.file()?.write_all(&bytes)?;
        registration.0.file()?.sync_all()?;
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
    STARTED.call_once(|| {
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fs::{download::DownloadState, FileDigest};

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
            let pair = StagingPair::open(target, 7, FileDigest::default(), 0, true).unwrap();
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
