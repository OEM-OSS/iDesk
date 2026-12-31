#[cfg(windows)]
use std::os::windows::prelude::*;
use std::{
    fmt::{Debug, Display},
    io::Cursor,
    path::{Path, PathBuf},
    sync::atomic::{AtomicI32, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde_derive::{Deserialize, Serialize};
use serde_json::json;
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufStream as TokioBufStream},
};

use crate::message_proto::*;
// https://doc.rust-lang.org/std/os/windows/fs/trait.MetadataExt.html
use hbb_common::{
    anyhow::anyhow,
    bail,
    compress::{compress, decompress},
    config::Config,
    get_version_number, ResultType,
};

static NEXT_JOB_ID: AtomicI32 = AtomicI32::new(1);

#[cfg(any(target_os = "android", test))]
pub mod android;

#[cfg(any(target_os = "android", all(test, unix)))]
mod android_transfer;

#[cfg(any(target_os = "android", all(test, unix)))]
mod android_descriptor;

pub mod download;
mod finish;
pub use finish::{FinishBoundary, FinishQueue};
use finish::FinishCancel;

pub fn parse_content_sha256(bytes: &[u8]) -> ResultType<Option<[u8; 32]>> {
    use std::convert::TryInto;
    if bytes.is_empty() {
        return Ok(None);
    }
    bytes.try_into().map(Some).map_err(|_| anyhow!(RESCAN))
}

mod upload;
#[cfg(test)]
mod upload_tests;


#[cfg(test)]
#[path = "fs/download_tests.rs"]
mod download_tests;

pub fn get_next_job_id() -> i32 {
    NEXT_JOB_ID.fetch_add(1, Ordering::SeqCst)
}

pub fn update_next_job_id(id: i32) {
    NEXT_JOB_ID.store(id, Ordering::SeqCst);
}

pub fn read_dir(path: &Path, include_hidden: bool) -> ResultType<FileDirectory> {
    list_dir(path, include_hidden, Listing::Browse)
}

#[derive(Clone, Copy, PartialEq)]
enum Listing {
    Browse,
    Recursive,
    Transfer,
}

fn list_dir(path: &Path, include_hidden: bool, listing: Listing) -> ResultType<FileDirectory> {
    let strict = listing != Listing::Browse;
    #[cfg(any(target_os = "android", test))]
    if android::is_path(path) {
        return android::read_dir(&get_string(path), include_hidden);
    }
    let mut dir = FileDirectory {
        path: get_string(path),
        ..Default::default()
    };
    #[cfg(windows)]
    if "/" == &get_string(path) {
        let drives = unsafe { winapi::um::fileapi::GetLogicalDrives() };
        for i in 0..32 {
            if drives & (1 << i) != 0 {
                let name = format!(
                    "{}:",
                    std::char::from_u32('A' as u32 + i as u32).unwrap_or('A')
                );
                dir.entries.push(FileEntry {
                    name,
                    entry_type: FileType::DirDrive.into(),
                    ..Default::default()
                });
            }
        }
        return Ok(dir);
    }
    for entry in path.read_dir()? {
        let p = match entry {
            Ok(entry) => entry.path(),
            Err(err) if strict => return Err(err.into()),
            Err(_) => continue,
        };
        let name = p
            .file_name()
            .map(|p| p.to_str().unwrap_or(""))
            .unwrap_or("")
            .to_owned();
        if name.is_empty() {
            if strict {
                bail!("unrepresentable file name");
            }
            continue;
        }
        let mut is_hidden = false;
        let meta = match std::fs::symlink_metadata(&p) {
            Ok(meta) => meta,
            Err(err) if strict => return Err(err.into()),
            Err(_) => continue,
        };
        // Use the same entries for empty directories and file manifests. Recursive
        // deletion still needs to see special files such as sockets and FIFOs.
        if listing == Listing::Transfer
            && (meta.file_type().is_symlink() || (cfg!(unix) && !meta.is_dir() && !meta.is_file()))
        {
            continue;
        }
        // docs.microsoft.com/en-us/windows/win32/fileio/file-attribute-constants
        #[cfg(windows)]
        if meta.file_attributes() & 0x2 != 0 {
            is_hidden = true;
        }
        #[cfg(not(windows))]
        if name.find('.').unwrap_or(usize::MAX) == 0 {
            is_hidden = true;
        }
        if is_hidden && !include_hidden {
            continue;
        }
        let (entry_type, size) = {
            if meta.is_dir() || (meta.file_type().is_symlink() && p.is_dir()) {
                if meta.file_type().is_symlink() {
                    (FileType::DirLink.into(), 0)
                } else {
                    (FileType::Dir.into(), 0)
                }
            } else if meta.file_type().is_symlink() {
                (FileType::FileLink.into(), 0)
            } else {
                (FileType::File.into(), meta.len())
            }
        };
        let modified_time = match meta.modified() {
            Ok(time) => time.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs(),
            Err(err) if strict && meta.is_file() => return Err(err.into()),
            Err(_) => 0,
        };
        dir.entries.push(FileEntry {
            name: get_file_name(&p),
            entry_type,
            is_hidden,
            size,
            modified_time,
            ..Default::default()
        });
    }
    Ok(dir)
}

#[inline]
pub fn get_file_name(p: &Path) -> String {
    p.file_name()
        .map(|p| p.to_str().unwrap_or(""))
        .unwrap_or("")
        .to_owned()
}

#[inline]
pub fn get_string(path: &Path) -> String {
    path.to_str().unwrap_or("").to_owned()
}

#[inline]
pub fn get_path(path: &str) -> PathBuf {
    Path::new(path).to_path_buf()
}

#[inline]
pub fn get_home_as_string() -> String {
    #[cfg(target_os = "android")]
    match android::home() {
        Ok(Some(path)) => return path,
        Ok(None) => {}
        Err(error) => {
            log::trace!("Unable to load the selected document location: {}", error);
            return android::ROOT.trim_end_matches('/').to_owned();
        }
    }
    get_string(&Config::get_home())
}

fn read_dir_recursive(
    path: &Path,
    prefix: &Path,
    include_hidden: bool,
    listing: Listing,
) -> ResultType<Vec<FileEntry>> {
    let mut files = Vec::new();
    if path.is_dir() {
        // to-do: symbol link handling, cp the link rather than the content
        // to-do: file mode, for unix
        let fd = list_dir(path, include_hidden, listing)?;
        for entry in fd.entries.iter() {
            match entry.entry_type.enum_value() {
                Ok(FileType::File) => {
                    let mut entry = entry.clone();
                    entry.name = get_string(&prefix.join(entry.name));
                    files.push(entry);
                }
                Ok(FileType::Dir) => {
                    files.extend(read_dir_recursive(
                        &path.join(&entry.name),
                        &prefix.join(&entry.name),
                        include_hidden,
                        listing,
                    )?);
                }
                _ => {}
            }
        }
        Ok(files)
    } else if prefix.as_os_str().is_empty() && path.is_file() {
        let meta = std::fs::metadata(path)?;
        let size = meta.len();
        let modified_time = meta.modified()?.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
        files.push(FileEntry {
            entry_type: FileType::File.into(),
            size,
            modified_time,
            ..Default::default()
        });
        Ok(files)
    } else {
        bail!("Not exists");
    }
}

const RESCAN: &str = "Cannot verify file list. Please rescan the directory and restart the transfer.";

pub fn get_recursive_files(path: &str, include_hidden: bool) -> ResultType<Vec<FileEntry>> {
    recursive_files(path, include_hidden, Listing::Recursive)
}

fn recursive_files(
    path: &str,
    include_hidden: bool,
    listing: Listing,
) -> ResultType<Vec<FileEntry>> {
    let scan = || {
        #[cfg(any(target_os = "android", test))]
        if android::is_path(Path::new(path)) {
            return android::recursive_files(path, include_hidden);
        }
        read_dir_recursive(&get_path(path), &get_path(""), include_hidden, listing)
    };
    let mut files = scan().map_err(|err| anyhow!("{RESCAN} {err}"))?;
    files.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(files)
}

fn read_empty_dirs_recursive(
    path: &Path,
    prefix: &Path,
    include_hidden: bool,
) -> ResultType<Vec<FileDirectory>> {
    let mut dirs = Vec::new();
    if path.is_dir() {
        // to-do: symbol link handling, cp the link rather than the content
        // to-do: file mode, for unix
        let fd = list_dir(path, include_hidden, Listing::Transfer)?;
        if fd.entries.is_empty() {
            dirs.push(fd);
        } else {
            for entry in fd.entries.iter() {
                match entry.entry_type.enum_value() {
                    Ok(FileType::Dir) => {
                        dirs.extend(read_empty_dirs_recursive(
                            &path.join(&entry.name),
                            &prefix.join(&entry.name),
                            include_hidden,
                        )?);
                    }
                    _ => {}
                }
            }
        }
        Ok(dirs)
    } else if path.is_file() {
        Ok(dirs)
    } else {
        bail!("Not exists");
    }
}

pub fn get_empty_dirs_recursive(
    path: &str,
    include_hidden: bool,
) -> ResultType<Vec<FileDirectory>> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(path)) {
        return android::empty_dirs(path, include_hidden);
    }
    read_empty_dirs_recursive(&get_path(path), &get_path(""), include_hidden)
}

#[inline]
pub fn is_file_exists(file_path: &str) -> bool {
    return Path::new(file_path).exists();
}

#[inline]
pub fn can_enable_overwrite_detection(version: i64) -> bool {
    version >= get_version_number("1.1.10")
}

#[repr(i32)]
#[derive(Copy, Clone, Serialize, Debug, PartialEq)]
pub enum JobType {
    Generic = 0,
    Printer = 1,
}

impl Default for JobType {
    fn default() -> Self {
        JobType::Generic
    }
}

impl From<JobType> for file_transfer_send_request::FileType {
    fn from(t: JobType) -> Self {
        match t {
            JobType::Generic => file_transfer_send_request::FileType::Generic,
            JobType::Printer => file_transfer_send_request::FileType::Printer,
        }
    }
}

impl From<i32> for JobType {
    fn from(value: i32) -> Self {
        match value {
            0 => JobType::Generic,
            1 => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

impl Into<i32> for JobType {
    fn into(self) -> i32 {
        self as i32
    }
}

impl JobType {
    pub fn from_proto(t: ::protobuf::EnumOrUnknown<file_transfer_send_request::FileType>) -> Self {
        match t.enum_value() {
            Ok(file_transfer_send_request::FileType::Generic) => JobType::Generic,
            Ok(file_transfer_send_request::FileType::Printer) => JobType::Printer,
            _ => JobType::Generic,
        }
    }
}

#[derive(Debug)]
pub enum DataSource {
    FilePath(PathBuf),
    MemoryCursor(Cursor<Vec<u8>>),
}

impl Default for DataSource {
    fn default() -> Self {
        DataSource::FilePath(PathBuf::new())
    }
}

impl serde::Serialize for DataSource {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            DataSource::FilePath(p) => serializer.serialize_str(p.to_str().unwrap_or("")),
            DataSource::MemoryCursor(_) => serializer.serialize_str(""),
        }
    }
}

impl Display for DataSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataSource::FilePath(p) => write!(f, "File: {}", p.to_string_lossy().to_string()),
            DataSource::MemoryCursor(_) => write!(f, "Bytes"),
        }
    }
}

