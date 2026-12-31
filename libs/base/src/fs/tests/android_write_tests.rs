use super::*;
use super::super::super::{confirm_direct_read, DigestCheckResult, FileTransferDigest, RESCAN};

fn document_receiver(path: &str, download: bool) -> TransferJob {
    let files = ["notes.txt", "new.txt"].map(|name| FileEntry {
        name: name.to_owned(),
        ..Default::default()
    });
    TransferJob::new_write(
        1, JobType::Generic, String::new(), DataSource::FilePath(path.into()),
        0, false, download, true,
    ).with_files(files.to_vec()).unwrap()
}

fn digest(number: i32, size: u64) -> FileTransferDigest {
    FileTransferDigest { id: 1, file_num: number, file_size: size, ..Default::default() }
}

async fn active_document_cannot_be_skipped_without_overwrite_detection(path: &str) {
    let mut job = document_receiver(&format!("{path}/verified/skip"), true);
    job.enable_overwrite_detection = false;
    confirm_overwrite(&mut job, 0).await;
    job.write(block(0, b"abcd")).await.unwrap();
    assert_eq!(job.pending_download_number(), None);
    assert_eq!(job.pending_document_number(), Some(0));
    assert_eq!(job.note_unreadable_download(0), None);
    assert_eq!(job.note_unreadable_download(1), Some("new.txt"));
    job.cancel_document().await.unwrap();
}

pub(super) async fn upload_offers_are_single_use_and_file_specific(path: &str, output: &Path) {
    active_document_cannot_be_skipped_without_overwrite_detection(path).await;
    for download in [false, true] {
        for announced in [false, true] {
            std::fs::write(output, b"original").unwrap();
            let mut job = document_receiver(path, download);
            if announced {
                job.document_digest(false, &digest(0, 3)).await.unwrap();
            }
            assert_eq!(job.download_error_number(0, true), if announced { 0 } else { -1 });
            assert_eq!(job.download_error_number(1, true), -1);
            confirm_overwrite(&mut job, 1).await;
            let error = job.write(block(1, b"bad")).await.unwrap_err();
            assert_eq!(error.to_string(), RESCAN);
            assert_eq!(std::fs::read(output).unwrap(), b"original");
        }
    }

    for confirm in [false, true] {
        std::fs::write(output, b"original").unwrap();
        let mut job = document_receiver(path, false);
        assert!(matches!(
            job.document_digest(false, &digest(0, 3)).await.unwrap(),
            DigestCheckResult::NeedConfirm(_)
        ));
        // A 1.5.5 uploader may send the first block instead of SendConfirm.
        if confirm {
            confirm_overwrite(&mut job, 0).await;
        }
        job.write(block(0, b"new")).await.unwrap();
        job.finish_upload_file().await.unwrap();
        assert!(job.write(block(0, b"bad")).await.is_err());
        assert_eq!(std::fs::read(output).unwrap(), b"new");
    }

    for case in ["download", "other-file", "skipped", "new-target", "different-confirmation"] {
        std::fs::write(output, b"original").unwrap();
        let mut job = document_receiver(path, case == "download");
        let file_num = (case == "other-file" || case == "new-target") as i32;
        let offered = (case == "new-target") as i32;
        let result = job.document_digest(false, &digest(offered, 3)).await.unwrap();
        assert_eq!(matches!(result, DigestCheckResult::NoSuchFile), case == "new-target");
        if case == "skipped" {
            let mut skip = FileTransferSendConfirmRequest { id: 1, ..Default::default() };
            skip.set_skip(true);
            job.confirm(&skip).await;
        } else if case == "different-confirmation" {
            confirm_overwrite(&mut job, 1).await;
        }
        assert!(job.write(block(file_num, b"bad")).await.is_err(), "{case}");
        assert_eq!(std::fs::read(output).unwrap(), b"original");
    }
}

