use super::{join_validated_path, recursive_files, DataSource, DataStream, FileEntry, FileTransferDigest, Listing, TransferJob, RESCAN};
use hbb_common::{
    anyhow::anyhow,
    bail,
    sha2::{Digest, Sha256},
    ResultType,
};
use std::{
    collections::BTreeMap,
    io::{Read, Seek},
    sync::{atomic::{AtomicBool, Ordering}, Arc},
};
use tokio::fs::File;

// The replay cursor may still point to A when B is interrupted. Index both
// hashes by the verified manifest, never by a job id assigned by the UI.
pub(super) type SourceHashes = BTreeMap<i32, [u8; 32]>;

// Aborting a JoinHandle cannot stop a blocking worker once it has started.
// Signal the reader as well, including when its parent rescan is cancelled.
#[derive(Debug)]
pub(super) struct Check<T> {
    task: tokio::task::JoinHandle<ResultType<T>>,
    cancelled: Arc<AtomicBool>,
}

impl<T> Check<T> {
    pub(super) async fn finish(mut self) -> ResultType<T> {
        (&mut self.task).await.map_err(|_| anyhow!(RESCAN))?
    }
}

impl<T> Drop for Check<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.task.abort();
    }
}

pub(super) fn hash_reader(
    mut file: std::fs::File, size: u64, stop: &AtomicBool,
) -> ResultType<[u8; 32]> {
    let before = file.metadata()?;
    if !before.is_file() || before.len() != size || stop.load(Ordering::Acquire) {
        bail!(RESCAN);
    }
    let modified = before.modified()?;
    file.rewind()?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    let mut remaining = size;
    while remaining != 0 {
        if stop.load(Ordering::Acquire) {
            bail!(RESCAN);
        }
        let count = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..count])?;
        hasher.update(&buf[..count]);
        remaining -= count as u64;
    }
    file.rewind()?;
    let after = file.metadata()?;
    if stop.load(Ordering::Acquire) || after.len() != size || after.modified()? != modified {
        bail!(RESCAN);
    }
    Ok(hasher.finalize().into())
}

fn start_hash(file: std::fs::File, size: u64) -> Check<[u8; 32]> {
    let cancelled = Arc::new(AtomicBool::new(false));
    let stop = cancelled.clone();
    let task = tokio::task::spawn_blocking(move || hash_reader(file, size, &stop));
    Check { task, cancelled }
}

#[cfg(any(target_os = "android", all(test, unix)))]
pub(super) async fn hash_file_cancellable(
    file: &mut File, size: u64, stop: Arc<AtomicBool>,
) -> ResultType<[u8; 32]> {
    let reader = file.try_clone().await?.into_std().await;
    tokio::task::spawn_blocking(move || hash_reader(reader, size, &stop))
        .await.map_err(|_| anyhow!(RESCAN))?
}

pub(super) async fn hash_std(file: std::fs::File, size: u64) -> ResultType<[u8; 32]> {
    start_hash(file, size).finish().await.map_err(|_| anyhow!(RESCAN))
}

pub(super) async fn hash_file(file: &mut File, size: u64) -> ResultType<[u8; 32]> {
    hash_std(file.try_clone().await?.into_std().await, size).await
}

impl TransferJob {
    pub(super) fn current_source_hash(&self) -> Option<[u8; 32]> {
        self.offered_hash.filter(|(number, _)| *number == self.file_num).map(|(_, hash)| hash)
    }

    pub fn matches_upload_resume(&self, digest: &FileTransferDigest) -> bool {
        digest.id == self.id && digest.is_identical && self.can_resume_upload(digest.file_num)
            && self.current_source_hash().is_some_and(|hash| digest.content_sha256[..] == hash[..])
    }

    pub fn can_resume_upload(&self, number: i32) -> bool {
        self.enable_overwrite_detection && self.is_resume && self.resume_verified && self.upload_cursor.is_some()
            && self.file_num == number && !self.file_confirmed()
            && self.upload_hashes.get(&number).is_some_and(|hash| Some(*hash) == self.current_source_hash())
            && self.files.get(number as usize).is_some_and(|entry| {
                entry.size <= u64::from(u32::MAX) && entry.modified_time != 0
            })
    }

    pub(super) async fn rescan_upload(&self) -> ResultType<Vec<FileEntry>> {
        let source = self.data_source.to_meta();
        let hidden = self.show_hidden;
        let files = tokio::task::spawn_blocking(move || recursive_files(&source, hidden, Listing::Transfer))
            .await.map_err(|err| anyhow!("{RESCAN} {err}"))??;
        self.verify_manifest(&files)?;
        self.verify_upload_sources(&files).await.map_err(|_| anyhow!(RESCAN))?;
        Ok(files)
    }

