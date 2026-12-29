use super::{
    android, android_descriptor::DocumentDescriptor, file_transfer_send_confirm_request,
    DataSource, DataStream, DigestCheckResult, FileDigest, FileTransferBlock, FileTransferDigest,
    FileTransferSendConfirmRequest, TransferJob, RESCAN,
};
use hbb_common::{anyhow::anyhow, bail, compress::decompress, ResultType};
use serde_json::{json, Value};
use std::convert::TryInto;
use tokio::{
    fs::File,
    io::{AsyncSeekExt, AsyncWriteExt},
    task::spawn_blocking,
};

#[derive(Debug, Default)]
pub(super) struct DocumentTransfer {
    pub(super) receiver: bool,
    reader: Option<DocumentDescriptor>,
    pending: Option<PendingWrite>,
    announced: Option<(i32, FileDigest)>,
    upload_overwrite_offered: Option<i32>,
    confirmed_file: Option<i32>,
    pub error: Option<String>,
}

impl DocumentTransfer {
    pub(super) fn receiver() -> Self {
        Self { receiver: true, ..Self::default() }
    }
}

#[derive(Debug)]
struct PendingWrite {
    file: File,
    descriptor: DocumentDescriptor,
    token: Value,
    path: String,
    file_num: i32,
    written: u64,
}

impl TransferJob {
    pub fn is_document(&self) -> bool {
        matches!(&self.data_source, DataSource::FilePath(path) if android::is_path(path))
    }

    pub async fn document_digest(
        &mut self,
        _can_resume: bool,
        digest: &FileTransferDigest,
    ) -> ResultType<DigestCheckResult> {
        if digest.id != self.id {
            bail!("Wrong id");
        }
        if self.document_transfer.pending.as_ref().is_some_and(|p| p.file_num == digest.file_num) {
            bail!("Unexpected digest for an active file");
        }
        // Publish the previous document against its own announcement.
        self.finish_document().await?;
        let path = self.document_path(digest.file_num as usize)?;
        let state = &mut self.document_transfer;
        state.confirmed_file = None;
        state.upload_overwrite_offered = None;
        state.announced = None;
        // SAF has no durable staging identity. A fresh digest can restart
        // from byte zero, but must never reuse an interrupted document.
        let request = digest.clone();
        let result = spawn_blocking(move || {
            super::is_write_need_confirmation(false, &path, &request)
        })
        .await??;
        self.is_resume = false;
        if !self.is_remote && matches!(result, DigestCheckResult::NeedConfirm(_)) {
            state.upload_overwrite_offered = Some(digest.file_num);
        }
        state.announced = Some((digest.file_num, FileDigest {
            size: digest.file_size,
            modified: digest.last_modified,
            content_sha256: digest.content_sha256.as_ref().try_into().ok(),
            ..Default::default()
        }));
        Ok(result)
    }

    pub(super) fn confirm_document(&mut self, request: &FileTransferSendConfirmRequest) -> bool {
        if request.id != self.id {
            return true;
        }
        if matches!(request.union, Some(file_transfer_send_confirm_request::Union::OffsetBlk(n)) if n != 0) {
            // A forced offset must not leave an implicit overwrite offer active.
            self.document_transfer.upload_overwrite_offered = None;
            self.document_transfer.confirmed_file = None;
            self.document_transfer.error = Some(RESCAN.to_owned());
            return false;
        }
        if self.document_transfer.pending.is_some() {
            return true;
        }
        if matches!(request.union, Some(file_transfer_send_confirm_request::Union::Skip(true))) {
            if self.document_transfer.announced.as_ref().is_some_and(|(number, _)| *number != request.file_num) {
                return true;
            }
            self.document_transfer.announced = None;
        }
        self.document_transfer.upload_overwrite_offered = None;
        let overwrite = matches!(
            request.union,
            Some(file_transfer_send_confirm_request::Union::OffsetBlk(0))
                | Some(file_transfer_send_confirm_request::Union::Skip(false))
        );
        self.document_transfer.confirmed_file = (overwrite
            && self.files.get(request.file_num as usize).is_some())
        .then_some(request.file_num);
        true
    }

    fn document_path(&self, file_num: usize) -> ResultType<String> {
        let DataSource::FilePath(base) = &self.data_source else {
            bail!("Not a document transfer");
        };
        let entry = self
            .files
            .get(file_num)
            .ok_or(anyhow!("Wrong file number"))?;
        super::validate_file_name_no_traversal(&entry.name)?;
        Ok(Self::join(base, &entry.name).to_string_lossy().into_owned())
    }