pub(super) async fn only_publish_announced_bytes(path: &str, output: &Path) {
    for case in ["short", "long", "eof", "next-digest", "late-skip"] {
        let mut job = document_receiver(path, case == "eof");
        let size = if case == "long" { 1 } else { 8 };
        job.document_digest(false, &digest(0, size)).await.unwrap();
        confirm_overwrite(&mut job, 0).await;
        job.write(block(0, b"data")).await.unwrap();
        if case == "late-skip" {
            let mut skip = FileTransferSendConfirmRequest { id: 1, ..Default::default() };
            skip.set_skip(true);
            job.confirm(&skip).await;
            assert_eq!(job.file_num, 0);
            assert!(!job.file_skipped());
        }
        let error = match case {
            "eof" => job.write(block(0, b"")).await.unwrap_err(),
            "next-digest" => job.document_digest(false, &digest(1, 0)).await.err().unwrap(),
            _ => job.finish_upload_file().await.unwrap_err(),
        };
        assert_eq!(error.to_string(), RESCAN, "{case}");
        assert!(!output.exists(), "{case}");
        assert!(job.finish_upload_file().await.is_err());
    }

    let mut job = document_receiver(path, true);
    let data = vec![b'x'; 4096];
    job.document_digest(false, &digest(0, 4098)).await.unwrap();
    confirm_overwrite(&mut job, 0).await;
    job.write(block(0, b"ok")).await.unwrap();
    let mut compressed = block(0, &hbb_common::compress::compress(&data));
    compressed.compressed = true;
    job.write(compressed).await.unwrap();
    job.write(block(0, b"")).await.unwrap();
    assert_eq!(std::fs::read(output).unwrap(), [b"ok".as_slice(), &data].concat());
}

pub(super) async fn resume_checks_the_open_document(path: &str, output: &Path) {
    for case in ["valid", "past-end", "too-large", "changed"] {
        std::fs::write(output, b"old contents").unwrap();
        let mut job = sending(&format!("{path}/notes.txt"), true);
        job.init_data_stream_for_cm().await.unwrap();
        if case == "too-large" {
            job.files[0].size = u64::from(u32::MAX) + 1;
        } else if case == "changed" {
            std::fs::write(output, b"changed").unwrap();
        }
        let mut request = FileTransferSendConfirmRequest { id: job.id(), ..Default::default() };
        request.set_offset_blk(if case == "past-end" { 13 } else { 4 });
        if case == "valid" {
            assert!(job.confirm(&request).await);
            assert_eq!(job.read().await.unwrap().unwrap().data.as_ref(), b"contents");
        } else {
            assert!(!job.confirm(&request).await, "{case}");
            assert_eq!(job.job_error().as_deref(), Some(RESCAN));
            assert!(job.read().await.is_err());
        }
    }
}

pub(super) async fn verify_staged_contents_before_publishing(path: &str, output: &Path) {
    use hbb_common::sha2::{Digest, Sha256};
    use std::io::Write;

    let staging = output.with_extension("staging");
    for download in [false, true] {
        for case in ["verified", "legacy", "wrong-hash", "tampered", "write-only", "offset", "cancel"] {
            std::fs::write(output, b"original").unwrap();
            let mut job = document_receiver(&format!("{path}/verified/{case}"), download);
            job.is_resume = true;
            let mut offer = digest(0, 4);
            offer.is_resume = true;
            offer.content_sha256 = match case {
                "legacy" => Vec::new(),
                "wrong-hash" => Sha256::digest(b"abcd!").to_vec(),
                _ => Sha256::digest(b"abcd").to_vec(),
            }.into();
            assert!(matches!(
                job.document_digest(true, &offer).await.unwrap(),
                DigestCheckResult::NeedConfirm(d) if d.transferred_size == 0 && d.content_sha256.is_empty()
            ));
            assert!(!job.is_resume);
            if case == "offset" {
                let mut request = FileTransferSendConfirmRequest { id: job.id(), ..Default::default() };
                request.set_offset_blk(2);
                assert!(!job.confirm(&request).await);
                assert_eq!(job.job_error().as_deref(), Some(RESCAN));
                assert!(job.write(block(0, b"cd")).await.is_err());
            } else {
                confirm_overwrite(&mut job, 0).await;
                job.write(block(0, b"ab")).await.unwrap();
                job.write(block(0, b"cd")).await.unwrap();
                assert_eq!(std::fs::read(output).unwrap(), b"original");
                if case == "cancel" {
                    job.cancel_document().await.unwrap();
                } else {
                    if case == "tampered" {
                        // Tokio has completed the first write before accepting the
                        // second one. Change those bytes without changing the length.
                        std::fs::File::options().write(true).open(&staging).unwrap()
                            .write_all(b"xy").unwrap();
                    }
                    let result = if download {
                        job.write(block(0, b"")).await
                    } else {
                        job.finish_upload_file().await
                    };
                    if matches!(case, "verified" | "legacy") {
                        result.unwrap();
                    } else {
                        assert_eq!(result.unwrap_err().to_string(), RESCAN, "{case}");
                        assert!(job.finish_upload_file().await.is_err());
                    }
                }
            }
            let expected: &[u8] = if matches!(case, "verified" | "legacy") {
                b"abcd"
            } else {
                b"original"
            };
            assert_eq!(std::fs::read(output).unwrap(), expected, "{case}");
            assert!(!staging.exists(), "{case}");
        }
    }
}

