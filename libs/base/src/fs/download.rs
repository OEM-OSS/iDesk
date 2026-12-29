use super::{
    get_string, is_write_need_confirmation, join_validated_path, validate_file_name_no_traversal,
    validate_no_symlink_components, DataSource, DataStream, DigestCheckResult, TransferJob,
};
use crate::message_proto::{
    file_transfer_send_confirm_request, FileEntry, FileTransferBlock, FileTransferDigest,
    FileTransferSendConfirmRequest, FileType,
};
use hbb_common::{anyhow::anyhow, bail, compress::decompress, log, ResultType};
use std::{
    borrow::Cow,
    convert::TryFrom,
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};
use tokio::{fs, io::AsyncWriteExt};

mod ownership;
pub use ownership::cleanup_staging;

#[derive(Default, Debug)]
pub(super) struct DownloadState {
    confirmation: Option<(i32, u32)>,
    offered_resume: Option<(i32, u64)>,
    upload_overwrite_offered: Option<i32>,
    announced: Option<Announcement>,
    active: Option<StagingPair>,
}

// Bind the source and the user's destination decision to the same file.
// The next digest may already have updated the job's generic cursor.
#[derive(Debug, Clone)]
pub(super) struct Announcement {
    file_num: i32,
    size: u64,
    modified: u64,
    content_sha256: Option<[u8; 32]>,
    target: Arc<TargetSnapshot>,
}

pub fn validate_listing(entries: &[FileEntry], peer_windows: bool) -> ResultType<()> {
    for entry in entries {
        let name = &entry.name;
        if entry.entry_type.enum_value() == Ok(FileType::DirDrive)
            && matches!(name.as_bytes(), [drive, b':'] if drive.is_ascii_alphabetic())
        {
            continue;
        }
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains('\0')
            || name.contains('/')
            || (peer_windows
                && (name.contains('\\')
                    || matches!(name.as_bytes(), [drive, b':', ..] if drive.is_ascii_alphabetic())))
        {
            bail!("invalid file name in remote directory listing: {name}");
        }
    }
    Ok(())
}

pub fn validate_download_name(path: &str, peer_windows: bool) -> ResultType<()> {
    let separator = |c| c == '/' || (peer_windows && c == '\\');
    let path = path.trim_end_matches(separator);
    validate_component(path.rsplit(separator).next().unwrap_or(""))
}

fn validate_component(name: &str) -> ResultType<()> {
    validate_file_name_no_traversal(name)?;
    if name.is_empty() || name == "." || name.contains('/') {
        bail!("invalid download file name: {name}");
    }
    #[cfg(windows)]
    if name.bytes().any(|byte| byte < 32)
        || name.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
        || name.ends_with('.')
        || name.ends_with(' ')
    {
        bail!("invalid Windows download file name: {name}");
    }
    Ok(())
}

pub(super) fn validated_target(base: &PathBuf, name: &str) -> ResultType<PathBuf> {
    if let Some(parent) = base.parent() {
        if base.as_os_str().to_string_lossy().ends_with(std::path::is_separator) {
            bail!("download destination ends with a separator");
        }
        let leaf = base
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("invalid download destination"))?;
        validate_component(leaf)?;
        validate_no_symlink_components(&parent.to_path_buf(), leaf)?;
    } else if !base.is_absolute() || name.is_empty() {
        bail!("download destination has no file name");
    }
    if !name.is_empty() {
        for component in name.split(std::path::is_separator) {
            validate_component(component)?;
        }
    }
    let target = join_validated_path(base, name)?;
    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("download file has no parent"))?;
    let leaf = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("invalid download file name"))?;
    validate_component(leaf)?;
    for suffix in ["download", "digest"] {
        validate_no_symlink_components(&parent.to_path_buf(), &format!("{leaf}.{suffix}"))?;
    }
    Ok(parent.join(leaf))
}

// Keep handles alive until publication/cancellation, including on platforms
// where the path can be replaced while a transfer is in progress.
#[derive(Debug)]
struct OwnedFile {
    path: PathBuf,
    file: Option<File>,
    id: (u64, u64),
}