impl DataSource {
    fn to_meta(&self) -> String {
        match self {
            DataSource::FilePath(p) => p.to_string_lossy().to_string(),
            DataSource::MemoryCursor(_) => "".to_string(),
        }
    }
}

enum DataStream {
    FileStream(File),
    BufStream(TokioBufStream<Cursor<Vec<u8>>>),
}

impl Debug for DataStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DataStream::FileStream(fs) => write!(f, "{:?}", fs),
            DataStream::BufStream(_) => write!(f, "BufStream"),
        }
    }
}

impl DataStream {
    async fn write_all(&mut self, buf: &[u8]) -> ResultType<()> {
        match self {
            DataStream::FileStream(fs) => fs.write_all(buf).await?,
            DataStream::BufStream(bs) => bs.write_all(buf).await?,
        }
        Ok(())
    }

    async fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            DataStream::FileStream(fs) => fs.read(buf).await,
            DataStream::BufStream(bs) => bs.read(buf).await,
        }
    }
}

#[derive(Default, Serialize, Deserialize, Debug)]
pub struct FileDigest {
    pub size: u64,
    pub modified: u64,
    #[serde(default)]
    staging_id: Option<(u64, u64)>,
    #[serde(default)]
    content_sha256: Option<[u8; 32]>,
}

#[derive(Default, Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct TransferJob {
    #[cfg(any(target_os = "android", all(test, unix)))]
    #[serde(skip)]
    document_transfer: android_transfer::DocumentTransfer,
    pub id: i32,
    pub r#type: JobType,
    pub remote: String,
    pub data_source: DataSource,
    pub show_hidden: bool,
    pub is_remote: bool,
    pub is_last_job: bool,
    pub is_resume: bool,
    pub file_num: i32,
    #[serde(skip_serializing)]
    files: Vec<FileEntry>,
    pub conn_id: i32, // server only

    #[serde(skip_serializing)]
    data_stream: Option<DataStream>,
    pub total_size: u64,
    finished_size: u64,
    transferred: u64,
    enable_overwrite_detection: bool,
    file_confirmed: bool,
    // indicating the last file is skipped
    file_skipped: bool,
    // A peer's bare Skip is not a local overwrite decision or proof of content.
    // Keep the first affected index even after later file confirmations.
    #[serde(skip)]
    unverified_skip: Option<i32>,
    // Negotiated per request. Never infer this capability from a saved job or version.
    #[serde(skip)]
    pub skip_unreadable: bool,
    #[serde(skip)]
    first_unreadable: Option<i32>,
    file_is_waiting: bool,
    default_overwrite_strategy: Option<bool>,
    #[serde(skip)]
    download: Option<download::DownloadState>,
    #[serde(skip)]
    background_finish: bool,
    #[serde(skip)]
    saved_manifest: Option<TransferManifest>,
    #[serde(skip)]
    resume_verified: bool,
    #[serde(skip)]
    resume_failed: bool,
    // Only client uploads have a peer publication acknowledgement.
    #[serde(skip)]
    upload_cursor: Option<i32>,
    #[serde(skip)]
    upload_hashes: upload::SourceHashes,
    #[serde(skip)]
    hashed_handle: Option<i32>,
    // Keep the live offer separate: computing it cannot authorize an old cursor.
    #[serde(skip)]
    offered_hash: Option<(i32, [u8; 32])>,
    #[serde(skip)]
    pending_upload_offset: Option<(i32, u64)>,
    #[serde(skip)]
    upload_check: Option<upload::Check<[u8; 32]>>,
    #[serde(skip)]
    upload_scan: Option<upload::Check<Vec<FileEntry>>>,
    // Last file with a payload, not just EOF, a resume offset or a skip.
    #[serde(skip)]
    upload_payload: Option<i32>,
    #[serde(skip)]
    awaiting_upload_done: bool,
}

// The index has meaning only within this ordered, complete snapshot.
type TransferManifest = Vec<(String, u64, u64)>;

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct TransferJobMeta {
    #[serde(default)]
    cursor_version: u8,
    #[serde(default, skip_serializing_if = "upload::SourceHashes::is_empty")]
    upload_hashes: upload::SourceHashes,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    manifest: Option<TransferManifest>,
    #[serde(default)]
    pub id: i32,
    #[serde(default)]
    pub remote: String,
    #[serde(default)]
    pub to: String,
    #[serde(default)]
    pub show_hidden: bool,
    #[serde(default)]
    pub file_num: i32,
    #[serde(default)]
    pub is_remote: bool,
}

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct RemoveJobMeta {
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub is_remote: bool,
    #[serde(default)]
    pub no_confirm: bool,
}

#[inline]
fn get_ext(name: &str) -> &str {
    if let Some(i) = name.rfind('.') {
        return &name[i + 1..];
    }
    ""
}

#[inline]
fn is_compressed_file(name: &str) -> bool {
    let compressed_exts = ["xz", "gz", "zip", "7z", "rar", "bz2", "tgz", "png", "jpg"];
    let ext = get_ext(name);
    compressed_exts.iter().any(|x| ext.eq_ignore_ascii_case(x))
}

pub fn validate_file_name_no_traversal(name: &str) -> ResultType<()> {
    if name.bytes().any(|b| b == 0) {
        bail!("file name contains null bytes");
    }
    let has_traversal = name
        .split(|c: char| c == '/' || (cfg!(windows) && c == '\\'))
        .filter(|s| !s.is_empty())
        .any(|s| s == "..");
    if has_traversal {
        bail!("path traversal detected in file name");
    }
    #[cfg(windows)]
    {
        if name.len() >= 2 {
            let bytes = name.as_bytes();
            if bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                bail!("absolute path detected in file name");
            }
        }
        if name.starts_with('/') || name.starts_with('\\') {
            bail!("absolute path detected in file name");
        }
    }
    #[cfg(not(windows))]
    if name.starts_with('/') {
        bail!("absolute path detected in file name");
    }
    Ok(())
}

fn validate_transfer_file_names(files: &[FileEntry]) -> ResultType<()> {
    // Single-file transfer may use an empty relative name, because
    // the destination file path is carried by transfer metadata.
    if files.len() == 1 && files.first().map_or(false, |f| f.name.is_empty()) {
        return Ok(());
    }
    for file in files {
        if file.name.is_empty() {
            bail!("empty file name in multi-file transfer");
        }
        validate_file_name_no_traversal(&file.name)?;
    }
    Ok(())
}

#[inline]
fn validate_fs_path_argument(path: &str, arg_name: &str) -> ResultType<()> {
    if path.is_empty() {
        bail!("{arg_name} cannot be empty");
    }
    if path.bytes().any(|b| b == 0) {
        bail!("{arg_name} contains null bytes");
    }
    Ok(())
}

fn validate_no_symlink_components(base: &PathBuf, name: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(base) {
        // Document IDs are resolved and confined to their grant by Android, not the OS filesystem.
        return Ok(());
    }
    if name.is_empty() {
        return Ok(());
    }
    let mut current = base.clone();
    for component in Path::new(name).components() {
        match component {
            std::path::Component::Normal(seg) => {
                current.push(seg);
                // Best-effort guard: path-based checks are inherently TOCTOU-prone
                // if local filesystem state changes between validation and write.
                match std::fs::symlink_metadata(&current) {
                    Ok(meta) => {
                        // This is inherent to filesystem-based checks and acknowledged as a limitation.
                        // For true protection, you'd need openat(2) / O_NOFOLLOW at write time.
                        if meta.file_type().is_symlink() {
                            bail!("symlink path component is not allowed");
                        }
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                        // Component does not exist yet, continue best-effort validation.
                    }
                    Err(err) => {
                        bail!(
                            "failed to validate path component '{}': {}",
                            current.display(),
                            err
                        );
                    }
                }
            }
            std::path::Component::CurDir => {}
            _ => {
                bail!("invalid file name component");
            }
        }
    }
    Ok(())
}

/// Validate an untrusted relative file name and existing path components before joining it.
pub fn join_validated_path(base: &PathBuf, name: &str) -> ResultType<PathBuf> {
    validate_file_name_no_traversal(name)?;
    validate_no_symlink_components(base, name)?;
    Ok(TransferJob::join(base, name))
}

impl TransferJob {
    #[allow(clippy::too_many_arguments)]
    pub fn new_write(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        enable_overwrite_detection: bool,
    ) -> Self {
        log::info!("new write {}", data_source);
        // A generic file receiver owns staging files regardless of transfer direction.
        let is_file_receiver = r#type == JobType::Generic
            && matches!(&data_source, DataSource::FilePath(_));
        #[cfg(any(target_os = "android", all(test, unix)))]
        let is_file_receiver = is_file_receiver
            && !matches!(&data_source, DataSource::FilePath(path) if android::is_path(path));
        Self {
            #[cfg(any(target_os = "android", all(test, unix)))]
            document_transfer: android_transfer::DocumentTransfer::receiver(),
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files: Vec::new(),
            total_size: 0,
            enable_overwrite_detection,
            download: is_file_receiver.then(Default::default),
            ..Default::default()
        }
    }

    pub fn with_files(mut self, files: Vec<FileEntry>) -> ResultType<Self> {
        self.set_files(files)?;
        Ok(self)
    }

    pub fn new_read(
        id: i32,
        r#type: JobType,
        remote: String,
        data_source: DataSource,
        file_num: i32,
        show_hidden: bool,
        is_remote: bool,
        enable_overwrite_detection: bool,
    ) -> ResultType<Self> {
        log::info!("new read {}", data_source);
        let (files, total_size) = match &data_source {
            DataSource::FilePath(p) => {
                let p = p.to_str().ok_or(anyhow!("Invalid path"))?;
                let files = recursive_files(p, show_hidden, Listing::Transfer)?;
                let total_size = files.iter().try_fold(0_u64, |sum, x| sum.checked_add(x.size))
                    .ok_or_else(|| anyhow!("Transfer size overflow"))?;
                (files, total_size)
            }
            DataSource::MemoryCursor(c) => (Vec::new(), c.get_ref().len() as u64),
        };
        Ok(Self {
            id,
            r#type,
            remote,
            data_source,
            file_num,
            show_hidden,
            is_remote,
            files,
            total_size,
            enable_overwrite_detection,
            ..Default::default()
        })
    }

    pub async fn get_buf_data(self) -> ResultType<Option<Vec<u8>>> {
        match self.data_stream {
            Some(DataStream::BufStream(mut bs)) => {
                bs.flush().await?;
                Ok(Some(bs.into_inner().into_inner()))
            }
            _ => Ok(None),
        }
    }