pub(super) async fn reject_malformed_document_hashes(path: &str, output: &Path) {
    for (download, detection) in [(true, true), (false, true), (false, false)] {
        for len in [1, 31, 33] {
            std::fs::write(output, b"original").unwrap();
            let mut job = document_receiver(&format!("{path}/verified/invalid"), download);
            job.enable_overwrite_detection = detection;
            // Neither a previous valid offer nor a legacy uploader's implicit
            // overwrite permission may survive a malformed announcement.
            let mut offer = digest(0, 4);
            job.document_digest(false, &offer).await.unwrap();
            confirm_overwrite(&mut job, 0).await;
            offer.content_sha256 = vec![7; len].into();
            let error = job.document_digest(false, &offer).await.err().unwrap();
            assert_eq!(error.to_string(), RESCAN);
            assert_eq!(job.job_error().as_deref(), Some(RESCAN));
            assert!(job.write(block(0, b"abcd")).await.is_err());
            assert!(job.finish_document().await.is_err());
            assert!(!output.with_extension("staging").exists());
            assert_eq!(std::fs::read(output).unwrap(), b"original");
        }
    }
}

pub(super) async fn finish_documents_in_background(
    path: &str,
    output: &Path,
    cancel_on_close: FinishCancel,
) {
    use hbb_common::sha2::{Digest, Sha256};

    let staging = output.with_extension("staging");
    for case in ["valid", "legacy", "wrong-hash", "cancel", "interrupt", "cancel-on-close"] {
        std::fs::write(output, b"original").unwrap();
        let mut job = document_receiver(&format!("{path}/verified/{case}"), true);
        job.background_finish = true;
        let mut offer = digest(0, 4);
        offer.content_sha256 = match case {
            "legacy" => Vec::new(),
            "wrong-hash" => Sha256::digest(b"bad!").to_vec(),
            _ => Sha256::digest(b"abcd").to_vec(),
        }.into();
        job.document_digest(false, &offer).await.unwrap();
        confirm_overwrite(&mut job, 0).await;
        job.write(block(0, b"abcd")).await.unwrap();
        job.write(block(0, b"")).await.unwrap();
        assert_eq!(job.pending_document_number(), Some(0));
        assert!(staging.exists());
        assert_eq!(std::fs::read(output).unwrap(), b"original");

        let cancel = if case == "cancel-on-close" {
            cancel_on_close.clone()
        } else {
            FinishCancel::default()
        };
        let work = job.take_document_finish(cancel.clone());
        assert_eq!(job.pending_document_number(), None);
        drop(job);
        if matches!(case, "cancel" | "interrupt") {
            cancel.cancel(case == "cancel");
        }
        let result = tokio::spawn(work).await.unwrap();
        if matches!(case, "valid" | "legacy") {
            result.unwrap();
            assert_eq!(std::fs::read(output).unwrap(), b"abcd");
        } else {
            assert_eq!(result.unwrap_err().to_string(), RESCAN, "{case}");
            assert_eq!(std::fs::read(output).unwrap(), b"original", "{case}");
        }
        assert!(!staging.exists(), "{case}");
    }
    assert!(cancel_on_close.discard());
}