#[derive(Debug)]
struct StagingPair {
    file_num: i32,
    data: OwnedFile,
    digest: OwnedFile,
    ownership: Option<ownership::Registration>,
    target_before: Arc<TargetSnapshot>,
    target_lock: ownership::TargetLock,
}

#[derive(Debug, PartialEq, Eq)]
enum TargetVersion {
    Absent,
    Directory,
    File { id: (u64, u64), size: u64, modified: SystemTime },
}

#[derive(Debug)]
struct TargetSnapshot {
    version: TargetVersion,
    // Retain the inode so unlink + recreate cannot reuse its number.
    #[cfg(unix)]
    _handle: Option<File>,
}

impl TargetSnapshot {
    fn capture(path: &Path) -> ResultType<Self> {
        let mut snapshot = Self {
            version: TargetVersion::Absent,
            #[cfg(unix)]
            _handle: None,
        };
        match path.symlink_metadata() {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(snapshot),
            Err(err) => return Err(err.into()),
            Ok(meta) if meta.is_dir() => {
                snapshot.version = TargetVersion::Directory;
                return Ok(snapshot);
            }
            Ok(meta) if !meta.is_file() => bail!(super::RESCAN),
            _ => {}
        }
        let mut options = OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.custom_flags(winapi::um::winbase::FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(path)?;
        let meta = file.metadata()?;
        snapshot.version = TargetVersion::File {
            id: identity(&file)?, size: meta.len(), modified: meta.modified()?,
        };
        #[cfg(unix)]
        {
            snapshot._handle = Some(file);
        }
        Ok(snapshot)
    }

    fn verify(&self, path: &Path) -> ResultType<()> {
        if Self::capture(path)?.version != self.version {
            bail!(super::RESCAN);
        }
        Ok(())
    }
}

fn identity(file: &File) -> ResultType<(u64, u64)> {
    let meta = file.metadata()?;
    if !meta.is_file() {
        bail!("staging path is not a regular file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.nlink() != 1 {
            bail!("hard-linked staging path");
        }
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(windows)]
    {
        use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
        use winapi::um::{
            fileapi::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
            winnt::FILE_ATTRIBUTE_REPARSE_POINT,
        };
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let info = unsafe { info.assume_init() };
        if info.nNumberOfLinks != 1 || info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            bail!("linked staging path");
        }
        Ok((
            u64::from(info.dwVolumeSerialNumber),
            u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        ))
    }
}

impl OwnedFile {
    fn open(options: &OpenOptions, path: PathBuf) -> ResultType<Self> {
        Self::new(options.open(&path)?, path)
    }

    fn new(file: File, path: PathBuf) -> ResultType<Self> {
        let id = identity(&file)?;
        Ok(Self { path, file: Some(file), id })
    }

    fn file(&self) -> ResultType<&File> {
        self.file.as_ref().ok_or_else(|| anyhow!("staging file already closed"))
    }

    fn write_digest(&self, digest: &super::FileDigest) -> ResultType<()> {
        self.file()?.write_all(&serde_json::to_vec(digest)?)?;
        Ok(())
    }

    fn close_writer(&mut self) {
        // Unix retains flock through publication or deletion. Windows must
        // release the writer even on the error paths (including FAT and SMB).
        #[cfg(windows)]
        drop(self.file.take());
    }

    fn verify(&self) -> ResultType<()> {
        if !self.path.symlink_metadata()?.is_file()
            || self.id != identity(&File::open(&self.path)?)?
        {
            bail!("staging file changed during transfer");
        }
        Ok(())
    }

    fn remove(&mut self) -> ResultType<()> {
        #[cfg(windows)]
        if self.file.is_some() {
            self.verify()?;
        }
        self.close_writer();
        self.verify()?;
        std::fs::remove_file(&self.path)?;
        Ok(())
    }
}