    #[inline]
    pub fn files(&self) -> &Vec<FileEntry> {
        &self.files
    }

    #[inline]
    pub fn set_files(&mut self, files: Vec<FileEntry>) -> ResultType<()> {
        if self.is_file_receiver() && !self.files.is_empty() {
            bail!("cannot replace an accepted download file list");
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_remote
            && self.r#type == JobType::Generic
            && self.is_document()
            && !self.files.is_empty()
        {
            bail!("cannot replace an accepted download file list");
        }
        if self.is_remote && self.is_resume {
            self.verify_manifest(&files)?;
        }
        validate_transfer_file_names(&files)?;
        if let DataSource::FilePath(base) = &self.data_source {
            for file in &files {
                validate_no_symlink_components(base, &file.name)?;
            }
        }
        self.total_size = files.iter().try_fold(0_u64, |sum, x| sum.checked_add(x.size))
            .ok_or_else(|| anyhow!("Transfer size overflow"))?;
        self.resume_verified = self.is_resume;
        self.files = files;
        Ok(())
    }

    #[inline]
    pub fn id(&self) -> i32 {
        self.id
    }

    #[inline]
    pub fn total_size(&self) -> u64 {
        self.total_size
    }

    #[inline]
    pub fn finished_size(&self) -> u64 {
        self.finished_size
    }

    #[inline]
    pub fn transferred(&self) -> u64 {
        self.transferred
    }

    #[inline]
    pub fn file_num(&self) -> i32 {
        self.file_num
    }

    fn resolve_entry_path(&self, base: &PathBuf, name: &str) -> Option<PathBuf> {
        if self.r#type == JobType::Generic {
            let result = if self.is_file_receiver() {
                download::validated_target(base, name)
            } else {
                join_validated_path(base, name)
            };
            match result {
                Ok(path) => Some(path),
                Err(err) => {
                    log::error!("Invalid file name in transfer job {}: {}", self.id, err);
                    None
                }
            }
        } else {
            Some(Self::join(base, name))
        }
    }

    pub async fn modify_time(&mut self) {
        if let Err(err) = self.finish_download().await {
            log::error!("Failed to finish file transfer {}: {}", self.id, err);
        }
    }