pub(super) async fn reject_document_blocks_after_eof(path: &str, output: &Path) {
    for data in [b"".as_slice(), b"extra".as_slice()] {
        std::fs::write(output, b"original").unwrap();
        let mut job = document_receiver(&format!("{path}/verified/after-eof"), true);
        job.background_finish = true;
        job.document_digest(false, &digest(0, 4)).await.unwrap();
        confirm_overwrite(&mut job, 0).await;
        job.write(block(0, b"abcd")).await.unwrap();
        job.write(block(0, b"")).await.unwrap();
        assert_eq!(job.pending_document_number(), Some(0));
        assert!(job.document_digest(false, &digest(0, 4)).await.is_err());
        assert_eq!(job.write(block(0, data)).await.unwrap_err().to_string(), RESCAN);
        assert_eq!(job.pending_document_number(), None);
        assert_eq!(job.job_error().as_deref(), Some(RESCAN));
        assert_eq!(std::fs::read(output).unwrap(), b"original");
        assert!(!output.with_extension("staging").exists());
    }
}

pub(super) async fn queue_next_document_after_publication(path: &str, output: &Path) {
    use super::super::super::{FinishBoundary, FinishQueue};
    use hbb_common::sha2::{Digest, Sha256};
    use tokio::time::{timeout, Duration};

    let limit = Duration::from_secs(10);
    for case in ["valid", "wrong-hash", "cancel"] {
        std::fs::write(output, b"original").unwrap();
        let mut job = document_receiver(&format!("{path}/verified/{case}"), false);
        let mut queue = FinishQueue::default();
        let mut offer = digest(0, 4);
        offer.content_sha256 = Sha256::digest(b"abcd").to_vec().into();
        job.document_digest(false, &offer).await.unwrap();
        let data = if case == "wrong-hash" { b"bad!" } else { b"abcd" };
        assert_eq!(queue.submit(&mut job, FinishBoundary::Block(0), "data"), Some("data"));
        job.write(block(0, data)).await.unwrap();
        // No explicit EOF from this peer. The next digest must finish the
        // previous file with its own hash before opening the next writer.
        assert!(queue.submit(&mut job, FinishBoundary::Digest(1), "digest").is_none());
        assert_eq!(job.pending_document_number(), None);
        if case == "cancel" {
            // This test runs on the current-thread runtime, before the worker's first poll.
            assert!(queue.submit(&mut job, FinishBoundary::Cancel, "cancel").is_none());
        }
        let (id, number, event) = timeout(limit, queue.next()).await.unwrap();
        assert_eq!((id, number), (job.id(), 0));
        assert!(!output.with_extension("staging").exists());
        if case == "valid" {
            assert_eq!(event.unwrap(), "digest");
            assert_eq!(std::fs::read(output).unwrap(), b"abcd");
            job.document_digest(false, &digest(1, 2)).await.unwrap();
            confirm_overwrite(&mut job, 1).await;
            job.write(block(1, b"ok")).await.unwrap();
            assert!(queue.submit(&mut job, FinishBoundary::Done, "done").is_none());
            let (_, number, event) = timeout(limit, queue.next()).await.unwrap();
            assert_eq!((number, event.unwrap()), (1, "done"));
            assert_eq!(std::fs::read(output).unwrap(), b"ok");
        } else {
            if case == "cancel" {
                assert_eq!(event.unwrap(), "cancel");
            } else {
                assert_eq!(event.unwrap_err().to_string(), RESCAN);
            }
            assert_eq!(std::fs::read(output).unwrap(), b"original");
        }
        assert!(!queue.is_pending(job.id()));
        assert!(!output.with_extension("staging").exists());
        timeout(limit, queue.shutdown()).await.unwrap();
    }
}