fn sidecars(target: &Path) -> ResultType<(PathBuf, PathBuf)> {
    let parent = target.parent().ok_or_else(|| anyhow!("missing staging directory"))?;
    let leaf = target.file_name().ok_or_else(|| anyhow!("missing staging file name"))?;
    let sibling = |suffix: &str| {
        let mut name = leaf.to_os_string();
        name.push(suffix);
        parent.join(name)
    };
    Ok((sibling(".download"), sibling(".digest")))
}

fn read_digest(file: &File) -> ResultType<super::FileDigest> {
    if file.metadata()?.len() > 1024 {
        bail!("invalid transfer metadata");
    }
    Ok(serde_json::from_reader(file.take(1025))?)
}

pub(super) fn resume_size(target: &Path, digest: &FileTransferDigest) -> ResultType<Option<u64>> {
    let Ok(hash) = <[u8; 32]>::try_from(&digest.content_sha256[..]) else {
        return Ok(None);
    };
    if digest.file_size > u64::from(u32::MAX) {
        return Ok(None);
    }
    let (data, metadata) = sidecars(target)?;
    if !data.try_exists()? || !metadata.try_exists()?
        || !data.symlink_metadata()?.is_file() || !metadata.symlink_metadata()?.is_file()
    {
        return Ok(None);
    }
    let Ok(saved) = read_digest(&File::open(metadata)?) else {
        return Ok(None);
    };
    let file = File::open(data)?;
    let len = file.metadata()?.len();
    Ok((len > 0 && len <= digest.file_size
        && saved.content_sha256 == Some(hash)
        && saved.modified == digest.last_modified && saved.size == digest.file_size
        && saved.staging_id == Some(identity(&file)?)).then_some(len))
}

impl StagingPair {
    fn open(
        target: PathBuf,
        file_num: i32,
        announcement: Option<Announcement>,
        offset: u64,
        overwrite: bool,
    ) -> ResultType<Self> {
        let (mut expected, target_before) = match announcement {
            Some(offer) if offer.file_num == file_num => (super::FileDigest {
                size: offer.size,
                modified: offer.modified,
                content_sha256: offer.content_sha256,
                staging_id: None,
            }, offer.target),
            Some(_) => bail!(super::RESCAN),
            None => (super::FileDigest::default(), Arc::new(TargetSnapshot::capture(&target)?)),
        };
        let target_lock = ownership::TargetLock::acquire(&target)?;
        target_before.verify(&target)?;
        if !overwrite && target_before.version != TargetVersion::Absent {
            bail!("Failed to save {}: overwrite requires confirmation", target.display());
        }
        let resume = offset > 0;
        let (mut staging, mut digest) = sidecars(&target)?;
        let private_id = (!resume && overwrite
            && (target.try_exists()? || staging.try_exists()? || digest.try_exists()?))
            .then(hbb_common::uuid::Uuid::new_v4);
        if let Some(id) = private_id {
            // Approval covers the destination only. Leave any interrupted
            // transfer (or ordinary file with a reserved suffix) intact.
            let unique = target.with_file_name(format!(".idesk-{id}"));
            (staging, digest) = sidecars(&unique)?;
        }
        let mut options = OpenOptions::new();
        options.read(true).write(true).create_new(!resume);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use winapi::um::winnt::{FILE_SHARE_DELETE, FILE_SHARE_READ};
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_DELETE);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW);
        }
        let mut data = OwnedFile::open(&options, staging)?;
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            if unsafe { libc::flock(data.file()?.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let err = std::io::Error::last_os_error();
                if !resume {
                    let _ = data.remove();
                }
                return Err(err.into());
            }
        }
        expected.staging_id = Some(data.id);
        let metadata = if resume {
            let file = File::open(&digest)?;
            let saved = read_digest(&file)?;
            if saved.staging_id != expected.staging_id
                || expected.content_sha256.is_none() || saved.content_sha256 != expected.content_sha256
                || saved.size != expected.size || saved.modified != expected.modified
                || offset > saved.size || offset != data.file()?.metadata()?.len()
                || target.try_exists()?
            {
                bail!("transfer changed since resume confirmation");
            }
            data.file()?.seek(SeekFrom::Start(offset))?;
            OwnedFile::new(file, digest)?
        } else {
            match OwnedFile::open(&options, digest) {
                Ok(metadata) => metadata,
                Err(err) => {
                    let _ = data.remove();
                    return Err(err);
                }
            }
        };
        let mut pair = Self {
            file_num, data, digest: metadata, ownership: None, target_before, target_lock,
        };
        if !resume {
            if let Err(err) = pair.digest.write_digest(&expected) {
                pair.discard();
                return Err(err);
            }
        }
        pair.verify()?;
        if let Some(id) = private_id {
            match ownership::Registration::create(id, &pair) {
                Ok(registration) => pair.ownership = Some(registration),
                Err(err) => {
                    pair.discard();
                    return Err(err);
                }
            }
        }
        Ok(pair)
    }

    fn close_writers(&mut self) {
        self.data.close_writer();
        self.digest.close_writer();
    }

    fn discard(&mut self) {
        #[cfg(windows)]
        if self.verify().is_err() {
            return;
        }
        self.close_writers();
        // A replaced half invalidates the pair. Check both identities, then
        // recheck each exact path immediately before removing it.
        if self.verify().is_ok() && self.data.remove().is_ok() {
            let _ = self.digest.remove();
        }
    }

    fn verify(&self) -> ResultType<()> {
        self.data.verify()?;
        self.digest.verify()
    }
}

