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
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};
use tokio::{fs, io::AsyncWriteExt};

#[derive(Default, Debug)]
pub(super) struct DownloadState {
    confirmation: Option<(i32, u32)>,
    offered_resume: Option<(i32, u64)>,
    upload_overwrite_offered: Option<i32>,
    announced: Option<(i32, u64)>,
    active: Option<StagingPair>,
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
        let leaf = base
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| anyhow!("invalid download destination"))?;
        validate_component(leaf)?;
        validate_no_symlink_components(&parent.to_path_buf(), leaf)?;
    } else if !base.is_absolute() || name.is_empty() {
        bail!("download destination has no file name");
    }
    for component in name.split(|c| c == '/' || (cfg!(windows) && c == '\\')) {
        if !component.is_empty() {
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
    Ok(target)
}

// Keep handles alive until publication/cancellation, including on platforms
// where the path can be replaced while a transfer is in progress.
#[derive(Debug)]
struct OwnedFile {
    path: PathBuf,
    file: File,
}

#[derive(Debug)]
struct StagingPair {
    data: OwnedFile,
    digest: OwnedFile,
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
        use winapi::um::fileapi::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION};
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::uninit();
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) } == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let info = unsafe { info.assume_init() };
        if info.nNumberOfLinks != 1 {
            bail!("hard-linked staging path");
        }
        Ok((
            u64::from(info.dwVolumeSerialNumber),
            u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow),
        ))
    }
}

impl OwnedFile {
    fn verify(&self) -> ResultType<()> {
        if !self.path.symlink_metadata()?.is_file()
            || identity(&self.file)? != identity(&File::open(&self.path)?)?
        {
            bail!("staging file changed during transfer");
        }
        Ok(())
    }

    fn remove(&self) -> ResultType<()> {
        self.verify()?;
        std::fs::remove_file(&self.path)?;
        Ok(())
    }
}

fn sidecars(target: &Path) -> (PathBuf, PathBuf) {
    (
        PathBuf::from(format!("{}.download", target.display())),
        PathBuf::from(format!("{}.digest", target.display())),
    )
}

fn read_digest(file: &File) -> ResultType<super::FileDigest> {
    if file.metadata()?.len() > 1024 {
        bail!("invalid transfer metadata");
    }
    Ok(serde_json::from_reader(file.take(1025))?)
}

pub(super) fn resume_size(target: &Path, digest: &FileTransferDigest) -> ResultType<Option<u64>> {
    let (data, metadata) = sidecars(target);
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
        && saved.modified == digest.last_modified && saved.size == digest.file_size
        && saved.staging_id == Some(identity(&file)?)).then_some(len))
}

impl StagingPair {
    fn open(
        target: PathBuf,
        mut expected: super::FileDigest,
        offset: u64,
        overwrite: bool,
    ) -> ResultType<Self> {
        let resume = offset > 0;
        let (mut staging, mut digest) = sidecars(&target);
        if !resume && overwrite && (target.try_exists()? || staging.try_exists()? || digest.try_exists()?) {
            // Approval covers the destination only. Leave any interrupted
            // transfer (or ordinary file with a reserved suffix) intact.
            let alternate = target.with_file_name(format!(".idesk-{}", hbb_common::uuid::Uuid::new_v4()));
            (staging, digest) = sidecars(&alternate);
        }
        let mut options = OpenOptions::new();
        options.write(true).create_new(!resume);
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
        let mut data = OwnedFile { file: options.open(&staging)?, path: staging };
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            if unsafe { libc::flock(data.file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                let err = std::io::Error::last_os_error();
                if !resume {
                    let _ = data.remove();
                }
                return Err(err.into());
            }
        }
        expected.staging_id = Some(identity(&data.file)?);
        let metadata = if resume {
            let file = File::open(&digest)?;
            let saved = read_digest(&file)?;
            if saved.staging_id != expected.staging_id
                || saved.size != expected.size || saved.modified != expected.modified
                || offset > saved.size || offset != data.file.metadata()?.len()
                || target.try_exists()?
            {
                bail!("transfer changed since resume confirmation");
            }
            data.file.seek(SeekFrom::Start(offset))?;
            OwnedFile { path: digest, file }
        } else {
            let mut metadata = match options.open(&digest) {
                Ok(file) => OwnedFile { path: digest, file },
                Err(err) => {
                    let _ = data.remove();
                    return Err(err.into());
                }
            };
            if let Err(err) = metadata.file.write_all(&serde_json::to_vec(&expected)?) {
                let _ = metadata.remove();
                let _ = data.remove();
                return Err(err.into());
            }
            metadata
        };
        let pair = Self { data, digest: metadata };
        pair.verify()?;
        Ok(pair)
    }

    #[cfg(windows)]
    fn close(self) -> (PathBuf, PathBuf) {
        // Drop both writers before rename/delete, including on FAT and SMB.
        (self.data.path, self.digest.path)
    }

    fn verify(&self) -> ResultType<()> {
        self.data.verify()?;
        self.digest.verify()
    }
}