    pub(super) async fn open_document_stream(&mut self) -> ResultType<bool> {
        if let Some(error) = &self.document_transfer.error {
            self.file_num = self.files.len() as i32;
            self.data_stream.take();
            bail!("{}", error);
        }
        if self.file_num as usize >= self.files.len() {
            self.data_stream.take();
            return Ok(true);
        }
        if self.data_stream.is_some() {
            return Ok(false);
        }
        let result = android::open(self.document_path(self.file_num as usize)?).await;
        self.file_confirmed = false;
        self.file_is_waiting = false;
        match result {
            Ok((file, descriptor, digest)) => {
                let entry = self
                    .files
                    .get_mut(self.file_num as usize)
                    .ok_or(anyhow!("Wrong file number"))?;
                entry.modified_time = digest.map_or(0, |(modified, _)| modified);
                entry.size = digest.map_or(entry.size, |(_, size)| size);
                self.data_stream = Some(DataStream::FileStream(file));
                self.document_transfer.reader = Some(descriptor);
            }
            Err(error) => {
                self.fail_document_read(error.to_string());
                return Err(error);
            }
        }
        Ok(false)
    }

    pub(super) async fn finish_document_read(&mut self) -> ResultType<()> {
        self.data_stream.take();
        let descriptor = self
            .document_transfer
            .reader
            .take()
            .ok_or(anyhow!("No open document reader"))?;
        let result = descriptor.close("").await;
        if let Err(error) = &result {
            self.fail_document_read(error.to_string());
        }
        result
    }

    pub(super) fn fail_document_read(&mut self, error: String) {
        self.document_transfer.error = Some(error);
        self.file_num = self.files.len() as i32;
        self.file_confirmed = false;
        self.file_is_waiting = false;
        self.document_transfer.reader.take();
    }

    pub(super) async fn write_document(&mut self, block: FileTransferBlock) -> ResultType<()> {
        if let Some(error) = &self.document_transfer.error {
            bail!("{}", error);
        }
        let result = self.write_document_block(&block).await;
        if let Err(error) = &result {
            self.document_transfer.error = Some(error.to_string());
            if let Err(cleanup_error) = self.cancel_document().await {
                const CLEANUP_ERROR_LOG_INTERVAL: std::time::Duration =
                    std::time::Duration::from_secs(60);
                hbb_common::throttled_log!(
                    CLEANUP_ERROR_LOG_INTERVAL,
                    warn,
                    "Failed to clean up document transfer {}: {}",
                    self.id,
                    cleanup_error
                );
            }
        }
        result
    }

    async fn write_document_block(&mut self, block: &FileTransferBlock) -> ResultType<()> {
        if self.is_resume {
            bail!("Document transfers must be restarted after interruption");
        }
        if self.enable_overwrite_detection
            && self.document_transfer.announced.as_ref().map(|(number, _)| *number) != Some(block.file_num)
        {
            bail!(RESCAN);
        }
        let path = self.document_path(block.file_num as usize)?;
        if self.document_transfer.pending.as_ref().map(|p| (p.file_num, &p.path))
            != Some((block.file_num, &path))
        {
            self.finish_document().await?;
            let confirmed = self.document_transfer.confirmed_file.take();
            let offered = self.document_transfer.upload_overwrite_offered.take();
            // As on disk, 1.5.5 may omit SendConfirm after an upload prompt.
            // A download never gets implicit permission to replace a document.
            let overwrite = confirmed == Some(block.file_num)
                || (!self.is_remote && confirmed.is_none()
                    && (!self.enable_overwrite_detection || offered == Some(block.file_num)));
            self.document_transfer.pending = Some(begin_write(path, block.file_num, overwrite).await?);
            self.file_num = block.file_num;
        }
        let pending = self
            .document_transfer
            .pending
            .as_mut()
            .ok_or(anyhow!("No open document"))?;
        let data = if block.compressed {
            std::borrow::Cow::Owned(decompress(&block.data))
        } else {
            std::borrow::Cow::Borrowed(block.data.as_ref())
        };
        pending.file.write_all(&data).await?;
        pending.written = pending.written.checked_add(data.len() as u64)
            .ok_or_else(|| anyhow!(RESCAN))?;
        self.finished_size += data.len() as u64;
        self.transferred += block.data.len() as u64;
        if block.data.is_empty() {
            self.finish_document().await?;
        }
        Ok(())
    }

    pub async fn finish_document(&mut self) -> ResultType<()> {
        if let Some(error) = &self.document_transfer.error {
            bail!("{}", error);
        }
        let state = &mut self.document_transfer;
        let Some(pending) = state.pending.as_mut() else {
            return Ok(());
        };
        // Keep the token on the job while hashing so a cancelled verification
        // can still close and discard the exact temporary document.
        let expected = state.announced.as_ref()
            .and_then(|(number, digest)| (*number == pending.file_num).then_some(digest));
        let checked = verify_write(pending, expected, self.enable_overwrite_detection).await;
        state.announced = None;
        let pending = state.pending.take().ok_or_else(|| anyhow!("No open document"))?;
        let result = finish_write(pending, checked).await;
        if let Err(error) = &result {
            self.document_transfer.error = Some(error.to_string());
        }
        result
    }

