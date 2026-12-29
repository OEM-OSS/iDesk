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
    assert!(job.poll_read_digest().await.unwrap().is_none());
    assert!(job.upload_check_pending());
    assert!(!job.job_completed());
    // No response can approve an offer the peer has not even seen.
    assert!(job.confirm(&approve(0, 0)).await);
    assert!(!job.file_confirmed());
    assert!(job.hashed_handle.is_none());
    while !job.prepare_upload_handle().await.unwrap() {
        tokio::task::yield_now().await;
    }
    let digest = job.poll_read_digest().await.unwrap().unwrap();
    assert_eq!(digest.content_sha256.len(), 32);
    assert!(job.confirm_upload_response(&approve(0, 0)).await);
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

#[tokio::test]
async fn both_senders_hash_before_confirmation_and_recheck_the_same_handle_on_resume() {
    use hbb_common::sha2::{Digest, Sha256};

    let dir = Source::new();
    for tracked in [false, true] {
        for change in [false, true] {
            dir.write("same", b"abcdef");
            let mut job = dir.job("same", 0);
            if tracked {
                send_first_block(&mut job).await;
                let saved = serde_json::to_string(&job.gen_meta()).unwrap();
                drop(job);
                job = dir.job("same", 0);
                job.stage_resume(&[saved]).unwrap();
                job.resume_upload().await.unwrap();
            } else {
                // Controlled-side reads have no client upload cursor.
                job.upload_cursor = None;
                job.is_resume = true;
            }
            let digest = loop {
                if let Some(digest) = job.poll_read_digest().await.unwrap() {
                    break digest;
                }
                assert!(job.upload_check_pending());
                tokio::task::yield_now().await;
            };
            assert_eq!(&digest.content_sha256[..], &Sha256::digest(b"abcdef")[..]);
            assert!(digest.is_resume);
            assert!(job.poll_read_digest().await.unwrap().is_none());
            if tracked {
                let mut answer = FileTransferDigest {
                    id: job.id(), is_identical: true, transferred_size: 3, ..Default::default()
                };
                assert!(!job.matches_upload_resume(&answer));
                answer.content_sha256 = vec![0; 32].into();
                assert!(!job.matches_upload_resume(&answer));
                answer.content_sha256 = digest.content_sha256;
                assert!(job.matches_upload_resume(&answer));
            }
            if change {
                dir.write("same", b"abcxyz");
            }
            assert!(job.confirm(&approve(0, 3)).await);
            assert!(job.poll_read_digest().await.unwrap().is_none());
            assert!(job.upload_check_pending());
            assert_eq!(job.finished_size(), 0);
            let result = job.read().await;
            if change {
                assert_eq!(result.unwrap_err().to_string(), RESCAN);
                assert_eq!(job.finished_size(), 0);
            } else {
                assert_eq!(&result.unwrap().unwrap().data[..], b"def");
                assert_eq!(job.finished_size(), 6);
            }
        }
    }
}

#[tokio::test]
async fn a_new_hash_cannot_authorize_a_missing_saved_upload_hash_or_hide_a_legacy_skip() {
    let dir = Source::new();
    dir.write("same", b"abcdef");
    let mut job = dir.job("same", 0);
    let saved = serde_json::to_string(&job.gen_meta()).unwrap();
    job.stage_resume(&[saved]).unwrap();
    job.resume_upload().await.unwrap();
    job.init_data_stream_for_cm().await.unwrap().unwrap();
    assert!(job.current_source_hash().is_some());
    assert!(!job.can_resume_upload(0));
    let mut skip = approve(0, 0);
    skip.set_skip(true);
    assert!(job.confirm_upload_response(&skip).await);
    assert!(job.file_skipped() && job.job_skipped());
    assert_eq!(job.job_error().as_deref(), Some("skipped"));
}