pub(super) async fn reject_changed_document_with_matching_metadata(path: &str, output: &Path) {
    use filetime::{set_file_mtime, FileTime};
    use hbb_common::sha2::{Digest, Sha256};

    let stamp = FileTime::from_unix_time(12, 0);
    std::fs::write(output, b"old contents").unwrap();
    set_file_mtime(output, stamp).unwrap();
    let mut sender = sending(&format!("{path}/notes.txt"), true);
    let offer = match sender.poll_read_digest().await.unwrap() {
        Some(offer) => offer,
        None => {
            assert!(sender.upload_check_pending());
            sender.finish_upload_check().await.unwrap();
            sender.poll_read_digest().await.unwrap().unwrap()
        }
    };
    assert_eq!(offer.content_sha256.as_ref(), &Sha256::digest(b"old contents")[..]);
    std::fs::write(output, b"new contents").unwrap();
    set_file_mtime(output, stamp).unwrap();
    let mut request = FileTransferSendConfirmRequest { id: sender.id(), ..Default::default() };
    request.set_offset_blk(4);
    // The second hash may be deferred until read(). No changed byte may escape.
    sender.confirm(&request).await;
    assert!(sender.read().await.is_err());
    assert_eq!(sender.job_error().as_deref(), Some(RESCAN));
}

pub(super) fn open_source(output: &Path, request: &Value) -> ResultType<Value> {
    use std::{fs::File, io::Write, os::fd::IntoRawFd};

    let fd = if request["path"].as_str().unwrap().ends_with("stream.txt") {
        let (reader, mut writer) = std::os::unix::net::UnixStream::pair()?;
        writer.write_all(&std::fs::read(output)?)?;
        reader.into_raw_fd()
    } else {
        let file = File::open(output)?;
        let replacement = output.with_extension("replacement");
        if replacement.exists() {
            std::fs::rename(replacement, output)?;
        }
        file.into_raw_fd()
    };
    Ok(json!({"fd": fd, "descriptor": request["path"]}))
}

pub(super) async fn replacement_preserves_opened_digest(path: &str, output: &Path) {
    use filetime::{set_file_mtime, FileTime};

    std::fs::write(output, b"old contents").unwrap();
    set_file_mtime(output, FileTime::from_unix_time(1, 0)).unwrap();
    let replacement = output.with_extension("replacement");
    std::fs::write(&replacement, b"new contents").unwrap();
    set_file_mtime(&replacement, FileTime::from_unix_time(2, 0)).unwrap();
    let path = format!("{path}/notes.txt");
    let mut sender = sending(&path, true);
    assert_eq!(
        sender.init_data_stream_for_cm().await.unwrap(),
        Some((1, 12))
    );
    confirm_overwrite(&mut sender, 0).await;
    assert_eq!(
        sender.read().await.unwrap().unwrap().data.as_ref(),
        b"old contents"
    );
    assert!(sender.read().await.unwrap().unwrap().data.is_empty());
    let mut next = sending(&path, true);
    assert_eq!(next.init_data_stream_for_cm().await.unwrap(), Some((2, 12)));
}

pub(super) async fn failed_block_cleans_pending_receive(path: &str, output: &Path) {
    for name in ["write-error.txt", "write-error-broken.txt"] {
        let mut job = receiving(&format!("{path}/{name}"));
        job.is_remote = false;
        let block = block(0, b"more data");
        // Tokio queues the first write and reports its I/O failure on the next block.
        job.write(block.clone()).await.unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"partial");
        let error = job.write(block).await.unwrap_err();
        assert!(error.downcast_ref::<std::io::Error>().is_some());
        assert_eq!(job.job_error(), Some(error.to_string()));
        assert!(
            !output.exists(),
            "A failed receive must discard partial data"
        );
    }
}

pub(super) async fn failed_finalization_discards_partial_data(path: &str, output: &Path) {
    for name in ["write-error.txt", "broken.txt", "discard-error-broken.txt"] {
        let mut job = receiving(&format!("{path}/{name}"));
        confirm_overwrite(&mut job, 0).await;
        job.write(block(0, b"partial data")).await.unwrap();
        let error = job.finish_document().await.unwrap_err();
        assert_eq!(job.job_error(), Some(error.to_string()));
        if name.ends_with("broken.txt") {
            assert!(error.to_string().contains("Provider read failed"));
        } else {
            assert!(error.downcast_ref::<std::io::Error>().is_some());
        }
        if name.starts_with("discard-error") {
            assert!(error.to_string().contains("Provider cleanup failed"));
            assert!(output.exists());
            std::fs::remove_file(output).unwrap();
        } else {
            assert!(
                !output.exists(),
                "A failed finalization must discard partial data"
            );
        }
    }
}