impl DownloadState {
    pub(super) fn open(
        target: PathBuf,
        file_num: i32,
        announcement: Option<Announcement>,
        offset: u64,
        overwrite: bool,
    ) -> ResultType<Self> {
        StagingPair::open(target, file_num, announcement, offset, overwrite).map(Self::holding)
    }

    // Keep ownership across task cancellation, handle cloning and publication
    // errors, even before or after the pair belongs to the running job.
    fn holding(pair: StagingPair) -> Self {
        let mut state = Self::default();
        state.active = Some(pair);
        state
    }

    fn active_pair(&mut self) -> ResultType<&mut StagingPair> {
        self.active.as_mut().ok_or_else(|| anyhow!("Missing staging files"))
    }

    #[cfg(test)]
    pub(super) fn has_active_pair(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn cancel(&mut self) {
        self.confirmation = None;
        self.offered_resume = None;
        self.upload_overwrite_offered = None;
        self.announced = None;
        if let Some(mut pair) = self.active.take() {
            pair.discard();
        }
    }
}

impl Drop for DownloadState {
    fn drop(&mut self) {
        // Only the ordinary, deterministic pair can be resumed.
        if self.active.as_ref().is_some_and(|pair| pair.ownership.is_some()) {
            self.cancel();
        }
    }
}

impl TransferJob {
    pub(super) fn is_file_receiver(&self) -> bool {
        self.download.is_some()
    }

    pub fn download_target(&self, file_num: i32) -> ResultType<PathBuf> {
        let entry = self
            .files
            .get(file_num as usize)
            .ok_or_else(|| anyhow!("Wrong file number"))?;
        let DataSource::FilePath(base) = &self.data_source else {
            bail!("download destination is not a file path");
        };
        validated_target(base, &entry.name)
    }