    pub async fn finish_upload_file(&mut self) -> ResultType<()> {
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.finish_document().await;
        }
        self.finish_download().await
    }

    pub fn remove_download_file(&mut self) {
        if let Some(state) = self.download.as_mut() {
            drop(self.data_stream.take());
            state.cancel();
        }
    }

    #[inline]
    pub fn set_finished_size_on_resume(&mut self) {
        if self.is_resume && self.file_num > 0 {
            let finished_size: u64 = self
                .files
                .iter()
                .take(self.file_num as usize)
                .map(|file| file.size)
                .sum();
            self.finished_size = finished_size;
        }
    }

    pub async fn write(&mut self, block: FileTransferBlock) -> ResultType<()> {
        if self.is_file_receiver() {
            return self.write_download(block).await;
        }
        if block.id != self.id {
            bail!("Wrong id");
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.write_document(block).await;
        }
        match &self.data_source {
            DataSource::FilePath(p) => {
                let file_num = block.file_num as usize;
                if file_num >= self.files.len() {
                    bail!("Wrong file number");
                }
                if file_num != self.file_num as usize || self.data_stream.is_none() {
                    if self.r#type != JobType::Printer {
                        bail!("Missing file receiver state");
                    }
                    self.file_num = block.file_num;
                    self.data_stream = Some(DataStream::FileStream(File::create(p).await?));
                }
            }
            DataSource::MemoryCursor(c) => {
                if self.data_stream.is_none() {
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(c.clone())));
                }
            }
        }
        if block.compressed {
            let tmp = decompress(&block.data);
            self.data_stream
                .as_mut()
                .ok_or(anyhow!("data stream is None"))?
                .write_all(&tmp)
                .await?;
            self.finished_size += tmp.len() as u64;
        } else {
            self.data_stream
                .as_mut()
                .ok_or(anyhow!("file is None"))?
                .write_all(&block.data)
                .await?;
            self.finished_size += block.data.len() as u64;
        }
        self.transferred += block.data.len() as u64;
        Ok(())
    }

    #[inline]
    pub fn join(p: &PathBuf, name: &str) -> PathBuf {
        if name.is_empty() {
            p.clone()
        } else {
            p.join(name)
        }
    }

    /// Open the data stream for the current file.
    /// Returns Ok(true) if job is done, Ok(false) otherwise.
    async fn open_data_stream(&mut self) -> ResultType<bool> {
        if self.resume_failed {
            bail!(RESCAN);
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return self.open_document_stream().await;
        }
        let file_num = self.file_num as usize;
        match &mut self.data_source {
            DataSource::FilePath(p) => {
                if file_num >= self.files.len() {
                    // job done
                    self.data_stream.take();
                    return Ok(true);
                };
                if self.data_stream.is_none() {
                    match File::open(Self::join(p, &self.files[file_num].name)).await {
                        Ok(file) => {
                            self.data_stream = Some(DataStream::FileStream(file));
                            self.file_confirmed = false;
                            self.file_is_waiting = false;
                        }
                        // On open error, behave the same as validation failure: advance
                        // to next file and return the error.
                        Err(err) => {
                            self.file_num += 1;
                            self.file_confirmed = false;
                            self.file_is_waiting = false;
                            return Err(err.into());
                        }
                    }
                }
            }
            DataSource::MemoryCursor(c) => {
                if self.data_stream.is_none() {
                    let mut t = std::io::Cursor::new(Vec::new());
                    std::mem::swap(&mut t, c);
                    self.data_stream = Some(DataStream::BufStream(TokioBufStream::new(t)));
                }
            }
        }
        Ok(false)
    }

    // Only skip folder entries that fail to open. An active stream, an accepted
    // offset or a hash worker still owns the current manifest entry.
    pub async fn skip_unreadable_files(&mut self) -> Vec<(i32, String)> {
        let mut skipped = Vec::new();
        if !self.skip_unreadable || self.r#type != JobType::Generic
            || self.upload_check_pending() || self.upload_scan.is_some()
            || self.pending_upload_offset.is_some() || self.data_stream.is_some()
            || self.file_is_waiting || self.file_confirmed || self.is_last_job
            || self.resume_failed || self.awaiting_upload_done()
            || (self.upload_cursor.is_some() && self.is_resume)
            || !matches!(&self.data_source, DataSource::FilePath(_))
        {
            return skipped;
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            return skipped;
        }
        while let Some(entry) = self.files.get(self.file_num as usize) {
            if entry.name.is_empty() {
                break;
            }
            let number = self.file_num;
            match self.open_data_stream().await {
                Ok(_) => break,
                Err(err) => {
                    // open_data_stream advances exactly once on an open error.
                    if self.file_num == number {
                        break;
                    }
                    self.first_unreadable.get_or_insert(number);
                    skipped.push((number, err.to_string()));
                }
            }
        }
        skipped
    }

    pub fn note_unreadable_download(&mut self, number: i32) -> Option<&str> {
        let active = self.pending_download_number();
        #[cfg(any(target_os = "android", all(test, unix)))]
        let active = active.or_else(|| self.pending_document_number());
        if !self.is_remote || self.r#type != JobType::Generic || number < 0
            || self.download_error_number(number, false) != number
            || active == Some(number)
            || (self.enable_overwrite_detection && self.download_error_number(number, true) == number)
        {
            return None;
        }
        let entry = self.files.get(number as usize)?;
        if entry.name.is_empty() {
            return None;
        }
        self.first_unreadable.get_or_insert(number);
        Some(&entry.name)
    }

    /// Get current file's digest (last_modified, file_size) for overwrite detection.
    async fn get_current_digest(&self) -> ResultType<(u64, u64)> {
        let meta = match self.data_stream.as_ref().ok_or(anyhow!("file is None"))? {
            DataStream::FileStream(file) => file.metadata().await?,
            DataStream::BufStream(_) => bail!("No digest for buf stream"),
        };
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() && !meta.is_file() {
            // A pipe has no seekable content or usable stat size.
            let entry = self.files.get(self.file_num as usize).ok_or_else(|| anyhow!(RESCAN))?;
            return Ok((0, entry.size));
        }
        let last_modified = meta
            .modified()?
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Ok((last_modified, meta.len()))
    }

    async fn init_data_stream(&mut self, stream: &mut hbb_common::Stream) -> ResultType<()> {
        if let Some(digest) = self.poll_read_digest().await? {
            let mut msg = Message::new();
            let mut resp = FileResponse::new();
            resp.set_digest(digest);
            msg.set_file_response(resp);
            stream.send(&msg).await?;
        }
        Ok(())
    }

    // Network and CM timers both poll without waiting for a whole-file hash.
    // No caller may read the shared handle until its worker has rewound it.
    pub async fn poll_read_digest(&mut self) -> ResultType<Option<FileTransferDigest>> {
        if self.open_data_stream().await? {
            return Ok(None);
        }
        let detect = self.r#type == JobType::Generic && self.enable_overwrite_detection;
        if (detect || self.upload_cursor.is_some()) && !self.prepare_upload_handle().await? {
            return Ok(None);
        }
        if !detect || self.file_confirmed() || self.file_is_waiting() {
            return Ok(None);
        }
        let (last_modified, file_size) = self.get_current_digest().await?;
        let entry = self.files.get(self.file_num as usize).ok_or_else(|| anyhow!(RESCAN))?;
        if (last_modified, file_size) != (entry.modified_time, entry.size) {
            bail!(RESCAN);
        }
        let hash = self.current_source_hash();
        let digest = FileTransferDigest {
            id: self.id,
            file_num: self.file_num,
            last_modified,
            file_size,
            content_sha256: hash.map(|bytes| bytes.to_vec().into()).unwrap_or_default(),
            is_resume: self.is_resume && hash.is_some()
                && (self.upload_cursor.is_none() || self.can_resume_upload(self.file_num)),
            ..Default::default()
        };
        self.set_file_is_waiting(true);
        Ok(Some(digest))
    }

    // Existing unit fixtures wait for one complete offer rather than ticking
    // the network or connection manager timer themselves.
    #[cfg(test)]
    async fn init_data_stream_for_cm(&mut self) -> ResultType<Option<(u64, u64)>> {
        loop {
            let digest = self.poll_read_digest().await?;
            if !self.upload_check_pending() {
                return Ok(digest.map(|d| (d.last_modified, d.file_size)));
            }
            self.finish_upload_check().await?;
        }
    }

    pub async fn read(&mut self) -> ResultType<Option<FileTransferBlock>> {
        if self.resume_failed {
            bail!(RESCAN);
        }
        if self.r#type == JobType::Generic {
            if self.enable_overwrite_detection && !self.file_confirmed() {
                return Ok(None);
            }
        }

        if (self.upload_cursor.is_some() || self.pending_upload_offset.is_some())
            && self.hashed_handle != Some(self.file_num) && self.data_stream.is_some()
        {
            if self.bind_upload_handle().await.is_err() {
                self.resume_failed = true;
                bail!(RESCAN);
            }
        }
        if let Some((number, offset)) = self.pending_upload_offset.take() {
            if number != self.file_num || self.hashed_handle != Some(number)
                || self.seek_stream(number as usize, offset).await.is_err()
            {
                self.resume_failed = true;
                bail!(RESCAN);
            }
        }
        let file_num = self.file_num as usize;
        let name = match &self.data_source {
            DataSource::FilePath(p) => {
                if file_num >= self.files.len() {
                    self.data_stream.take();
                    return Ok(None);
                };
                if self.files.len() == 1 && self.files[file_num].name.is_empty() {
                    p.file_name()
                        .map(|p| p.to_str().unwrap_or(""))
                        .unwrap_or("")
                } else {
                    &self.files[file_num].name
                }
            }
            DataSource::MemoryCursor(..) => "",
        };
        const BUF_SIZE: usize = 128 * 1024;
        let mut buf: Vec<u8> = vec![0; BUF_SIZE];
        let mut compressed = false;
        let mut offset: usize = 0;
        loop {
            match self
                .data_stream
                .as_mut()
                .ok_or(anyhow!("data stream is None"))?
                .read(&mut buf[offset..])
                .await
            {
                Err(err) => {
                    self.file_num += 1;
                    self.data_stream = None;
                    self.file_confirmed = false;
                    self.file_is_waiting = false;
                    #[cfg(any(target_os = "android", all(test, unix)))]
                    if self.is_document() {
                        self.fail_document_read(err.to_string());
                    }
                    return Err(err.into());
                }
                Ok(n) => {
                    offset += n;
                    if n == 0 || offset == BUF_SIZE {
                        break;
                    }
                }
            }
        }
        unsafe { buf.set_len(offset) };
        if offset == 0 {
            #[cfg(any(target_os = "android", all(test, unix)))]
            if self.is_document() {
                self.finish_document_read().await?;
            }
            if matches!(self.data_source, DataSource::MemoryCursor(_)) {
                self.data_stream.take();
                return Ok(None);
            }
            self.file_num += 1;
            self.data_stream = None;
            self.file_confirmed = false;
            self.file_is_waiting = false;
        } else {
            if self.upload_cursor.is_some() {
                self.upload_payload = Some(self.file_num);
            }
            self.finished_size += offset as u64;
            if matches!(self.data_source, DataSource::FilePath(_)) && !is_compressed_file(name) {
                let tmp = compress(&buf);
                if tmp.len() < buf.len() {
                    buf = tmp;
                    compressed = true;
                }
            }
            self.transferred += buf.len() as u64;
        }
        Ok(Some(FileTransferBlock {
            id: self.id,
            file_num: file_num as _,
            data: buf.into(),
            compressed,
            ..Default::default()
        }))
    }

    pub fn set_overwrite_strategy(&mut self, overwrite_strategy: Option<bool>) {
        self.default_overwrite_strategy = overwrite_strategy;
    }

    pub fn default_overwrite_strategy(&self) -> Option<bool> {
        self.default_overwrite_strategy
    }

    pub fn set_file_confirmed(&mut self, file_confirmed: bool) {
        log::info!("id: {}, file_confirmed: {}", self.id, file_confirmed);
        self.file_confirmed = file_confirmed;
        self.file_skipped = false;
    }

    pub fn set_file_is_waiting(&mut self, file_is_waiting: bool) {
        self.file_is_waiting = file_is_waiting;
    }

    #[inline]
    pub fn file_is_waiting(&self) -> bool {
        self.file_is_waiting
    }

    #[inline]
    pub fn file_confirmed(&self) -> bool {
        self.file_confirmed
    }

    /// Indicating whether the last file is skipped
    #[inline]
    pub fn file_skipped(&self) -> bool {
        self.file_skipped
    }

    /// Indicating whether the whole task is skipped
    #[inline]
    pub fn job_skipped(&self) -> bool {
        self.file_skipped() && self.files.len() == 1
    }

    /// Check whether the job is completed after `read` returns `None`
    /// This is a helper function which gives additional lifecycle when the job reads `None`.
    /// If returns `true`, it means we can delete the job automatically. `False` otherwise.
    ///
    /// [`Note`]
    /// Conditions:
    /// 1. Files are not waiting for confirmation by peers.
    #[inline]
    pub fn job_completed(&self) -> bool {
        // has no error, Condition 2
        !self.upload_check_pending()
            && (!self.enable_overwrite_detection || (!self.file_confirmed && !self.file_is_waiting))
    }

    /// At completion the cursor can be past the end of the list. Report the
    /// first unverified peer skip even if later files were sent successfully.
    pub fn terminal_error_file_num(&self) -> i32 {
        self.unverified_skip.unwrap_or(self.file_num())
    }

    /// Get job error message, useful for getting status when job had finished
    pub fn job_error(&self) -> Option<String> {
        if self.unverified_skip.is_some() || self.resume_failed
            || (self.is_resume && self.is_remote && !self.resume_verified)
        {
            return Some(RESCAN.to_owned());
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if let Some(error) = &self.document_transfer.error {
            return Some(error.clone());
        }
        if self.job_skipped() {
            return Some("skipped".to_string());
        }
        None
    }

    pub fn set_file_skipped(&mut self) -> bool {
        log::debug!("skip file {} in job {}", self.file_num, self.id);
        self.upload_check.take();
        self.pending_upload_offset = None;
        self.data_stream.take();
        self.set_file_confirmed(false);
        self.set_file_is_waiting(false);
        self.file_num += 1;
        self.file_skipped = true;
        true
    }

    async fn set_stream_offset(&mut self, file_num: usize, offset: u64) -> ResultType<()> {
        if !self.enable_overwrite_detection {
            bail!(RESCAN);
        }
        let entry = self.files.get(file_num).ok_or_else(|| anyhow!(RESCAN))?;
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() && entry.modified_time == 0 {
            // The SAF implementation reports the provider-specific reason.
            return self.seek_stream(file_num, offset).await;
        }
        if !self.file_is_waiting() || self.file_confirmed()
            || self.current_source_hash().is_none()
            || (self.upload_cursor.is_some() && !self.can_resume_upload(self.file_num))
            || entry.size > u64::from(u32::MAX)
            || offset > entry.size || self.get_current_digest().await? != (entry.modified_time, entry.size)
        {
            bail!(RESCAN);
        }
        // A second hash on this same handle detects edits made while the peer
        // was choosing its offset, even when size and mtime were preserved.
        self.hashed_handle = None;
        self.pending_upload_offset = Some((self.file_num, offset));
        Ok(())
    }

    async fn seek_stream(&mut self, file_num: usize, offset: u64) -> ResultType<()> {
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() {
            if let Err(error) = self.seek_document(offset).await {
                self.fail_document_read(error.to_string());
                return Err(error);
            }
            return Ok(());
        }
        let entry = self.files.get(file_num).ok_or_else(|| anyhow!(RESCAN))?;
        let DataSource::FilePath(base) = &self.data_source else { bail!(RESCAN) };
        self.resolve_entry_path(base, &entry.name).ok_or_else(|| anyhow!(RESCAN))?;
        if !self.file_is_waiting() || offset > entry.size
            || self.get_current_digest().await? != (entry.modified_time, entry.size)
        {
            bail!(RESCAN);
        }
        // Seek the same handle that supplied the digest. Reopening a path can
        // switch to a different file between the offer and its confirmation.
        let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() else {
            bail!(RESCAN);
        };
        if file.seek(std::io::SeekFrom::Start(offset)).await? != offset {
            bail!(RESCAN);
        }
        self.transferred += offset;
        self.finished_size += offset;
        Ok(())
    }

    pub async fn confirm(&mut self, r: &FileTransferSendConfirmRequest) -> bool {
        if self.resume_failed {
            return false;
        }
        #[cfg(any(target_os = "android", all(test, unix)))]
        if self.is_document() && self.document_transfer.receiver {
            return self.confirm_document(r);
        }
        if self.is_file_receiver() {
            self.confirm_download(r);
            return true;
        }
        if self.r#type == JobType::Generic && self.enable_overwrite_detection
            && (!self.file_is_waiting() || self.file_confirmed())
        {
            // Ignore duplicate or early confirmations, including during hashing.
            return true;
        }
        if self.file_num() != r.file_num {
            // This branch will always be hit if:
            // 1. `confirm()` is called in `ui_cm_interface.rs`
            // 2. Not resuming
            //
            // It is ok. Because `confirm()` in `ui_cm_interface.rs` is only used for resuming.
            log::info!("file num truncated, ignoring");
        } else {
            match r.union {
                Some(file_transfer_send_confirm_request::Union::Skip(s)) => {
                    if s {
                        self.set_file_skipped();
                    } else {
                        self.set_file_confirmed(true);
                    }
                }
                Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)) => {
                    if offset > 0 && self.set_stream_offset(r.file_num as usize, u64::from(offset)).await.is_err() {
                        self.resume_failed = true;
                        return false;
                    }
                    self.set_file_confirmed(true);
                }
                _ => {}
            }
            if self.enable_overwrite_detection && self.file_confirmed() && self.upload_cursor.is_some() {
                if let Some(hash) = self.current_source_hash() {
                    self.upload_hashes.insert(self.file_num, hash);
                }
            }
        }
        true
    }

    // Flutter and Sciter can both reassign job IDs. Match the original
    // endpoints and direction, and fail closed on ambiguous saved state.
    pub fn stage_resume(&mut self, saved: &[String]) -> ResultType<()> {
        let local = self.data_source.to_meta();
        let mut matches = saved.iter()
            .filter_map(|s| serde_json::from_str::<TransferJobMeta>(s).ok())
            .filter(|m| m.remote == self.remote && m.to == local
                && m.is_remote == self.is_remote && m.show_hidden == self.show_hidden
                && m.file_num == self.file_num);
        let meta = matches.next().ok_or_else(|| anyhow!(RESCAN))?;
        if self.file_num < 0 || matches.next().is_some() {
            bail!(RESCAN);
        }
        // Old upload cursors could advance past an unpublished file. Never
        // upgrade an unsafe saved row just because the UI saved it again.
        if !self.is_remote && meta.cursor_version < 2 && self.file_num > 0 {
            bail!(RESCAN);
        }
        if !self.is_remote && meta.cursor_version == 2 {
            self.upload_hashes = meta.upload_hashes;
        }
        self.saved_manifest = meta.manifest;
        self.is_last_job = true;
        Ok(())
    }

    fn verify_manifest(&self, files: &[FileEntry]) -> ResultType<()> {
        let Some(saved) = &self.saved_manifest else {
            // Old single-file jobs have no directory cursor to skip.
            if self.file_num == 0 && files.len() == 1 && files[0].name.is_empty() {
                return Ok(());
            }
            bail!(RESCAN);
        };
        if self.file_num as usize > files.len() || saved.len() != files.len()
            || !saved.iter().zip(files).all(|((path, size, mtime), file)| {
                path == &file.name && *size == file.size && *mtime == file.modified_time
            })
        {
            bail!(RESCAN);
        }
        Ok(())
    }

    pub fn track_upload(mut self) -> Self {
        if self.r#type == JobType::Generic {
            self.upload_cursor = Some(self.file_num);
        }
        self
    }

    // Older receivers can answer B's digest while A is still staged. Only
    // after B's data and EOF precede a reply to C can we forget A. Keep B
    // itself for replay, even across any number of skipped or empty files.
    // A failed send stops the read loop before it can offer the next digest.
    pub fn acknowledge_upload_digest(&mut self, file_num: i32) -> bool {
        if self.upload_cursor.is_some() {
            if !self.file_is_waiting || self.file_confirmed || file_num != self.file_num {
                return false;
            }
            if let Some(sent) = self.upload_payload {
                if sent < file_num {
                    self.upload_cursor = Some(sent);
                    self.upload_hashes.retain(|number, _| *number >= sent);
                }
            }
        }
        true
    }

    /// Ignore stale responses, but stop the transfer if an accepted seek fails.
    pub async fn confirm_upload_response(&mut self, response: &FileTransferSendConfirmRequest) -> bool {
        if response.id != self.id || response.union.is_none()
            || !self.acknowledge_upload_digest(response.file_num)
        {
            return true;
        }
        if !self.confirm(response).await {
            return false;
        }
        if matches!(response.union, Some(file_transfer_send_confirm_request::Union::Skip(true)))
            && self.file_skipped() && self.file_num == response.file_num.saturating_add(1)
        {
            self.unverified_skip.get_or_insert(response.file_num);
        }
        true
    }

    pub fn awaiting_upload_done(&self) -> bool {
        self.awaiting_upload_done
    }

    fn mark_done_sent(&mut self) {
        self.awaiting_upload_done = self.upload_cursor.is_some();
    }

    pub fn accepts_upload_done(&self, file_num: i32) -> bool {
        self.awaiting_upload_done && self.file_num == file_num
    }

    pub async fn resume_upload(&mut self) -> ResultType<()> {
        let files = match self.upload_scan.take() {
            Some(check) => check.finish().await?,
            None => self.rescan_upload().await?,
        };
        // Older saved jobs may already point past the unacknowledged last file.
        if self.upload_cursor.is_some() && self.file_num > 0 && self.file_num as usize == files.len() {
            self.file_num -= 1;
            self.upload_cursor = Some(self.file_num);
        }
        self.total_size = files.iter().try_fold(0_u64, |sum, x| sum.checked_add(x.size))
            .ok_or_else(|| anyhow!("Transfer size overflow"))?;
        self.files = files;
        self.is_last_job = false;
        self.is_resume = true;
        self.resume_verified = true;
        self.set_finished_size_on_resume();
        Ok(())
    }

    #[inline]
    pub fn gen_meta(&self) -> TransferJobMeta {
        TransferJobMeta {
            cursor_version: 2,
            upload_hashes: self.upload_hashes.clone(),
            manifest: if self.is_last_job || (self.is_resume && !self.resume_verified) {
                self.saved_manifest.clone()
            } else if self.files.is_empty() {
                None
            } else {
                Some(self.files.iter().map(|file| {
                    (file.name.clone(), file.size, file.modified_time)
                }).collect())
            },
            id: self.id,
            remote: self.remote.to_string(),
            to: self.data_source.to_meta(),
            // A disconnect before the partial result is shown must not silently
            // resume past an unreadable entry, even if later files succeeded.
            file_num: [self.upload_cursor, self.unverified_skip, self.first_unreadable]
                .iter().flatten().copied().fold(self.file_num, i32::min),
            show_hidden: self.show_hidden,
            is_remote: self.is_remote,
        }
    }
}

