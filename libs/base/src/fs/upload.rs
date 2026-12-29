use super::{get_recursive_files, join_validated_path, DataSource, DataStream, FileEntry, TransferJob, RESCAN};
use hbb_common::{
    anyhow::anyhow,
    bail,
    sha2::{Digest, Sha256},
    ResultType,
};
use std::{collections::BTreeMap, io::SeekFrom};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
};

// The replay cursor may still point to A when B is interrupted. Index both
// hashes by the verified manifest, never by a job id assigned by the UI.
pub(super) type SourceHashes = BTreeMap<i32, [u8; 32]>;

// Dropping a cancelled transfer also cancels its background reads.
#[derive(Debug)]
pub(super) struct Check<T>(tokio::task::JoinHandle<ResultType<T>>);

impl<T> Check<T> {
    pub(super) async fn finish(mut self) -> ResultType<T> {
        (&mut self.0).await.map_err(|_| anyhow!(RESCAN))?
    }
}

impl<T> Drop for Check<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn hash_file(file: &mut File, size: u64) -> ResultType<[u8; 32]> {
    let before = file.metadata().await?;
    if !before.is_file() || before.len() != size || file.seek(SeekFrom::Start(0)).await? != 0 {
        bail!(RESCAN);
    }
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 256 * 1024];
    let mut remaining = size;
    while remaining != 0 {
        let count = remaining.min(buf.len() as u64) as usize;
        file.read_exact(&mut buf[..count]).await?;
        hasher.update(&buf[..count]);
        remaining -= count as u64;
    }
    let after = file.metadata().await?;
    if after.len() != size || before.modified().ok() != after.modified().ok()
        || file.seek(SeekFrom::Start(0)).await? != 0
    {
        bail!(RESCAN);
    }
    Ok(hasher.finalize().into())
}

impl TransferJob {
    pub fn can_resume_upload(&self, number: i32) -> bool {
        self.is_resume && self.resume_verified && self.upload_cursor.is_some()
            && self.file_num == number && !self.file_confirmed()
            && self.upload_hashes.contains_key(&number)
            && self.files.get(number as usize).is_some_and(|entry| {
                entry.size <= u64::from(u32::MAX) && entry.modified_time != 0
            })
    }

    pub(super) async fn rescan_upload(&self) -> ResultType<Vec<FileEntry>> {
        let source = self.data_source.to_meta();
        let hidden = self.show_hidden;
        let files = tokio::task::spawn_blocking(move || get_recursive_files(&source, hidden))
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
        self.upload_scan = Some(Check(tokio::spawn(async move { snapshot.rescan_upload().await })));
    }

    pub fn upload_scan_ready(&self) -> bool {
        self.upload_scan.as_ref().is_some_and(|scan| scan.0.is_finished())
    }

    // The transfer loop polls a single task per open handle. A duplicated
    // handle shares the file position; no data is read until it is rewound.
    pub(super) async fn prepare_upload_handle(&mut self) -> ResultType<bool> {
        let number = self.file_num;
        if self.hashed_handle == Some(number) {
            return Ok(true);
        }
        if let Some(check) = &self.upload_check {
            if !check.0.is_finished() {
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
            if self.upload_hashes.contains_key(&number) {
                bail!(RESCAN);
            }
            self.hashed_handle = Some(number);
            return Ok(true);
        }
        let mut reader = file.try_clone().await?;
        self.upload_check = Some(Check(tokio::spawn(async move {
            hash_file(&mut reader, size).await
        })));
        Ok(false)
    }

    fn record_upload_hash(&mut self, number: i32, hash: [u8; 32]) -> ResultType<()> {
        if self.upload_hashes.get(&number).is_some_and(|old| *old != hash) {
            bail!(RESCAN);
        }
        if !self.enable_overwrite_detection {
            // Legacy peers do not acknowledge individual files.
            self.upload_hashes.clear();
        }
        self.upload_hashes.insert(number, hash);
        Ok(())
    }

    async fn finish_upload_check(&mut self) -> ResultType<()> {
        let actual = self.upload_check.take().ok_or_else(|| anyhow!(RESCAN))?.finish().await?;
        self.record_upload_hash(self.file_num, actual)?;
        self.hashed_handle = Some(self.file_num);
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
