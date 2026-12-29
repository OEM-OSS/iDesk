use super::*;
use filetime::{set_file_mtime, FileTime};

struct Source(PathBuf);

impl Source {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("idesk-test-{}", hbb_common::uuid::Uuid::new_v4()));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn write(&self, name: &str, data: &[u8]) {
        let path = self.0.join(name);
        std::fs::write(&path, data).unwrap();
        set_file_mtime(path, FileTime::from_unix_time(1_700_000_000, 0)).unwrap();
    }

    fn job(&self, name: &str, cursor: i32) -> TransferJob {
        TransferJob::new_read(
            1, JobType::Generic, "peer".into(),
            DataSource::FilePath(TransferJob::join(&self.0, name)), cursor, false, false, true,
        ).unwrap().track_upload()
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn approve(file_num: i32, offset: u32) -> FileTransferSendConfirmRequest {
    FileTransferSendConfirmRequest {
        id: 1,
        file_num,
        union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)),
        ..Default::default()
    }
}

async fn send_first_block(job: &mut TransferJob) {
    job.init_data_stream_for_cm().await.unwrap().unwrap();
    assert!(job.confirm_upload_response(&approve(job.file_num, 0)).await);
    assert!(!job.read().await.unwrap().unwrap().data.is_empty());
}

#[test]
fn legacy_upload_cursor_cannot_skip_unpublished_files() {
    let dir = Source::new();
    dir.write("a", b"aaa");
    dir.write("b", b"bbb");
    for version in [None, Some(1)] {
        let mut job = dir.job("", 1);
        let mut old = serde_json::to_value(job.gen_meta()).unwrap();
        assert_eq!(old["cursor_version"], 2);
        old.as_object_mut().unwrap().remove("cursor_version");
        if let Some(version) = version {
            old["cursor_version"] = json!(version);
        }
        assert!(job.stage_resume(&[old.to_string()]).is_err());
    }
}

#[tokio::test]
async fn in_flight_hash_covers_the_file_after_the_conservative_cursor() {
    let dir = Source::new();
    dir.write("a", b"aaa");
    dir.write("b", b"bbb");
    let mut job = dir.job("", 0);
    send_first_block(&mut job).await;
    assert!(job.read().await.unwrap().unwrap().data.is_empty());
    send_first_block(&mut job).await;
    let meta = job.gen_meta();
    assert_eq!(meta.file_num, 0);
    assert_eq!(meta.upload_hashes.len(), 2);
    let saved = serde_json::to_string(&meta).unwrap();
    let mut replay = dir.job("", 0);
    replay.stage_resume(&[saved]).unwrap();
    assert_eq!(replay.gen_meta().upload_hashes, meta.upload_hashes);
    dir.write(&job.files[1].name, b"xyz");
    assert!(replay.resume_upload().await.is_err());
    assert!(replay.is_last_job && !replay.is_resume);
}

#[tokio::test]
async fn offset_needs_saved_hash_and_an_unchanged_open_handle() {
    let dir = Source::new();
    dir.write("file", b"abcdef");
    let mut job = dir.job("file", 0);
    let without_hash = serde_json::to_string(&job.gen_meta()).unwrap();
    send_first_block(&mut job).await;
    let saved = serde_json::to_string(&job.gen_meta()).unwrap();
    drop(job);
    for (meta, replace, allowed) in [
        (without_hash, false, false), (saved.clone(), false, true), (saved, true, false)
    ] {
        let mut replay = dir.job("file", 0);
        replay.stage_resume(&[meta]).unwrap();
        replay.resume_upload().await.unwrap();
        replay.init_data_stream_for_cm().await.unwrap().unwrap();
        if replace {
            // Same handle, size and mtime; only the unsent suffix changed
            // while the user was looking at the confirmation dialog.
            dir.write("file", b"abcxyz");
        }
        assert_eq!(replay.confirm_upload_response(&approve(0, 3)).await, allowed || replace);
        if allowed {
            assert_eq!(&replay.read().await.unwrap().unwrap().data[..], b"def");
        } else {
            assert!(replay.read().await.is_err());
        }
    }
}

#[tokio::test]
async fn background_checks_preserve_the_first_byte_and_reject_an_updated_source() {
    let dir = Source::new();
    dir.write("file", b"abcdef");
    let mut job = dir.job("file", 0);
    job.init_data_stream_for_cm().await.unwrap().unwrap();
    assert!(job.confirm_upload_response(&approve(0, 0)).await);
    assert!(!job.prepare_upload_handle().await.unwrap());
    while !job.prepare_upload_handle().await.unwrap() {
        tokio::task::yield_now().await;
    }
    assert_eq!(&job.read().await.unwrap().unwrap().data[..], b"abcdef");
    let saved = serde_json::to_string(&job.gen_meta()).unwrap();
    drop(job);
    dir.write("file", b"xyzxyz");
    let mut replay = dir.job("file", 0);
    replay.stage_resume(&[saved]).unwrap();
    replay.begin_upload_scan();
    replay.begin_upload_scan();
    while !replay.upload_scan_ready() {
        tokio::task::yield_now().await;
    }
    assert!(replay.resume_upload().await.is_err());
    assert!(replay.is_last_job && !replay.is_resume);
}