#[inline]
pub fn new_error<T: std::string::ToString>(id: i32, err: T, file_num: i32) -> Message {
    transfer_error(id, err.to_string(), file_num, false)
}

pub fn new_skip_error(id: i32, err: String, file_num: i32) -> Message {
    transfer_error(id, err, file_num, true)
}

fn transfer_error(id: i32, error: String, file_num: i32, skipped: bool) -> Message {
    let mut resp = FileResponse::new();
    resp.set_error(FileTransferError {
        id,
        error,
        file_num,
        skipped,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_dir(id: i32, path: String, files: Vec<FileEntry>) -> Message {
    let mut resp = FileResponse::new();
    resp.set_dir(FileDirectory {
        id,
        path,
        entries: files,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_block(block: FileTransferBlock) -> Message {
    let mut resp = FileResponse::new();
    resp.set_block(block);
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn new_send_confirm(r: FileTransferSendConfirmRequest) -> Message {
    let mut msg_out = Message::new();
    let mut action = FileAction::new();
    action.set_send_confirm(r);
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_receive(
    id: i32,
    path: String,
    file_num: i32,
    files: Vec<FileEntry>,
    total_size: u64,
) -> Message {
    let mut action = FileAction::new();
    action.set_receive(FileTransferReceiveRequest {
        id,
        path,
        files,
        file_num,
        total_size,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_send(
    id: i32,
    r#type: JobType,
    path: String,
    file_num: i32,
    include_hidden: bool,
) -> Message {
    log::info!("new send: {}, id: {}", path, id);
    let mut action = FileAction::new();
    let t: file_transfer_send_request::FileType = r#type.into();
    action.set_send(FileTransferSendRequest {
        id,
        path,
        include_hidden,
        file_num,
        file_type: t.into(),
        skip_unreadable: r#type == JobType::Generic,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_action(action);
    msg_out
}

#[inline]
pub fn new_done(id: i32, file_num: i32) -> Message {
    let mut resp = FileResponse::new();
    resp.set_done(FileTransferDone {
        id,
        file_num,
        ..Default::default()
    });
    let mut msg_out = Message::new();
    msg_out.set_file_response(resp);
    msg_out
}

#[inline]
pub fn remove_job(id: i32, jobs: &mut Vec<TransferJob>) -> Option<TransferJob> {
    jobs.iter()
        .position(|x| x.id() == id)
        .map(|index| jobs.remove(index))
}

#[inline]
pub fn get_job(id: i32, jobs: &mut [TransferJob]) -> Option<&mut TransferJob> {
    jobs.iter_mut().find(|x| x.id() == id)
}

#[inline]
pub fn get_job_immutable(id: i32, jobs: &[TransferJob]) -> Option<&TransferJob> {
    jobs.iter().find(|x| x.id() == id)
}

/// A rejected SAF seek can advance the cursor to the end. Retire the failed
/// direct read before the next tick and use the original index in both replies.
pub async fn confirm_direct_read(
    jobs: &mut Vec<TransferJob>,
    request: &FileTransferSendConfirmRequest,
) -> Option<(String, Message)> {
    let index = jobs.iter().position(|job| job.id() == request.id)?;
    let job = &mut jobs[index];
    let number = job.file_num();
    if job.confirm(request).await {
        return None;
    }
    let job = jobs.remove(index);
    let number = if job.files().get(number as usize).is_some() { number } else { -1 };
    let error = job.job_error().unwrap_or_else(|| RESCAN.to_owned());
    Some((
        serialize_read_error(&job, number, &error),
        new_error(job.id(), error, number),
    ))
}

/// A Done belongs to at most one direction. Uploads have priority even if
/// a stale peer response arrives while another job is using the same ID.
pub enum TransferDone {
    Ignore,
    Notify,
    Receive(TransferJob),
}

pub fn take_transfer_done(
    id: i32,
    file_num: i32,
    reads: &mut Vec<TransferJob>,
    writes: &mut Vec<TransferJob>,
) -> TransferDone {
    if let Some(upload) = get_job_immutable(id, reads) {
        if !upload.accepts_upload_done(file_num) {
            return TransferDone::Ignore;
        }
        let _ = remove_job(id, reads);
        return TransferDone::Notify;
    }

    // Other operations (e.g. remove file) also use Done without a write job.
    match remove_job(id, writes) {
        Some(job) => TransferDone::Receive(job),
        None => TransferDone::Notify,
    }
}

async fn init_jobs(
    jobs: &mut Vec<TransferJob>,
    stream: &mut hbb_common::Stream,
    mut on_error: impl FnMut(&TransferJob, i32, String),
) -> ResultType<()> {
    let mut failed = Vec::new();
    for job in jobs.iter_mut() {
        if job.is_last_job || job.awaiting_upload_done() {
            continue;
        }
        // Uploads report their own skipped entries locally. Only a requested
        // download sends non-terminal errors back to its receiver.
        if job.skip_unreadable && job.upload_cursor.is_none() {
            for (number, error) in job.skip_unreadable_files().await {
                stream.send(&new_skip_error(job.id(), error, number)).await?;
            }
        }
        // Both direct reads and uploads may advance on error. A failed
        // document reader can even move straight to the end of the list.
        let number = job.file_num();
        if let Err(err) = job.init_data_stream(stream).await {
            // The peer drops the job on this error, so it would never confirm the next file.
            failed.push(job.id());
            on_error(job, number, err.to_string());
            stream.send(&new_error(job.id(), err, number)).await?;
        }
    }
    for id in failed {
        let _ = remove_job(id, jobs);
    }
    Ok(())
}

// Direct reads can lose several jobs during initialization before the
// single read below. Report each terminal row to CM before it disappears.
pub async fn handle_read_jobs(
    jobs: &mut Vec<TransferJob>,
    stream: &mut hbb_common::Stream,
    mut on_log: impl FnMut(String),
) -> ResultType<()> {
    init_jobs(jobs, stream, |job, number, error| {
        on_log(serialize_read_error(job, number, &error));
    }).await?;
    let log = read_one_job(jobs, stream, |_, _, _| {}).await?;
    if !log.is_empty() {
        on_log(log);
    }
    Ok(())
}

// A legacy peer need not echo a terminal error. Notify the sender in
// the same tick that emits Error instead of Done.
pub async fn handle_read_jobs_with_errors(
    jobs: &mut Vec<TransferJob>,
    stream: &mut hbb_common::Stream,
    mut on_error: impl FnMut(i32, i32, String),
) -> ResultType<String> {
    init_jobs(jobs, stream, |job, number, error| {
        on_error(job.id(), number, error);
    }).await?;
    read_one_job(jobs, stream, on_error).await
}

async fn read_one_job(
    jobs: &mut Vec<TransferJob>,
    stream: &mut hbb_common::Stream,
    mut on_error: impl FnMut(i32, i32, String),
) -> ResultType<String> {
    let mut job_log = Default::default();
    let mut finished = Vec::new();
    for job in jobs.iter_mut() {
        if job.is_last_job || job.awaiting_upload_done() {
            continue;
        }
        if job.upload_check_pending() {
            continue;
        }
        let number = job.file_num();
        match job.read().await {
            Err(err) => {
                // The peer drops the job on this error, so it would never confirm the next file.
                finished.push(job.id());
                let message = err.to_string();
                job_log = serialize_read_error(job, number, &message);
                on_error(job.id(), number, message);
                stream.send(&new_error(job.id(), err, number)).await?;
            }
            Ok(Some(block)) => {
                stream.send(&new_block(block)).await?;
            }
            Ok(None) => {
                if job.job_completed() {
                    match job.job_error() {
                        Some(err) => {
                            finished.push(job.id());
                            let number = job.terminal_error_file_num();
                            on_error(job.id(), number, err.clone());
                            job_log = serialize_read_error(job, number, &err);
                            stream.send(&new_error(job.id(), err, number)).await?
                        }
                        None => {
                            job_log = serialize_transfer_job(job, true, false, "");
                            stream.send(&new_done(job.id(), job.file_num())).await?;
                            job.mark_done_sent();
                            if !job.awaiting_upload_done() {
                                finished.push(job.id());
                            }
                        }
                    }
                } else {
                    // waiting confirmation.
                }
            }
        }
        // Break to handle jobs one by one.
        break;
    }
    for id in finished {
        let _ = remove_job(id, jobs);
    }
    Ok(job_log)
}

pub fn remove_all_empty_dir(path: &Path) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(path) {
        return android::remove_empty_tree(&get_string(path));
    }
    let fd = read_dir(path, true)?;
    for entry in fd.entries.iter() {
        match entry.entry_type.enum_value() {
            Ok(FileType::Dir) => {
                remove_all_empty_dir(&path.join(&entry.name)).ok();
            }
            Ok(FileType::DirLink) | Ok(FileType::FileLink) => {
                std::fs::remove_file(path.join(&entry.name)).ok();
            }
            _ => {}
        }
    }
    std::fs::remove_dir(path).ok();
    Ok(())
}

#[inline]
pub fn remove_file(file: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(file)) {
        return android::remove_file(file);
    }
    validate_fs_path_argument(file, "file path")?;
    std::fs::remove_file(get_path(file))?;
    Ok(())
}

#[inline]
pub fn create_dir(dir: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(dir)) {
        return android::operation("mkdir", dir);
    }
    validate_fs_path_argument(dir, "directory path")?;
    std::fs::create_dir_all(get_path(dir))?;
    Ok(())
}

#[inline]
pub fn rename_file(path: &str, new_name: &str) -> ResultType<()> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(path)) {
        return android::rename(path, new_name);
    }
    validate_fs_path_argument(path, "path")?;
    if new_name.is_empty() {
        bail!("new file name cannot be empty");
    }
    validate_file_name_no_traversal(new_name)?;
    let path = std::path::Path::new(&path);
    if path.exists() {
        let dir = path
            .parent()
            .ok_or(anyhow!("Parent directoy of {path:?} not exists"))?;
        let new_path = dir.join(&new_name);
        std::fs::rename(&path, &new_path)?;
        Ok(())
    } else {
        bail!("{path:?} not exists");
    }
}

#[inline]
pub fn transform_windows_path(entries: &mut Vec<FileEntry>) {
    for entry in entries {
        entry.name = entry.name.replace('\\', "/");
    }
}

pub enum DigestCheckResult {
    IsSame,
    NeedConfirm(FileTransferDigest),
    NoSuchFile,
}

#[inline]
pub fn is_write_need_confirmation(
    is_resume: bool,
    file_path: &str,
    digest: &FileTransferDigest,
) -> ResultType<DigestCheckResult> {
    #[cfg(any(target_os = "android", test))]
    if android::is_path(Path::new(file_path)) {
        android::validate(file_path)?;
        if is_resume {
            bail!("Document transfers must be restarted after interruption");
        }
        return match android::stat(file_path)? {
            Some(entry) => Ok(DigestCheckResult::NeedConfirm(FileTransferDigest {
                id: digest.id,
                file_num: digest.file_num,
                last_modified: entry.modified_time,
                file_size: entry.size,
                is_identical: entry.modified_time != 0
                    && entry.modified_time == digest.last_modified
                    && entry.size == digest.file_size,
                ..Default::default()
            })),
            None => Ok(DigestCheckResult::NoSuchFile),
        };
    }
    let path = Path::new(file_path);
    if is_resume && !path.try_exists()? {
        if let Some(transferred_size) = download::resume_size(path, digest)? {
            return Ok(DigestCheckResult::NeedConfirm(FileTransferDigest {
                id: digest.id,
                file_num: digest.file_num,
                last_modified: digest.last_modified,
                file_size: digest.file_size,
                is_identical: true,
                transferred_size,
                // resume_size already matched the hash against the owned sidecar.
                content_sha256: digest.content_sha256.clone(),
                ..Default::default()
            }));
        }
    }

    if path.exists() && path.is_file() {
        let metadata = std::fs::metadata(path)?;
        let modified_time = metadata.modified()?;
        let remote_mt = Duration::from_secs(digest.last_modified);
        let local_mt = modified_time.duration_since(UNIX_EPOCH)?;
        // [Note]
        // We decide to give the decision whether to override the existing file to users,
        // which obey the behavior of the file manager in our system.
        let mut is_identical = false;
        // The peer's digest only carries whole seconds (see `get_current_digest()`).
        if remote_mt.as_secs() == local_mt.as_secs() && digest.file_size == metadata.len() {
            is_identical = true;
        }
        Ok(DigestCheckResult::NeedConfirm(FileTransferDigest {
            id: digest.id,
            file_num: digest.file_num,
            last_modified: local_mt.as_secs(),
            file_size: metadata.len(),
            is_identical,
            ..Default::default()
        }))
    } else {
        // If the file does not exist, or the digest file and download file do not exist, we return NoSuchFile.
        Ok(DigestCheckResult::NoSuchFile)
    }
}

pub fn serialize_transfer_jobs(jobs: &[TransferJob]) -> String {
    let mut v = vec![];
    for job in jobs {
        let value = serde_json::to_value(job).unwrap_or_default();
        v.push(value);
    }
    serde_json::to_string(&v).unwrap_or_default()
}

pub fn serialize_transfer_job(job: &TransferJob, done: bool, cancel: bool, error: &str) -> String {
    transfer_row(job, done, cancel, error).to_string()
}

pub fn serialize_read_error(job: &TransferJob, number: i32, error: &str) -> String {
    let mut row = transfer_row(job, false, false, error);
    row["fileNum"] = json!(number);
    row.to_string()
}

fn transfer_row(job: &TransferJob, done: bool, cancel: bool, error: &str) -> serde_json::Value {
    let mut value = serde_json::to_value(job).unwrap_or_default();
    value["done"] = json!(done);
    value["cancel"] = json!(cancel);
    value["error"] = json!(error);
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestTempDir {
        path: PathBuf,
    }

    impl TestTempDir {
        fn new(prefix: &str) -> Self {
            Self {
                path: unique_temp_dir(prefix),
            }
        }

        fn join(&self, path: &str) -> PathBuf {
            self.path.join(path)
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    fn unique_temp_dir(prefix: &str) -> PathBuf {
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("{}_{}_{}", prefix, std::process::id(), timestamp))
    }

    fn new_file_entry(name: &str) -> FileEntry {
        let mut entry = FileEntry::new();
        entry.name = name.to_string();
        entry
    }

    #[cfg(unix)]
    #[test]
    fn transfer_preserves_link_only_directories_and_filters_special_files() -> ResultType<()> {
        use std::os::unix::{ffi::OsStrExt, fs::symlink, net::UnixListener};

        let root = TestTempDir::new("idesk_ft");
        std::fs::create_dir_all(root.join("links"))?;
        std::fs::create_dir(root.join("special"))?;
        std::fs::write(root.join("data"), b"ok")?;
        symlink(root.join("data"), root.join("links/file"))?;
        symlink(&root.path, root.join("links/dir"))?;
        let _listener = UnixListener::bind(root.join("special/sock"))?;
        let fifo = std::ffi::CString::new(root.join("special/fifo").as_os_str().as_bytes())?;
        // SAFETY: fifo points to a live, NUL-terminated pathname in this temporary directory.
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);

        let path = root.path.to_str().unwrap();
        let empty = get_empty_dirs_recursive(path, true)?;
        assert_eq!(empty.len(), 2);
        for name in ["links", "special"] {
            assert!(empty.iter().any(|d| d.path == get_string(&root.join(name)) && d.entries.is_empty()));
        }
        let job = TransferJob::new_read(
            1,
            JobType::Generic,
            String::new(),
            DataSource::FilePath(root.path.clone()),
            0,
            true,
            false,
            false,
        )?;
        assert_eq!(job.files.len(), 1);
        assert_eq!(job.files[0].name, "data");
        assert_eq!(job.total_size, 2);
        assert_eq!(get_recursive_files(path, true)?.len(), 3);
        Ok(())
    }

    fn new_validation_job(id: i32) -> TransferJob {
        TransferJob::new_write(
            id,
            JobType::Generic,
            "/fake/remote".to_string(),
            DataSource::FilePath(std::env::temp_dir().join(format!("idesk_validation_{id}"))),
            0,
            false,
            true,
            false,
        )
    }

    fn new_write_job(id: i32, download_dir: PathBuf, name: &str) -> ResultType<TransferJob> {
        let job = TransferJob::new_write(
            id,
            JobType::Generic,
            "/fake/remote".to_string(),
            DataSource::FilePath(download_dir),
            0,
            false,
            true,
            false,
        )
        .with_files(vec![new_file_entry(name)])?;
        Ok(job)
    }

    fn assert_err_contains(err: anyhow::Error, expected: &str) {
        assert!(
            err.to_string().contains(expected),
            "expected error containing '{}', got: {}",
            expected,
            err
        );
    }

    #[test]
    fn path_traversal_e2e_write_rejects_relative_escape() {
        let tmp_root = TestTempDir::new("idesk_e2e_relative");
        let downloads = tmp_root.join("downloads");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");

        let err = new_write_job(1, downloads, "../traversal_proof.txt")
            .expect_err("relative path traversal must be rejected");
        assert_err_contains(err, "path traversal");
        assert!(!tmp_root.join("traversal_proof.txt").exists());
    }

    #[test]
    fn path_traversal_e2e_write_rejects_absolute_path() {
        let tmp_root = TestTempDir::new("idesk_e2e_absolute");
        let downloads = tmp_root.join("downloads");
        let absolute_target = tmp_root.join("fake_ssh").join("authorized_keys");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");

        let err = new_write_job(2, downloads, &absolute_target.to_string_lossy())
            .expect_err("absolute path must be rejected");
        assert_err_contains(err, "absolute path");
        assert!(!absolute_target.exists());
    }

    #[test]
    #[cfg_attr(windows, ignore = "requires symlink privilege to create test symlink")]
    fn path_traversal_e2e_write_rejects_symlink_escape() {
        let tmp_root = TestTempDir::new("idesk_e2e_symlink");
        let downloads = tmp_root.join("downloads");
        let outside = tmp_root.join("outside");
        let escaped_target = outside.join("escape.txt");
        std::fs::create_dir_all(&downloads).expect("create downloads dir");
        std::fs::create_dir_all(&outside).expect("create outside dir");

        let symlink_path = downloads.join("link");
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&outside, &symlink_path).expect("create symlink for test");
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::symlink_dir;
            symlink_dir(&outside, &symlink_path).expect("create directory symlink for test");
        }

        let err = new_write_job(3, downloads, "link/escape.txt")
            .expect_err("symlink traversal must be rejected");
        assert_err_contains(err, "symlink");
        assert!(!escaped_target.exists());
    }

    #[test]
    fn set_files_allows_single_empty_name_for_single_file_transfer() {
        let mut job = new_validation_job(101);
        assert!(job.set_files(vec![new_file_entry("")]).is_ok());
    }

    #[test]
    fn set_files_rejects_empty_name_in_multi_file_transfer() {
        let mut job = new_validation_job(102);
        let err = job
            .set_files(vec![new_file_entry(""), new_file_entry("ok.txt")])
            .expect_err("empty name in multi-file transfer must be rejected");
        assert_err_contains(err, "empty file name");
    }

    #[test]
    fn set_files_rejects_mixed_entries_when_one_is_traversal() {
        let mut job = new_validation_job(104);
        let err = job
            .set_files(vec![
                new_file_entry("safe/file.txt"),
                new_file_entry("../../escape.txt"),
            ])
            .expect_err("any traversal entry must reject the full file list");
        assert_err_contains(err, "path traversal");
    }

    #[cfg(windows)]
    #[test]
    fn set_files_rejects_unc_absolute_path() {
        let mut job = new_validation_job(105);
        let err = job
            .set_files(vec![new_file_entry("\\\\server\\share\\payload.txt")])
            .expect_err("UNC absolute path must be rejected");
        assert_err_contains(err, "absolute path");
    }

    #[test]
    fn rename_file_rejects_invalid_new_name() {
        let tmp_root = TestTempDir::new("idesk_rename_invalid");
        let src = tmp_root.join("source.txt");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        std::fs::write(&src, b"content").expect("create source file");

        let src_str = src.to_string_lossy().to_string();

        let err_empty =
            rename_file(&src_str, "").expect_err("empty new file name must be rejected");
        assert_err_contains(err_empty, "cannot be empty");

        let err_traversal = rename_file(&src_str, "../escape.txt")
            .expect_err("traversal new file name must be rejected");
        assert_err_contains(err_traversal, "path traversal");

        let err_null = rename_file(&src_str, "bad\0name.txt")
            .expect_err("null byte in new file name must be rejected");
        assert_err_contains(err_null, "null bytes");

        #[cfg(windows)]
        {
            let err_abs = rename_file(&src_str, "C:\\Windows\\Temp\\payload.txt")
                .expect_err("absolute new file name must be rejected");
            assert_err_contains(err_abs, "absolute path");
        }
        #[cfg(not(windows))]
        {
            let err_abs = rename_file(&src_str, "/tmp/payload.txt")
                .expect_err("absolute new file name must be rejected");
            assert_err_contains(err_abs, "absolute path");
        }
    }

    #[test]
    fn rename_file_accepts_valid_new_name() {
        let tmp_root = TestTempDir::new("idesk_rename_ok");
        let src = tmp_root.join("rename_src.txt");
        let dst = tmp_root.join("renamed.txt");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        std::fs::write(&src, b"content").expect("create source file");

        let src_str = src.to_string_lossy().to_string();
        rename_file(&src_str, "renamed.txt").expect("rename should succeed");

        assert!(!src.exists());
        assert!(dst.exists());
    }

    #[test]
    fn write_confirmation_compares_modified_time_in_seconds() {
        let tmp_root = TestTempDir::new("idesk_digest_secs");
        std::fs::create_dir_all(&tmp_root.path).expect("create temp dir");
        let file = tmp_root.join("same.txt");
        std::fs::write(&file, b"content").expect("create file");
        let mtime = filetime::FileTime::from_unix_time(1_700_000_000, 500_000_000);
        filetime::set_file_mtime(&file, mtime).expect("set mtime");
        let digest = FileTransferDigest {
            last_modified: 1_700_000_000,
            file_size: 7,
            ..Default::default()
        };
        assert!(matches!(
            is_write_need_confirmation(false, &file.to_string_lossy(), &digest).unwrap(),
            DigestCheckResult::NeedConfirm(d) if d.is_identical
        ));
    }

    #[test]
    fn compressed_file_extensions_ignore_case() {
        // Cameras and phones name their photos IMG_0001.JPG.
        assert!(is_compressed_file("IMG_0001.JPG"));
        assert!(is_compressed_file("Backup.ZIP"));
    }

    fn read_failures(prefix: &str) -> (TestTempDir, Vec<TransferJob>) {
        let root = TestTempDir::new(prefix);
        std::fs::create_dir_all(&root.path).unwrap();
        let source = |id, name: &str| {
            let path = root.join(name);
            std::fs::write(&path, b"bytes").unwrap();
            TransferJob::new_read(
                id, JobType::Generic, String::new(), DataSource::FilePath(path),
                0, false, false, false,
            ).unwrap()
        };
        let mut jobs = vec![source(1, "one"), source(2, "two"), source(3, "three")];
        // The last two jobs fail in init_jobs. A write-only handle makes the
        // first job reach the actual read error path on both Windows and Unix.
        std::fs::remove_file(root.join("two")).unwrap();
        std::fs::remove_file(root.join("three")).unwrap();
        let file = std::fs::OpenOptions::new().write(true).open(root.join("one")).unwrap();
        jobs[0].data_stream = Some(DataStream::FileStream(File::from_std(file)));
        (root, jobs)
    }

    async fn transfer_pair() -> (hbb_common::Stream, hbb_common::Stream) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, other) = listener.accept().await.unwrap();
        let host = hbb_common::Stream::Tcp(hbb_common::tcp::FramedStream::from(server, other));
        let peer = hbb_common::Stream::Tcp(hbb_common::tcp::FramedStream::from(client, addr));
        (host, peer)
    }

    #[test]
    fn unreadable_flags_keep_wire_numbers_and_legacy_defaults() -> ResultType<()> {
        use hbb_common::protobuf::Message as _;

        let error = FileTransferError::parse_from_bytes(&[0x20, 1])?;
        assert!(error.skipped);
        assert_eq!(error.write_to_bytes()?, [0x20, 1]);
        let request = FileTransferSendRequest::parse_from_bytes(&[0x30, 1])?;
        assert!(request.skip_unreadable);
        assert_eq!(request.write_to_bytes()?, [0x30, 1]);
        assert!(FileTransferError::new().write_to_bytes()?.is_empty());
        assert!(FileTransferSendRequest::new().write_to_bytes()?.is_empty());
        let digest = FileTransferDigest {
            content_sha256: vec![7; 32].into(),
            ..Default::default()
        };
        let encoded = digest.write_to_bytes()?;
        assert_eq!(&encoded[..2], &[0x4a, 32]);
        assert_eq!(FileTransferDigest::parse_from_bytes(&encoded)?, digest);
        let Some(message::Union::FileResponse(response)) = new_error(1, "skipped", 2).union
            else { panic!() };
        let Some(file_response::Union::Error(ordinary)) = response.union else { panic!() };
        assert!(!ordinary.skipped);
        for kind in [JobType::Generic, JobType::Printer] {
            let Some(message::Union::FileAction(action)) =
                new_send(1, kind, "folder".into(), 0, true).union else { panic!() };
            let Some(file_action::Union::Send(send)) = action.union else { panic!() };
            assert_eq!(send.skip_unreadable, kind == JobType::Generic);
        }
        Ok(())
    }

    fn folder_with_unreadable_entries() -> ResultType<(TestTempDir, TransferJob)> {
        let root = TestTempDir::new("idesk_ft_skip");
        std::fs::create_dir_all(&root.path)?;
        for name in ["a", "b"] {
            std::fs::write(root.join(name), b"bytes")?;
        }
        let mut job = TransferJob::new_read(
            8, JobType::Generic, String::new(), DataSource::FilePath(root.path.clone()),
            0, true, false, true,
        )?;
        job.skip_unreadable = true;
        std::fs::remove_file(root.join("a"))?;
        Ok((root, job))
    }

    #[tokio::test]
    async fn skipping_keeps_manifest_cursor_and_pending_upload_hash() -> ResultType<()> {
        let (_root, job) = folder_with_unreadable_entries()?;
        let mut job = job.track_upload();
        let manifest = job.gen_meta().manifest;
        let skipped = job.skip_unreadable_files().await;
        assert_eq!(skipped.len(), 1);
        assert_eq!(skipped[0].0, 0);
        assert_eq!(job.file_num(), 1);
        assert!(job.poll_read_digest().await?.is_none());
        assert!(job.upload_check_pending());
        let stream = job.data_stream.take();
        assert!(job.skip_unreadable_files().await.is_empty());
        assert!(job.data_stream.is_none());
        assert!(job.upload_check_pending());
        job.data_stream = stream;
        job.finish_upload_check().await?;
        let digest = job.poll_read_digest().await?.unwrap();
        assert_eq!(digest.file_num, 1);
        assert_eq!(digest.content_sha256.len(), 32);
        assert_eq!(job.gen_meta().manifest, manifest);
        assert_eq!(job.gen_meta().file_num, 0);
        Ok(())
    }

    #[tokio::test]
    async fn skipped_upload_reaches_done_and_requires_the_exact_ack() -> ResultType<()> {
        use hbb_common::protobuf::Message as _;
        let (root, job) = folder_with_unreadable_entries()?;
        std::fs::remove_file(root.join("b"))?;
        let mut uploads = vec![job.track_upload()];
        assert_eq!(uploads[0].skip_unreadable_files().await.len(), 2);
        assert_eq!(uploads[0].file_num(), 2);
        assert!(!uploads[0].accepts_upload_done(2));
        let (mut host, mut peer) = transfer_pair().await;
        handle_read_jobs_with_errors(&mut uploads, &mut host, |_, _, _| panic!()).await?;
        let bytes = peer.next_timeout(1000).await.unwrap()?;
        let Some(message::Union::FileResponse(response)) = Message::parse_from_bytes(&bytes)?.union
            else { panic!() };
        let Some(file_response::Union::Done(done)) = response.union else { panic!() };
        assert_eq!((done.id, done.file_num), (8, 2));
        assert!(uploads[0].accepts_upload_done(2));
        let mut writes = Vec::new();
        assert!(matches!(take_transfer_done(8, 1, &mut uploads, &mut writes), TransferDone::Ignore));
        assert!(matches!(take_transfer_done(8, 2, &mut uploads, &mut writes), TransferDone::Notify));
        assert!(uploads.is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn direct_read_sends_explicit_skips_in_order_then_done() -> ResultType<()> {
        use hbb_common::protobuf::Message as _;
        let (root, job) = folder_with_unreadable_entries()?;
        std::fs::remove_file(root.join("b"))?;
        let mut jobs = vec![job];
        let (mut host, mut peer) = transfer_pair().await;
        handle_read_jobs(&mut jobs, &mut host, |_| {}).await?;
        assert!(jobs.is_empty());
        for number in 0..=2 {
            let bytes = peer.next_timeout(1000).await.unwrap()?;
            let Some(message::Union::FileResponse(response)) = Message::parse_from_bytes(&bytes)?.union
                else { panic!() };
            match response.union {
                Some(file_response::Union::Error(e)) if number < 2 => {
                    assert!(e.skipped);
                    assert_eq!((e.id, e.file_num), (8, number));
                }
                Some(file_response::Union::Done(d)) if number == 2 => {
                    assert_eq!((d.id, d.file_num), (8, number));
                }
                _ => panic!(),
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn direct_reads_log_every_init_failure_and_the_same_tick_read_error() {
        let (_root, mut jobs) = read_failures("idesk_direct_errors");
        let (mut host, _peer) = transfer_pair().await;
        let mut rows = Vec::new();
        handle_read_jobs(&mut jobs, &mut host, |log| {
            rows.push(serde_json::from_str::<serde_json::Value>(&log).unwrap());
        }).await.unwrap();
        assert!(jobs.is_empty());
        assert_eq!(rows.len(), 3);
        for (row, id) in rows.iter().zip([2, 3, 1]) {
            assert_eq!(row["id"], id);
            assert_eq!(row["fileNum"], 0);
            assert_eq!(row["done"], false);
            assert_eq!(row["cancel"], false);
            assert!(!row["error"].as_str().unwrap().is_empty());
        }
    }

    async fn check_direct_read_error(mut job: TransferJob, number: i32) {
        assert!(job.upload_cursor.is_none());
        job.is_remote = true;
        let id = job.id();
        let mut jobs = vec![job];
        let (mut host, mut peer) = transfer_pair().await;
        let mut logs = Vec::new();
        handle_read_jobs(&mut jobs, &mut host, |log| logs.push(log)).await.unwrap();
        assert!(jobs.is_empty());
        assert_eq!(logs.len(), 1);
        let row: serde_json::Value = serde_json::from_str(&logs[0]).unwrap();
        assert_eq!(row["fileNum"], number);
        assert_eq!(row["done"], false);
        let bytes = peer.next_timeout(1000).await.unwrap().unwrap();
        let msg = <Message as hbb_common::protobuf::Message>::parse_from_bytes(&bytes).unwrap();
        let Some(message::Union::FileResponse(response)) = msg.union else { panic!() };
        let Some(file_response::Union::Error(remote)) = response.union else { panic!() };
        assert_eq!((remote.id, remote.file_num), (id, number));
        assert!(!remote.error.is_empty());
        assert_eq!(row["error"], remote.error);
    }

    #[tokio::test]
    async fn direct_directory_errors_preserve_first_middle_and_last_indices() {
        for number in [0, 1, 4] {
            let root = TestTempDir::new("idesk_direct_index");
            std::fs::create_dir_all(&root.path).unwrap();
            for name in ["a", "b", "c", "d", "e"] {
                std::fs::write(root.join(name), b"bytes").unwrap();
            }
            let mut job = TransferJob::new_read(
                8, JobType::Generic, String::new(), DataSource::FilePath(root.path.clone()),
                number, false, true, false,
            ).unwrap();
            assert_eq!(job.files.len(), 5);
            let path = root.join(&job.files[number as usize].name);
            if number == 1 {
                let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
                job.data_stream = Some(DataStream::FileStream(File::from_std(file)));
            } else {
                std::fs::remove_file(path).unwrap();
            }
            check_direct_read_error(job, number).await;
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_document_read_reports_the_file_before_the_end_cursor() {
        // Inject a write-only handle without replacing the shared SAF backend.
        let root = TestTempDir::new("idesk_document_index");
        std::fs::create_dir_all(&root.path).unwrap();
        let file = std::fs::File::create(root.join("write-only")).unwrap();
        let job = TransferJob {
            id: 9,
            r#type: JobType::Generic,
            data_source: DataSource::FilePath("/@idesk/tree/selected/Documents".into()),
            data_stream: Some(DataStream::FileStream(File::from_std(file))),
            files: ["a", "b", "c"].map(|name| FileEntry {
                name: name.into(), ..Default::default()
            }).to_vec(),
            file_num: 1,
            ..Default::default()
        };
        assert!(job.is_document());
        check_direct_read_error(job, 1).await;
    }

    #[tokio::test]
    async fn upload_errors_keep_the_failing_index_locally_and_on_the_wire() {
        let (mut host, mut peer) = transfer_pair().await;
        for (number, read_error) in [(0, false), (1, true), (4, false)] {
            let root = TestTempDir::new("idesk_upload_index");
            std::fs::create_dir_all(&root.path).unwrap();
            for name in ["one", "two", "three", "four", "five"] {
                std::fs::write(root.join(name), b"bytes").unwrap();
            }
            let mut job = TransferJob::new_read(
                7, JobType::Generic, String::new(), DataSource::FilePath(root.path.clone()),
                0, false, false, false,
            ).unwrap().track_upload();
            assert_eq!(job.files.len(), 5);
            // The replay cursor can still point at the first file.
            job.file_num = number;
            let path = root.join(&job.files[number as usize].name);
            if read_error {
                let file = std::fs::OpenOptions::new().write(true).open(path).unwrap();
                job.data_stream = Some(DataStream::FileStream(File::from_std(file)));
                // Simulate an already checked handle so the failure occurs in read().
                job.hashed_handle = Some(number);
            } else {
                std::fs::remove_file(path).unwrap();
            }
            let mut jobs = vec![job];
            let mut failures = Vec::new();
            handle_read_jobs_with_errors(&mut jobs, &mut host, |id, index, error| {
                failures.push((id, index, error));
            }).await.unwrap();
            assert!(jobs.is_empty());
            assert_eq!(failures.len(), 1);
            let bytes = peer.next_timeout(1000).await.unwrap().unwrap();
            let msg = <Message as hbb_common::protobuf::Message>::parse_from_bytes(&bytes).unwrap();
            let Some(message::Union::FileResponse(response)) = msg.union else { panic!() };
            let Some(file_response::Union::Error(remote)) = response.union else { panic!() };
            assert_eq!((remote.id, remote.file_num), (7, number));
            assert!(!remote.error.is_empty());
            assert_eq!(failures, [(7, number, remote.error)]);
        }
    }

    #[tokio::test]
    async fn one_tick_reports_every_open_and_read_failure_without_a_peer_reply() {
        let (_root, mut jobs) = read_failures("idesk_upload_errors");
        let (mut host, mut peer) = transfer_pair().await;
        let mut failures = Vec::new();
        let log = handle_read_jobs_with_errors(&mut jobs, &mut host, |id, number, error| {
            failures.push((id, number, error));
        }).await.unwrap();
        assert!(jobs.is_empty());
        assert_eq!(
            failures.iter().map(|(id, number, _)| (*id, *number)).collect::<Vec<_>>(),
            [(2, 0), (3, 0), (1, 0)]
        );
        let row: serde_json::Value = serde_json::from_str(&log).unwrap();
        assert_eq!(row["id"], 1);
        assert_eq!(row["done"], false);
        assert_eq!(row["error"], failures[2].2.as_str());
        for (id, number, error) in failures {
            assert!(!error.is_empty());
            let bytes = peer.next_timeout(1000).await.unwrap().unwrap();
            let msg = <Message as hbb_common::protobuf::Message>::parse_from_bytes(&bytes).unwrap();
            let Some(message::Union::FileResponse(response)) = msg.union else { panic!() };
            let Some(file_response::Union::Error(remote)) = response.union else { panic!() };
            assert_eq!((remote.id, remote.file_num, remote.error), (id, number, error));
        }
    }

    // After the listing, a file of job 1 is replaced by a directory, which opens on unix and
    // fails to read, and the first files of jobs 2 and 3 are removed, so they fail to open.
    #[cfg(unix)]
    #[tokio::test]
    async fn failed_file_does_not_hold_up_later_jobs() {
        let root = TestTempDir::new("idesk_read_error");
        let mut jobs = Vec::new();
        for (id, dir) in [(1, "one"), (2, "two"), (3, "three"), (4, "four")] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            for name in ["a", "b", "c"] {
                std::fs::write(root.join(dir).join(name), name).unwrap();
            }
            let source = DataSource::FilePath(root.join(dir));
            let job = TransferJob::new_read(
                id,
                JobType::Generic,
                String::new(),
                source,
                0,
                true,
                false,
                true,
            )
            .unwrap();
            jobs.push(job);
        }
        let unreadable = root.join("one").join(&jobs[0].files()[1].name);
        std::fs::remove_file(&unreadable).unwrap();
        std::fs::create_dir(&unreadable).unwrap();
        std::fs::remove_file(root.join("two").join(&jobs[1].files()[0].name)).unwrap();
        std::fs::remove_file(root.join("three").join(&jobs[2].files()[0].name)).unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (server, server_peer) = listener.accept().await.unwrap();
        let mut host =
            hbb_common::Stream::Tcp(hbb_common::tcp::FramedStream::from(server, server_peer));
        let mut peer = hbb_common::Stream::Tcp(hbb_common::tcp::FramedStream::from(client, addr));
        let mut ended = Vec::new();
        for _ in 0..50 {
            handle_read_jobs(&mut jobs, &mut host, |_| {}).await.unwrap();
            while let Some(Ok(bytes)) = peer.next_timeout(5).await {
                let msg =
                    <Message as hbb_common::protobuf::Message>::parse_from_bytes(&bytes).unwrap();
                let Some(message::Union::FileResponse(response)) = msg.union else {
                    continue;
                };
                match response.union {
                    // Like the controller, which drops a job on its first error.
                    Some(file_response::Union::Digest(d))
                        if !ended.iter().any(|(id, _)| *id == d.id) =>
                    {
                        if let Some(job) = jobs.iter_mut().find(|job| job.id() == d.id) {
                            job.confirm(&FileTransferSendConfirmRequest {
                                id: d.id,
                                file_num: d.file_num,
                                union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(
                                    0,
                                )),
                                ..Default::default()
                            })
                            .await;
                        }
                    }
                    Some(file_response::Union::Error(e)) => ended.push((e.id, "failed")),
                    Some(file_response::Union::Done(d)) => ended.push((d.id, "done")),
                    _ => {}
                }
            }
        }
        assert_eq!(
            ended,
            [(2, "failed"), (3, "failed"), (1, "failed"), (4, "done")]
        );
    }
}