impl DownloadState {
    #[cfg(test)]
    pub(super) fn has_active_pair(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn cancel(&mut self) {
        let Some(pair) = self.active.take() else { return };
        if pair.verify().is_err() {
            return;
        }
        #[cfg(windows)]
        {
            let (data, digest) = pair.close();
            if std::fs::remove_file(data).is_ok() {
                let _ = std::fs::remove_file(digest);
            }
        }
        #[cfg(unix)]
        if pair.data.remove().is_ok() {
            let _ = pair.digest.remove();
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

    pub fn download_digest(
        &mut self,
        can_resume: bool,
        digest: &FileTransferDigest,
    ) -> ResultType<DigestCheckResult> {
        if self.data_stream.is_some() {
            if self.file_num == digest.file_num {
                bail!("Unexpected digest for an active file");
            }
            self.finish_download()?;
        }
        let target = self.download_target(digest.file_num)?;
        let state = self.download.as_mut().ok_or_else(|| anyhow!("Missing file receiver"))?;
        let replay = !self.is_remote && self.is_resume && state.announced.is_none()
            && digest.file_num == self.file_num;
        state.announced = Some((digest.file_num, digest.file_size));
        state.offered_resume = None;
        state.upload_overwrite_offered = None;
        state.confirmation = None;
        // The wire offset is u32. Never offer a truncated restart point.
        let resume = can_resume && self.is_resume && digest.file_size <= u64::from(u32::MAX)
            && !target.try_exists()?;
        let mut result = is_write_need_confirmation(resume, &get_string(&target), digest)?;
        if matches!(result, DigestCheckResult::NoSuchFile)
            && (Path::new(&format!("{}.download", target.display())).try_exists()?
                || Path::new(&format!("{}.digest", target.display())).try_exists()?)
        {
            result = DigestCheckResult::NeedConfirm(FileTransferDigest {
                id: digest.id,
                file_num: digest.file_num,
                ..Default::default()
            });
        }
        if let DigestCheckResult::NeedConfirm(info) = &result {
            if replay && info.is_identical && info.transferred_size == 0 {
                // The sender can conservatively replay the last published file.
                return Ok(DigestCheckResult::IsSame);
            }
            if !self.is_remote {
                state.upload_overwrite_offered = Some(digest.file_num);
            }
            if resume && info.is_identical && info.transferred_size > 0 {
                state.offered_resume = Some((digest.file_num, info.transferred_size));
            }
        }
        Ok(result)
    }

    pub(super) fn confirm_download(&mut self, request: &FileTransferSendConfirmRequest) {
        if request.id != self.id {
            return;
        }
        let Some(download) = self.download.as_mut() else {
            return;
        };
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
        self.finish_download()?;
        let target = self.download_target(file_num)?;
        let (staging, digest) = sidecars(&target);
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
        let expected = super::FileDigest {
            size: self.digest.size,
            modified: self.digest.modified,
            staging_id: None,
        };
        let pair = tokio::task::spawn_blocking(move || {
            StagingPair::open(target, expected, offset, confirmation == Some(0))
        }).await??;
        let file = fs::File::from_std(pair.data.file.try_clone()?);
        state.active = Some(pair);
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
        if block.file_num != self.file_num || self.data_stream.is_none() {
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

    fn verify_download(&self, state: &DownloadState) -> ResultType<PathBuf> {
        let pair = state.active.as_ref().ok_or_else(|| anyhow!("Missing staging files"))?;
        let target = self.download_target(self.file_num)?;
        if target.try_exists()? && self.download_confirmation_offset(self.file_num) != Some(0) {
            bail!("Failed to save {}: overwrite requires confirmation", target.display());
        }
        pair.verify()?;
        if let Some((number, size)) = state.announced {
            if number == self.file_num && pair.data.file.metadata()?.len() != size {
                bail!(super::RESCAN);
            }
        }
        if !self.is_remote {
            pair.data.file.sync_all()?;
        }
        Ok(target)
    }

    pub fn finish_download(&mut self) -> ResultType<()> {
        let Some(state) = &self.download else { return Ok(()) };
        if self.data_stream.is_none() {
            return Ok(());
        }
        // Validate and sync while we still own both files. On failure leave
        // the interrupted pair on disk, with no live handles for cancel to use.
        let verified = self.verify_download(state);
        let stream = self.data_stream.take();
        let state = self.download.as_mut().unwrap();
        let pair = state.active.take().ok_or_else(|| anyhow!("Missing staging files"))?;
        state.confirmation = None;
        state.offered_resume = None;
        let target = verified?;
        #[cfg(windows)]
        let (staging, digest) = {
            drop(stream);
            pair.close()
        };
        #[cfg(unix)]
        let staging = &pair.data.path;
        std::fs::rename(staging, &target)
            .map_err(|err| anyhow!("Failed to save {}: {}", target.display(), err))?;
        #[cfg(windows)]
        std::fs::remove_file(digest)?;
        #[cfg(unix)]
        {
            // Retain flock until publication and metadata cleanup are complete.
            pair.digest.remove()?;
            drop(stream);
            drop(pair);
        }
        let modified = self.files[self.file_num as usize].modified_time;
        set_published_mtime(&target, modified);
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