async fn direct_resume_failure_keeps_the_requested_index(path: &str) {
    let files = ["notes.txt", "stream.txt", "other.txt"].map(|name| FileEntry {
        name: name.into(),
        size: 12,
        ..Default::default()
    });
    let mut job = sending(path, true).with_files(files.to_vec()).unwrap();
    job.is_remote = true;
    job.file_num = 1;
    assert_eq!(job.init_data_stream_for_cm().await.unwrap(), Some((0, 12)));
    let mut request = FileTransferSendConfirmRequest { id: job.id(), ..Default::default() };
    request.set_offset_blk(4);
    let mut jobs = vec![job];
    assert!(confirm_direct_read(&mut jobs, &request).await.is_none());
    assert!(jobs[0].file_is_waiting());
    request.file_num = 1;
    let (log, reply) = confirm_direct_read(&mut jobs, &request).await.unwrap();
    let error = reply.file_response().error();
    assert_eq!((error.id, error.file_num, error.error.as_str()), (request.id, 1, RESCAN));
    let row: Value = serde_json::from_str(&log).unwrap();
    assert_eq!(row["fileNum"], 1);
    assert_eq!(row["error"], RESCAN);
    assert_eq!(row["done"], false);
    assert!(jobs.is_empty());
    assert!(confirm_direct_read(&mut jobs, &request).await.is_none());
}

pub(super) async fn changed_source_without_timestamp_rejects_resume(path: &str, output: &Path) {
    std::fs::write(output, b"old contents").unwrap();
    filetime::set_file_mtime(output, filetime::FileTime::from_unix_time(0, 0)).unwrap();
    stale_metadata_uses_current_digest(&format!("{path}/notes.txt")).await;
    direct_resume_failure_keeps_the_requested_index(path).await;
    let path = format!("{path}/stream.txt");
    let mut sender = sending(&path, true);
    let original_digest = sender.init_data_stream_for_cm().await.unwrap();
    assert_eq!(original_digest, Some((0, b"old contents".len() as u64)));
    confirm_overwrite(&mut sender, 0).await;
    assert_eq!(
        sender.read().await.unwrap().unwrap().data.as_ref(),
        b"old contents"
    );
    drop(sender);

    std::fs::write(output, b"new contents").unwrap();
    let mut resumed = sending(&path, true);
    assert_eq!(
        resumed.init_data_stream_for_cm().await.unwrap(),
        original_digest
    );
    let mut confirmation = FileTransferSendConfirmRequest {
        id: resumed.id(),
        ..Default::default()
    };
    confirmation.set_offset_blk(b"old ".len() as u32);
    assert_eq!(resumed.file_num(), confirmation.file_num);
    assert!(!resumed.confirm(&confirmation).await);
    assert_eq!(resumed.file_num(), resumed.files().len() as i32);
    assert_eq!(
        resumed.document_transfer.error.as_deref(),
        Some("Cannot resume a document with an unknown modification time; restart the transfer")
    );
    assert_eq!(resumed.job_error().as_deref(), Some(RESCAN));
    assert!(resumed.read().await.is_err());
    assert!(resumed.job_completed());

    let mut fresh = sending(&path, true);
    fresh.init_data_stream_for_cm().await.unwrap();
    confirm_overwrite(&mut fresh, 0).await;
    assert_eq!(
        fresh.read().await.unwrap().unwrap().data.as_ref(),
        b"new contents"
    );
    assert!(fresh.read().await.unwrap().unwrap().data.is_empty());
    std::fs::remove_file(output).unwrap();
}

async fn stale_metadata_uses_current_digest(path: &str) {
    for (size, modified_time) in [(12, 1), (13, 0)] {
        let mut sender = sending(path, true)
            .with_files(vec![FileEntry {
                size,
                modified_time,
                ..Default::default()
            }])
            .unwrap();
        assert_eq!(
            sender.init_data_stream_for_cm().await.unwrap(),
            Some((0, b"old contents".len() as u64))
        );
        confirm_overwrite(&mut sender, 0).await;
        assert_eq!(
            sender.read().await.unwrap().unwrap().data.as_ref(),
            b"old contents"
        );
        assert!(sender.read().await.unwrap().unwrap().data.is_empty());
    }
}