    // Keep the paused row (including its cancellation and saved metadata) in
    // the client while the rescan runs independently of the network watchdog.
    pub fn begin_upload_scan(&mut self) {
        if self.upload_scan.is_some() || !self.is_last_job {
            return;
        }
        let DataSource::FilePath(path) = &self.data_source else { return };
        let snapshot = TransferJob {
            data_source: DataSource::FilePath(path.clone()),
            show_hidden: self.show_hidden,
            file_num: self.file_num,
            saved_manifest: self.saved_manifest.clone(),
            upload_hashes: self.upload_hashes.clone(),
            ..Default::default()
        };
        self.upload_scan = Some(Check {
            task: tokio::spawn(async move { snapshot.rescan_upload().await }),
            cancelled: Arc::new(AtomicBool::new(false)),
        });
    }

    pub fn upload_scan_ready(&self) -> bool {
        self.upload_scan.as_ref().is_some_and(|scan| scan.task.is_finished())
    }

    pub fn upload_check_pending(&self) -> bool {
        self.upload_check.is_some()
    }

    // The transfer loop polls a single task per open handle. A duplicated
    // handle shares the file position; no data is read until it is rewound.
    pub(super) async fn prepare_upload_handle(&mut self) -> ResultType<bool> {
        let number = self.file_num;
        if self.hashed_handle == Some(number) {
            return Ok(true);
        }
        if let Some(check) = &self.upload_check {
            if !check.task.is_finished() {
                return Ok(false);
            }
            self.finish_upload_check().await?;
            return Ok(true);
        }
        let size = self.files.get(number as usize).ok_or_else(|| anyhow!(RESCAN))?.size;
        let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() else {
            bail!(RESCAN);
        };
        if size == 0 || size > u64::from(u32::MAX) || !file.metadata().await?.is_file() {
            if self.upload_hashes.contains_key(&number) || self.current_source_hash().is_some() {
                bail!(RESCAN);
            }
            self.hashed_handle = Some(number);
            return Ok(true);
        }
        let reader = file.try_clone().await?.into_std().await;
        self.upload_check = Some(start_hash(reader, size));
        Ok(false)
    }

    pub(super) async fn finish_upload_check(&mut self) -> ResultType<()> {
        let actual = self.upload_check.take().ok_or_else(|| anyhow!(RESCAN))?.finish().await
            .map_err(|_| anyhow!(RESCAN))?;
        let number = self.file_num;
        if self.upload_hashes.get(&number).is_some_and(|old| *old != actual)
            || self.current_source_hash().is_some_and(|old| old != actual)
        {
            self.resume_failed = true;
            bail!(RESCAN);
        }
        self.offered_hash = Some((number, actual));
        if !self.enable_overwrite_detection {
            // Legacy peers do not acknowledge individual files.
            self.upload_hashes.clear();
            self.upload_hashes.insert(number, actual);
        }
        self.hashed_handle = Some(number);
        Ok(())
    }

    // For direct readers without the network loop's prepare/poll step.
    pub(super) async fn bind_upload_handle(&mut self) -> ResultType<()> {
        if !self.prepare_upload_handle().await? {
            self.finish_upload_check().await?;
        }
        Ok(())
    }

    pub(super) async fn verify_upload_sources(&self, files: &[FileEntry]) -> ResultType<()> {
        let DataSource::FilePath(base) = &self.data_source else { bail!(RESCAN) };
        for (&number, expected) in &self.upload_hashes {
            let entry = files.get(number as usize).ok_or_else(|| anyhow!(RESCAN))?;
            if number < self.file_num || entry.size == 0 || entry.size > u64::from(u32::MAX) {
                bail!(RESCAN);
            }
            let path = join_validated_path(base, &entry.name)?;
            #[cfg(any(target_os = "android", all(test, unix)))]
            if self.is_document() {
                let (mut file, descriptor, _) = super::android::open(
                    path.to_str().ok_or_else(|| anyhow!(RESCAN))?.to_owned(),
                ).await?;
                let actual = hash_file(&mut file, entry.size).await;
                drop(file);
                descriptor.close("").await?;
                if actual? != *expected {
                    bail!(RESCAN);
                }
                continue;
            }
            let mut file = File::open(path).await?;
            if hash_file(&mut file, entry.size).await? != *expected {
                bail!(RESCAN);
            }
        }
        Ok(())
    }
}