    pub async fn download_digest(
        &mut self,
        can_resume: bool,
        digest: &FileTransferDigest,
    ) -> ResultType<DigestCheckResult> {
        if digest.id != self.id {
            bail!("Wrong id");
        }
        if let Some(pair) = self.download.as_ref().and_then(|state| state.active.as_ref()) {
            if pair.file_num == digest.file_num {
                bail!("Unexpected digest for an active file");
            }
            self.finish_download().await?;
        }
        let target = self.download_target(digest.file_num)?;
        let state = self.download.as_mut().ok_or_else(|| anyhow!("Missing file receiver"))?;
        state.announced = None;
        state.offered_resume = None;
        state.upload_overwrite_offered = None;
        state.confirmation = None;
        let snapshot = TargetSnapshot::capture(&target)?;
        // The wire offset is u32. Never offer a truncated restart point.
        let resume = can_resume && self.is_resume && digest.file_size <= u64::from(u32::MAX)
            && !target.try_exists()?;
        let mut result = is_write_need_confirmation(resume, &get_string(&target), digest)?;
        let (staging, metadata) = sidecars(&target)?;
        if matches!(result, DigestCheckResult::NoSuchFile)
            && (staging.try_exists()? || metadata.try_exists()?)
        {
            result = DigestCheckResult::NeedConfirm(FileTransferDigest {
                id: digest.id,
                file_num: digest.file_num,
                ..Default::default()
            });
        }
        snapshot.verify(&target)?;
        if let DigestCheckResult::NeedConfirm(info) = &result {
            // Equal size and second-resolution mtime do not prove equal content.
            if !self.is_remote {
                state.upload_overwrite_offered = Some(digest.file_num);
            }
            if resume && info.is_identical && info.transferred_size > 0 {
                state.offered_resume = Some((digest.file_num, info.transferred_size));
            }
        }
        state.announced = Some(Announcement {
            file_num: digest.file_num,
            size: digest.file_size,
            modified: digest.last_modified,
            content_sha256: <[u8; 32]>::try_from(&digest.content_sha256[..]).ok(),
            target: Arc::new(snapshot),
        });
        Ok(result)
    }