    pub async fn cancel_document(&mut self) -> ResultType<()> {
        self.document_transfer.announced = None;
        self.document_transfer.confirmed_file = None;
        self.document_transfer.upload_overwrite_offered = None;
        let Some(pending) = self.document_transfer.pending.take() else {
            return Ok(());
        };
        let PendingWrite {
            file,
            descriptor,
            path,
            token,
            ..
        } = pending;
        drop(file);
        let result = descriptor.close("Document transfer canceled").await;
        discard_write(path, token, result).await
    }

    pub(super) async fn seek_document(&mut self, offset: u64) -> ResultType<()> {
        use std::os::unix::fs::MetadataExt;

        let Some(DataStream::FileStream(file)) = self.data_stream.as_mut() else {
            bail!("Document receives must be restarted after interruption");
        };
        let entry = self
            .files
            .get(self.file_num as usize)
            .ok_or(anyhow!("Wrong file number"))?;
        if offset > 0 && entry.modified_time == 0 {
            bail!(
                "Cannot resume a document with an unknown modification time; restart the transfer"
            );
        }
        if !self.file_is_waiting || offset > entry.size || entry.size > u64::from(u32::MAX) {
            bail!(RESCAN);
        }
        let metadata = file.metadata().await?;
        if !metadata.is_file() || metadata.mtime().max(0) as u64 != entry.modified_time
            || metadata.len() != entry.size
            || file.seek(std::io::SeekFrom::Start(offset)).await? != offset
        {
            bail!(RESCAN);
        }
        self.finished_size += offset;
        self.transferred += offset;
        Ok(())
    }
}

async fn begin_write(path: String, file_num: i32, overwrite: bool) -> ResultType<PendingWrite> {
    spawn_blocking(move || {
        let token = android::request(json!({
            "op": "begin", "path": path, "overwrite": overwrite
        }))?;
        let file = android::take_file(&token["fd"])?;
        let descriptor = DocumentDescriptor::new(&token)?;
        Ok(PendingWrite {
            file: File::from_std(file),
            descriptor,
            token,
            path,
            file_num,
            written: 0,
        })
    })
    .await?
}

async fn verify_write(
    pending: &mut PendingWrite,
    expected: Option<&FileDigest>,
    require_digest: bool,
) -> ResultType<()> {
    pending.file.flush().await?;
    if (require_digest && expected.is_none()) || expected.is_some_and(|digest| pending.written != digest.size) {
        bail!(RESCAN);
    }
    pending.file.sync_all().await?;
    if let Some(hash) = expected.and_then(|digest| digest.content_sha256) {
        // DocumentTree.begin opens the staging descriptor in rw mode. Hash
        // its actual contents before closing the provider's error channel.
        let actual = super::upload::hash_file(&mut pending.file, pending.written)
            .await.map_err(|_| anyhow!(RESCAN))?;
        if actual != hash {
            bail!(RESCAN);
        }
    }
    Ok(())
}

async fn finish_write(pending: PendingWrite, checked: ResultType<()>) -> ResultType<()> {
    let PendingWrite {
        file,
        descriptor,
        path,
        token,
        ..
    } = pending;
    drop(file);
    let message = checked
        .as_ref()
        .err()
        .map(ToString::to_string)
        .unwrap_or_default();
    let closed = descriptor.close(&message).await;
    let result = match (checked, closed) {
        (Err(error), Err(close_error)) => Err(anyhow!(
            "{}; closing document failed: {}",
            error,
            close_error
        )),
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(()),
    };
    if result.is_err() {
        return discard_write(path, token, result).await;
    }
    spawn_blocking(move || {
        android::request(json!({
            "op": "finish", "path": path, "token": token
        }))
    })
    .await??;
    Ok(())
}

async fn discard_write(path: String, token: Value, result: ResultType<()>) -> ResultType<()> {
    let cleanup: ResultType<()> = async {
        spawn_blocking(move || {
            android::request(json!({
                "op": "discard", "path": path, "token": token
            }))
        })
        .await??;
        Ok(())
    }
    .await;
    match (result, cleanup) {
        (Err(error), Err(cleanup)) => {
            bail!("{}; temporary document cleanup failed: {}", error, cleanup)
        }
        (Err(error), _) | (_, Err(error)) => Err(error),
        _ => Ok(()),
    }
}