    pub(super) fn confirm_download(&mut self, request: &FileTransferSendConfirmRequest) {
        if request.id != self.id {
            return;
        }
        let Some(download) = self.download.as_mut() else {
            return;
        };
        // A delayed Skip must not withdraw the approval for an open writer.
        if download.active.is_some() {
            return;
        }
        if matches!(request.union, Some(file_transfer_send_confirm_request::Union::Skip(true))) {
            if download.announced.as_ref().is_some_and(|offer| offer.file_num != request.file_num) {
                return;
            }
            download.announced = None;
        }
        download.upload_overwrite_offered = None;
        download.confirmation = self.files.get(request.file_num as usize).and_then(|_| {
            let offset = match request.union {
                Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)) => offset,
                Some(file_transfer_send_confirm_request::Union::Skip(false)) => 0,
                _ => return None,
            };
            Some((request.file_num, offset))
        });
    }

    fn download_confirmation_offset(&self, file_num: i32) -> Option<u32> {
        let (confirmed, offset) = self.download.as_ref()?.confirmation.as_ref()?;
        (*confirmed == file_num).then_some(*offset)
    }

    async fn start_download_file(&mut self, file_num: i32) -> ResultType<()> {
        self.finish_download().await?;
        let target = self.download_target(file_num)?;
        let (staging, digest) = sidecars(&target)?;
        let mut confirmation = self.download_confirmation_offset(file_num);
        let state = self.download.as_mut().ok_or_else(|| anyhow!("Missing file receiver"))?;
        if confirmation.is_none() {
            // RustDesk 1.5.5 can start uploading immediately after the prompt.
            // Only the offered file (or a legacy upload without detection) qualifies.
            if !self.is_remote && state.confirmation.is_none()
                && (!self.enable_overwrite_detection || state.upload_overwrite_offered == Some(file_num))
            {
                confirmation = Some(0);
                state.confirmation = Some((file_num, 0));
            } else if fs::try_exists(&target).await?
                || fs::try_exists(&staging).await? || fs::try_exists(&digest).await?
            {
                bail!("Failed to save {}: overwrite requires confirmation", target.display());
            }
        }
        state.upload_overwrite_offered = None;
        let offset = u64::from(confirmation.unwrap_or(0));
        if offset > 0 && state.offered_resume.take() != Some((file_num, offset)) {
            bail!("resume offset was not offered for this transfer");
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).await?;
        }
        let announcement = state.announced.clone();
        let mut pending = tokio::task::spawn_blocking(move || {
            DownloadState::open(target, file_num, announcement, offset, confirmation == Some(0))
        }).await??;
        let file = fs::File::from_std(pending.active_pair()?.data.file()?.try_clone()?);
        state.active = pending.active.take();
        self.file_num = file_num;
        self.data_stream = Some(DataStream::FileStream(file));
        self.transferred += offset;
        self.finished_size += offset;
        Ok(())
    }

    pub(super) async fn write_download(&mut self, block: FileTransferBlock) -> ResultType<()> {
        if block.id != self.id {
            bail!("Wrong id");
        }
        if block.file_num as usize >= self.files.len() {
            bail!("Wrong file number");
        }
        let state = self.download.as_ref().ok_or_else(|| anyhow!("Missing file receiver"))?;
        if self.enable_overwrite_detection
            && state.announced.as_ref().map(|offer| offer.file_num) != Some(block.file_num)
        {
            bail!(super::RESCAN);
        }
        if state.active.as_ref().map(|pair| pair.file_num) != Some(block.file_num) {
            self.start_download_file(block.file_num).await?;
        }
        let data = if block.compressed {
            Cow::Owned(decompress(&block.data))
        } else {
            Cow::Borrowed(block.data.as_ref())
        };
        let Some(DataStream::FileStream(stream)) = self.data_stream.as_mut() else {
            bail!("download file stream is missing");
        };
        stream.write_all(&data).await?;
        stream.flush().await?;
        self.finished_size += data.len() as u64;
        self.transferred += block.data.len() as u64;
        Ok(())
    }

    async fn verify_download(
        pair: &StagingPair,
        announced: Option<&Announcement>,
        require_digest: bool,
        sync: bool,
    ) -> ResultType<()> {
        pair.verify()?;
        let file = pair.data.file()?;
        if sync {
            file.sync_all()?;
        }
        if let Some(offer) = announced {
            if offer.file_num != pair.file_num || file.metadata()?.len() != offer.size {
                bail!(super::RESCAN);
            }
            if let Some(expected) = offer.content_sha256 {
                // The shared helper hashes the entire open handle on spawn_blocking.
                // No worker can rename a file after the caller cancels publication.
                let actual = super::upload::hash_std(file.try_clone()?, offer.size).await?;
                if actual != expected {
                    bail!(super::RESCAN);
                }
            }
        } else if require_digest {
            bail!(super::RESCAN);
        }
        Ok(())
    }

    pub async fn finish_download(&mut self) -> ResultType<()> {
        let Some(state) = self.download.as_mut() else { return Ok(()) };
        let Some(pair) = state.active.take() else { return Ok(()) };
        // Keep the lock and cleanup guard local across the await. Cancellation
        // retains an ordinary resume pair and discards a private overwrite.
        drop(self.data_stream.take());
        let mut pending = DownloadState::holding(pair);
        let announced = state.announced.take();
        let confirmation = state.confirmation.take();
        state.offered_resume = None;
        let pair = pending.active_pair()?;
        Self::verify_download(
            pair, announced.as_ref(), self.enable_overwrite_detection, !self.is_remote,
        ).await?;
        let target = self.download_target(pair.file_num)?;
        if target.try_exists()? && confirmation != Some((pair.file_num, 0)) {
            bail!("Failed to save {}: overwrite requires confirmation", target.display());
        }
        pair.target_lock.verify(&target)?;
        pair.close_writers();
        pair.verify()?;
        pair.target_before.verify(&target)?;
        std::fs::rename(&pair.data.path, &target)
            .map_err(|err| anyhow!("Failed to save {}: {}", target.display(), err))?;
        // No data sidecar remains after a successful rename.
        let mut published = pending.active.take().unwrap();
        published.digest.remove()?;
        let modified = self.files[published.file_num as usize].modified_time;
        set_published_mtime(&target, modified);
        drop(published);
        Ok(())
    }
}

pub(super) fn set_published_mtime(target: &Path, modified: u64) {
    if let Err(err) = filetime::set_file_mtime(
        target,
        filetime::FileTime::from_unix_time(modified as _, 0),
    ) {
        log::warn!("Published {} but could not set modification time: {}", target.display(), err);
    }
}
