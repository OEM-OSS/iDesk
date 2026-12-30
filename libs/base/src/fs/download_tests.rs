use super::*;

struct DownloadDir(PathBuf);

impl DownloadDir {
    fn new() -> Self {
        static NEXT_DIRECTORY: AtomicI32 = AtomicI32::new(1);
        let sequence = NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed);
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "idesk_download_{}_{nonce}_{sequence}",
            std::process::id()
        ));
        std::fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn job(&self) -> TransferJob {
        self.job_with_files(vec![FileEntry::default()])
    }

    fn job_with_files(&self, files: Vec<FileEntry>) -> TransferJob {
        TransferJob::new_write(
            1,
            JobType::Generic,
            "/remote/file.txt".into(),
            DataSource::FilePath(self.0.join("file.txt")),
            0,
            false,
            true,
            true,
        )
        .with_files(files)
        .unwrap()
    }
}

impl Drop for DownloadDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).unwrap();
    }
}

fn block() -> FileTransferBlock {
    FileTransferBlock {
        id: 1,
        file_num: 0,
        data: b"received".to_vec().into(),
        ..Default::default()
    }
}

fn hashed_digest(content: &[u8]) -> FileTransferDigest {
    use hbb_common::sha2::{Digest, Sha256};
    FileTransferDigest {
        id: 1,
        file_size: content.len() as u64,
        last_modified: 3,
        content_sha256: Sha256::digest(content).to_vec().into(),
        ..Default::default()
    }
}

#[test]
fn only_an_absent_content_hash_is_a_legacy_offer() {
    assert_eq!(parse_content_sha256(&[]).unwrap(), None);
    let bytes = [0xa5; 32];
    assert_eq!(parse_content_sha256(&bytes).unwrap(), Some(bytes));
    for len in [1, 31, 33, 64] {
        assert_eq!(parse_content_sha256(&vec![0; len]).unwrap_err().to_string(), RESCAN);
    }
}

fn approval(file_num: i32, offset: u32) -> FileTransferSendConfirmRequest {
    FileTransferSendConfirmRequest {
        id: 1,
        file_num,
        union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)),
        ..Default::default()
    }
}

async fn announce(job: &mut TransferJob, file_num: i32, size: u64) {
    let digest = FileTransferDigest {
        id: job.id, file_num, file_size: size, last_modified: 3, ..Default::default()
    };
    job.download_digest(false, &digest).await.unwrap();
}

#[test]
fn download_listing_rejects_unsafe_names_and_keeps_drive_rows() {
    for name in ["../outside", "/outside", ".", "..", "", "dir/file"] {
        let entry = FileEntry {
            name: name.into(),
            ..Default::default()
        };
        assert!(
            download::validate_listing(&[entry], false).is_err(),
            "{}",
            name
        );
    }
    let entries = [
        FileEntry {
            name: "report.txt".into(),
            ..Default::default()
        },
        FileEntry {
            name: "report:notes".into(),
            ..Default::default()
        },
        FileEntry {
            name: "C:".into(),
            entry_type: FileType::DirDrive.into(),
            ..Default::default()
        },
    ];
    download::validate_listing(&entries, true).unwrap();
}

#[test]
fn download_refuses_empty_segments_and_non_root_bases_with_trailing_separators() {
    let dir = DownloadDir::new();
    let base = dir.0.join("folder");
    assert_eq!(download::validated_target(&base, "").unwrap(), base);
    assert_eq!(
        download::validated_target(&base, "sub/file.txt").unwrap(),
        base.join("sub").join("file.txt")
    );
    for name in ["/file", "file/", "sub//file", "sub/file/", "//"] {
        assert!(download::validated_target(&base, name).is_err(), "{}", name);
    }
    #[cfg(windows)]
    for name in [r"\file", r"file\", r"sub\\file", r"sub\/file", r"sub/\file"] {
        assert!(download::validated_target(&base, name).is_err(), "{}", name);
    }
    for separator in ["/", std::path::MAIN_SEPARATOR_STR] {
        let mut trailing = base.clone().into_os_string();
        trailing.push(separator);
        let trailing = PathBuf::from(trailing);
        assert!(download::validated_target(&trailing, "").is_err());
        assert!(download::validated_target(&trailing, "file").is_err());
    }
}

#[tokio::test]
async fn nested_download_keeps_both_sidecars_next_to_the_final_leaf() {
    let dir = DownloadDir::new();
    let mut job = dir.job_with_files(vec![FileEntry {
        name: "sub/report.txt".into(), ..Default::default()
    }]);
    announce(&mut job, 0, 8).await;
    job.write(block()).await.unwrap();
    let parent = dir.0.join("file.txt/sub");
    assert_eq!(std::fs::read(parent.join("report.txt.download")).unwrap(), b"received");
    assert!(parent.join("report.txt.digest").is_file());
    assert!(!parent.join("report.txt").exists());
    job.finish_download().await.unwrap();
    assert_eq!(std::fs::read(parent.join("report.txt")).unwrap(), b"received");
    assert_eq!(std::fs::read_dir(parent).unwrap().count(), 1);
}

#[tokio::test]
async fn download_requires_confirmation_to_overwrite() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"original").unwrap();
    let mut job = dir.job();
    announce(&mut job, 0, 8).await;
    assert!(job.write(block()).await.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert!(!dir.0.join("file.txt.download").exists());

    job.confirm(&approval(0, 0)).await;
    job.write(block()).await.unwrap();
    assert!(job.set_files(vec![FileEntry::default()]).is_err());
    job.finish_download().await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"received");
}

#[tokio::test]
async fn competing_overwrites_require_a_new_confirmation_after_the_winner_publishes() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"original").unwrap();
    let mut first = dir.job();
    let mut second = upload(&dir);
    for job in [&mut first, &mut second] {
        announce(job, 0, 8).await;
        assert!(job.confirm(&approval(0, 0)).await);
    }
    let (a, b) = tokio::join!(first.write(block()), second.write(block()));
    assert_ne!(a.is_ok(), b.is_ok());
    let (winner, stale) = if a.is_ok() { (&mut first, &mut second) } else { (&mut second, &mut first) };
    assert!(winner.download.as_ref().unwrap().has_active_pair());
    assert!(!stale.download.as_ref().unwrap().has_active_pair());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    winner.finish_download().await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"received");
    assert_eq!(stale.write(block()).await.unwrap_err().to_string(), RESCAN);
    assert_eq!(std::fs::read(&target).unwrap(), b"received");
    announce(stale, 0, 8).await;
    assert!(stale.confirm(&approval(0, 0)).await);
    stale.write(FileTransferBlock { data: b"approved".to_vec().into(), ..block() }).await.unwrap();
    stale.finish_download().await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"approved");
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[tokio::test]
async fn target_lock_is_released_on_drop_or_cancellation_without_publishing() {
    for cancel in [false, true] {
        let dir = DownloadDir::new();
        let target = dir.0.join("file.txt");
        std::fs::write(&target, b"original").unwrap();
        let mut first = dir.job();
        let mut next = dir.job();
        for job in [&mut first, &mut next] {
            announce(job, 0, 8).await;
            assert!(job.confirm(&approval(0, 0)).await);
        }
        first.write(block()).await.unwrap();
        assert!(next.write(block()).await.is_err());
        if cancel {
            first.remove_download_file();
        } else {
            drop(first);
        }
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        next.write(block()).await.unwrap();
        next.finish_download().await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"received");
    }
}

#[tokio::test]
async fn external_target_changes_after_approval_are_rejected_before_open_or_publication() {
    for before_open in [true, false] {
        for change in ["appeared", "gone", "identity", "size", "mtime"] {
            let dir = DownloadDir::new();
            let target = dir.0.join("file.txt");
            let set_time = |seconds| {
                filetime::set_file_mtime(&target, filetime::FileTime::from_unix_time(seconds, 0))
                    .unwrap();
            };
            if change != "appeared" {
                std::fs::write(&target, b"original").unwrap();
                set_time(1_700_000_000);
            }
            let mut job = dir.job();
            announce(&mut job, 0, 8).await;
            assert!(job.confirm(&approval(0, 0)).await);
            if !before_open {
                job.write(block()).await.unwrap();
            }
            match change {
                "appeared" => std::fs::write(&target, b"external").unwrap(),
                "gone" => std::fs::remove_file(&target).unwrap(),
                "identity" => {
                    std::fs::rename(&target, dir.0.join("moved")).unwrap();
                    std::fs::write(&target, b"external").unwrap();
                    set_time(1_700_000_000);
                }
                "size" => {
                    std::fs::write(&target, b"longer content").unwrap();
                    set_time(1_700_000_000);
                }
                _ => set_time(1_700_000_010),
            }
            let after = std::fs::read(&target).ok();
            let result = if before_open {
                job.write(block()).await
            } else {
                job.finish_download().await
            };
            assert!(result.is_err(), "{}", change);
            assert_eq!(std::fs::read(&target).ok(), after);
            assert!(!job.download.as_ref().unwrap().has_active_pair());
            assert!(!std::fs::read_dir(&dir.0).unwrap().flatten().any(|file| {
                file.file_name().to_string_lossy().starts_with(".idesk-")
            }));
        }
    }
}

#[tokio::test]
async fn download_requires_separate_confirmation_for_each_existing_file() {
    let dir = DownloadDir::new();
    let mut job = dir.job_with_files(vec![
        FileEntry {
            name: "first.txt".into(),
            ..Default::default()
        },
        FileEntry {
            name: "second.txt".into(),
            ..Default::default()
        },
    ]);
    announce(&mut job, 0, 8).await;
    job.write(block()).await.unwrap();
    let second = dir.0.join("file.txt/second.txt");
    std::fs::write(&second, b"original").unwrap();
    assert_eq!(job.download_error_number(1, false), 1);
    announce(&mut job, 1, 8).await;
    assert_eq!(job.file_num(), 0);
    assert_eq!(job.download_error_number(1, true), 1);
    assert_eq!(job.download_error_number(0, true), -1);
    assert_eq!(job.download_error_number(2, false), -1);
    assert!(job
        .write(FileTransferBlock {
            file_num: 1,
            ..block()
        })
        .await
        .is_err());
    assert_eq!(std::fs::read(&second).unwrap(), b"original");
    assert_eq!(
        std::fs::read(dir.0.join("file.txt/first.txt")).unwrap(),
        b"received"
    );
    job.confirm(&approval(1, 0)).await;
    job.write(FileTransferBlock {
        file_num: 1,
        ..block()
    })
    .await
    .unwrap();
    job.finish_download().await.unwrap();
    assert_eq!(std::fs::read(&second).unwrap(), b"received");
}

#[tokio::test]
async fn disk_receivers_require_the_announced_file_even_if_a_different_file_is_confirmed() {
    let dir = DownloadDir::new();
    for download in [false, true] {
        for announced in [None, Some(0), Some(1)] {
            let mut job = dir.job_with_files(["first", "second"].iter().map(|name| FileEntry {
                name: (*name).into(), ..Default::default()
            }).collect());
            job.is_remote = download;
            if let Some(number) = announced {
                announce(&mut job, number, 8).await;
            }
            if announced == Some(1) {
                let mut skip = approval(1, 0);
                skip.set_skip(true);
                assert!(job.confirm(&skip).await);
            }
            assert!(job.confirm(&approval(1, 0)).await);
            assert_eq!(job.download_error_number(1, true), -1);
            let error = job.write(FileTransferBlock { file_num: 1, ..block() }).await.unwrap_err();
            assert_eq!(error.to_string(), RESCAN);
            assert!(job.data_stream.is_none());
            assert!(!job.download.as_ref().unwrap().has_active_pair());
            assert!(!dir.0.join("file.txt").exists());
        }
    }
}

#[tokio::test]
async fn late_skip_keeps_the_open_writer_and_publication_uses_its_own_number_and_size() {
    for (size, next_digest) in [(8, false), (8, true), (12, false), (12, true)] {
        let dir = DownloadDir::new();
        let mut job = dir.job_with_files(["first", "second"].iter().map(|name| FileEntry {
            name: (*name).into(), ..Default::default()
        }).collect());
        let first = dir.0.join("file.txt/first");
        let second = dir.0.join("file.txt/second");
        std::fs::create_dir(first.parent().unwrap()).unwrap();
        std::fs::write(&first, b"old").unwrap();
        std::fs::write(&second, b"untouched").unwrap();
        announce(&mut job, 0, size).await;
        assert!(job.confirm(&approval(0, 0)).await);
        job.write(block()).await.unwrap();
        let mut skip = approval(0, 0);
        skip.set_skip(true);
        assert!(job.confirm(&skip).await);
        assert_eq!(job.file_num, 0);
        assert!(!job.file_skipped());
        assert!(job.data_stream.is_some());

        // Simulate the old cursor drift and a detached stream. Neither is
        // authoritative for the bytes already staged on disk.
        job.file_num = 1;
        drop(job.data_stream.take());
        let result = if next_digest {
            job.download_digest(false, &FileTransferDigest {
                id: 1, file_num: 1, file_size: 8, ..Default::default()
            }).await.map(|_| ())
        } else {
            job.finish_download().await
        };
        if size == 8 {
            result.unwrap();
            assert_eq!(std::fs::read(first).unwrap(), b"received");
        } else {
            assert_eq!(result.unwrap_err().to_string(), RESCAN);
            assert_eq!(std::fs::read(first).unwrap(), b"old");
        }
        assert_eq!(std::fs::read(second).unwrap(), b"untouched");
        assert!(!job.download.as_ref().unwrap().has_active_pair());
    }
}

#[tokio::test]
async fn download_preserves_received_files_when_publication_fails() {
    for next_is_digest in [false, true] {
        let dir = DownloadDir::new();
        let files = ["first.txt", "second.txt"]
            .iter()
            .map(|&name| FileEntry {
                name: name.into(),
                ..Default::default()
            })
            .collect();
        let mut job = dir.job_with_files(files);
        if next_is_digest {
            announce(&mut job, 0, 8).await;
        } else {
            // Legacy senders advance on the next file's first block.
            job.enable_overwrite_detection = false;
        }
        job.write(block()).await.unwrap();
        let target = dir.0.join("file.txt/first.txt");
        std::fs::write(&target, b"existing").unwrap();
        if next_is_digest {
            assert!(job
                .download_digest(
                    true,
                    &FileTransferDigest {
                        id: 1,
                        file_num: 1,
                        ..Default::default()
                    },
                )
                .await
                .is_err());
        } else {
            assert!(job
                .write(FileTransferBlock {
                    file_num: 1,
                    ..block()
                })
                .await
                .is_err());
        }
        job.remove_download_file();
        assert_eq!(std::fs::read(target).unwrap(), b"existing");
        assert_eq!(
            std::fs::read(dir.0.join("file.txt/first.txt.download")).unwrap(),
            b"received"
        );
        assert!(dir.0.join("file.txt/first.txt.digest").exists());
    }
}

#[tokio::test]
async fn download_recovers_interrupted_transfer() {
    for (resuming, changed) in [(false, false), (true, true), (true, false)] {
        let dir = DownloadDir::new();
        let mut digest = hashed_digest(b"received");
        let mut interrupted = dir.job();
        interrupted.download_digest(true, &digest).await.unwrap();
        let partial = FileTransferBlock {
            data: b"rec".to_vec().into(),
            ..block()
        };
        interrupted.write(partial).await.unwrap();
        drop(interrupted);

        let mut job = dir.job();
        job.is_resume = resuming;
        digest.last_modified += u64::from(changed);
        let confirmation = match job.download_digest(true, &digest).await.unwrap() {
            DigestCheckResult::NeedConfirm(confirmation) => confirmation,
            _ => panic!("interrupted download must require confirmation"),
        };
        let offset = if resuming && !changed {
            b"rec".len()
        } else {
            0
        };
        assert_eq!(confirmation.is_identical, offset > 0);
        assert_eq!(confirmation.transferred_size, offset as u64);
        assert!(job.write(block()).await.is_err());
        assert_eq!(
            std::fs::read(dir.0.join("file.txt.download")).unwrap(),
            b"rec"
        );
        job.confirm(&approval(0, offset as _)).await;
        job.write(FileTransferBlock {
            data: block().data.slice(offset..),
            ..block()
        })
        .await
        .unwrap();
        job.finish_download().await.unwrap();
        assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    }
}

#[tokio::test]
async fn download_does_not_publish_or_remove_unreceived_staging_files() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    let staging = dir.0.join("file.txt.download");
    std::fs::write(&target, b"original").unwrap();
    std::fs::write(&staging, b"another transfer").unwrap();
    let mut job = dir.job();
    job.modify_time().await;
    job.remove_download_file();
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert_eq!(std::fs::read(&staging).unwrap(), b"another transfer");

    let metadata_only = DownloadDir::new();
    let metadata = metadata_only.0.join("file.txt.digest");
    std::fs::write(&metadata, b"unrelated file").unwrap();
    let mut receiver = metadata_only.job();
    announce(&mut receiver, 0, 8).await;
    assert!(receiver.write(block()).await.is_err());
    assert_eq!(std::fs::read(metadata).unwrap(), b"unrelated file");
}

#[test]
#[cfg(windows)]
fn download_rejects_windows_streams_and_ambiguous_components() {
    let dir = DownloadDir::new();
    for name in ["nested/file:stream", "nested/.. /outside", "nested/file."] {
        assert!(
            download::validated_target(&dir.0.join("docs"), name).is_err(),
            "{}",
            name
        );
    }
}

#[tokio::test]
#[cfg_attr(windows, ignore = "requires symlink privilege")]
async fn download_refuses_symlink_destination_directory() {
    let dir = DownloadDir::new();
    let outside = dir.0.join("outside");
    let link = dir.0.join("file.txt");
    std::fs::create_dir_all(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&outside, &link).unwrap();
    let mut job = dir.job_with_files(vec![FileEntry {
        name: "child.txt".into(),
        ..Default::default()
    }]);
    job.enable_overwrite_detection = false;
    assert!(job.write(block()).await.is_err());
    job.modify_time().await;
    assert!(!outside.join("child.txt").exists());
    assert!(!outside.join("child.txt.download").exists());
}

#[tokio::test]
#[cfg_attr(windows, ignore = "requires symlink privilege")]
async fn download_refuses_linked_target_and_staging_files() {
    for suffix in ["", ".download", ".digest"] {
        let dir = DownloadDir::new();
        let outside = dir.0.join("outside.txt");
        let link = dir.0.join(format!("file.txt{suffix}"));
        std::fs::write(&outside, b"original").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file(&outside, &link).unwrap();
        let mut job = dir.job();
        job.enable_overwrite_detection = false;
        assert!(job.write(block()).await.is_err());
        job.modify_time().await;
        job.remove_download_file();
        assert_eq!(std::fs::read(&outside).unwrap(), b"original");
        assert!(std::fs::symlink_metadata(link)
            .unwrap()
            .file_type()
            .is_symlink());
    }
}

fn upload(dir: &DownloadDir) -> TransferJob {
    TransferJob::new_write(
        1, JobType::Generic, String::new(),
        DataSource::FilePath(dir.0.join("file.txt")), 0, false, false, true,
    ).with_files(vec![FileEntry::default()]).unwrap()
}

fn disk_receiver(dir: &DownloadDir, download: bool) -> TransferJob {
    if download { dir.job() } else { upload(dir) }
}

async fn interrupt_after_prefix(dir: &DownloadDir, download: bool, digest: &FileTransferDigest) {
    let mut job = disk_receiver(dir, download);
    assert!(matches!(
        job.download_digest(true, digest).await.unwrap(), DigestCheckResult::NoSuchFile
    ));
    job.write(FileTransferBlock { data: b"rec".to_vec().into(), ..block() }).await.unwrap();
    drop(job);
    assert_eq!(std::fs::read(dir.0.join("file.txt.download")).unwrap(), b"rec");
    assert!(!dir.0.join("file.txt").exists());
}

#[tokio::test]
async fn both_receivers_bind_the_resume_offer_and_publication_to_the_entire_file() {
    for download in [true, false] {
        for corrupt in [false, true] {
            let dir = DownloadDir::new();
            let digest = hashed_digest(b"received");
            interrupt_after_prefix(&dir, download, &digest).await;
            let metadata = std::fs::read(dir.0.join("file.txt.digest")).unwrap();
            let saved: FileDigest = serde_json::from_slice(&metadata).unwrap();
            assert_eq!(&saved.content_sha256.unwrap()[..], &digest.content_sha256[..]);
            assert!(saved.staging_id.is_some());
            let mut job = disk_receiver(&dir, download);
            job.is_resume = true;
            assert!(matches!(job.download_digest(true, &digest).await.unwrap(),
                DigestCheckResult::NeedConfirm(info) if info.is_identical
                    && info.transferred_size == 3 && info.content_sha256 == digest.content_sha256
            ));
            // A same-length edit to the existing inode must not survive the final hash.
            if corrupt {
                std::fs::write(dir.0.join("file.txt.download"), b"bad").unwrap();
            }
            assert!(job.confirm(&approval(0, 3)).await);
            job.write(FileTransferBlock { data: b"eived".to_vec().into(), ..block() }).await.unwrap();
            let result = job.finish_upload_file().await;
            let target = dir.0.join("file.txt");
            if corrupt {
                assert_eq!(result.unwrap_err().to_string(), RESCAN);
                assert!(!target.exists());
                assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 0);
            } else {
                result.unwrap();
                assert_eq!(std::fs::read(target).unwrap(), b"received");
                assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
            }
            assert!(!job.download.as_ref().unwrap().has_active_pair());
        }
    }
}

#[tokio::test]
async fn invalid_staging_restarts_at_zero_but_a_short_prefix_can_resume() {
    for download in [true, false] {
        for case in ["wrong-hash", "too-long", "short"] {
            let dir = DownloadDir::new();
            let target = dir.0.join("file.txt");
            let staging = dir.0.join("file.txt.download");
            let sidecar = dir.0.join("file.txt.digest");
            let digest = hashed_digest(b"received");
            let mut job = disk_receiver(&dir, download);
            assert!(matches!(
                job.download_digest(true, &digest).await.unwrap(), DigestCheckResult::NoSuchFile
            ));
            let data: &[u8] = match case {
                "wrong-hash" => b"replaced",
                "too-long" => b"received!",
                _ => b"rec",
            };
            job.write(FileTransferBlock { data: data.to_vec().into(), ..block() }).await.unwrap();
            let saved = std::fs::read(&sidecar).unwrap();
            assert_eq!(std::fs::read(&staging).unwrap(), data);
            assert_eq!(job.finish_upload_file().await.unwrap_err().to_string(), RESCAN);
            assert!(!target.exists());
            assert!(!job.download.as_ref().unwrap().has_active_pair());

            let mut retry = disk_receiver(&dir, download);
            retry.is_resume = true;
            let offset = if case == "short" {
                assert_eq!(std::fs::read(&staging).unwrap(), b"rec");
                assert_eq!(std::fs::read(&sidecar).unwrap(), saved);
                assert_eq!(download::resume_size(&target, &digest).unwrap(), Some(3));
                assert!(matches!(
                    retry.download_digest(true, &digest).await.unwrap(),
                    DigestCheckResult::NeedConfirm(info) if info.is_identical
                        && info.transferred_size == 3 && info.content_sha256 == digest.content_sha256
                ));
                3
            } else {
                assert!(!staging.exists() && !sidecar.exists());
                assert_eq!(download::resume_size(&target, &digest).unwrap(), None);
                assert!(matches!(
                    retry.download_digest(true, &digest).await.unwrap(), DigestCheckResult::NoSuchFile
                ));
                0
            };
            assert!(retry.confirm(&approval(0, offset)).await);
            retry.write(FileTransferBlock {
                data: block().data.slice(offset as usize..), ..block()
            }).await.unwrap();
            retry.finish_upload_file().await.unwrap();
            assert_eq!(std::fs::read(target).unwrap(), b"received");
            assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        }
    }
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn confirmed_replacement_of_a_hard_link_preserves_its_other_name() {
    for download in [true, false] {
        let dir = DownloadDir::new();
        let target = dir.0.join("file.txt");
        let alias = dir.0.join("other.txt");
        std::fs::write(&target, b"original").unwrap();
        std::fs::hard_link(&target, &alias).unwrap();
        let mut job = disk_receiver(&dir, download);
        assert!(matches!(
            job.download_digest(false, &hashed_digest(b"received")).await.unwrap(),
            DigestCheckResult::NeedConfirm(_)
        ));
        assert!(job.confirm(&approval(0, 0)).await);
        job.write(block()).await.unwrap();
        assert_eq!(std::fs::read(&target).unwrap(), b"original");
        job.finish_upload_file().await.unwrap();
        assert_eq!(std::fs::read(target).unwrap(), b"received");
        assert_eq!(std::fs::read(alias).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
    }
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn resume_rejects_a_hard_link_to_either_staging_file_after_the_offer() {
    for download in [true, false] {
        for suffix in ["download", "digest"] {
            let dir = DownloadDir::new();
            let digest = hashed_digest(b"received");
            interrupt_after_prefix(&dir, download, &digest).await;
            let mut job = disk_receiver(&dir, download);
            job.is_resume = true;
            assert!(matches!(
                job.download_digest(true, &digest).await.unwrap(),
                DigestCheckResult::NeedConfirm(info) if info.transferred_size == 3
            ));
            let linked = dir.0.join(format!("file.txt.{suffix}"));
            let alias = dir.0.join("other.txt");
            let saved = std::fs::read(&linked).unwrap();
            std::fs::hard_link(&linked, &alias).unwrap();
            assert!(job.confirm(&approval(0, 3)).await);
            assert!(job.write(FileTransferBlock {
                data: b"eived".to_vec().into(), ..block()
            }).await.is_err());
            job.remove_download_file();
            assert_eq!(std::fs::read(&linked).unwrap(), saved);
            assert_eq!(std::fs::read(&alias).unwrap(), saved);
            assert_eq!(std::fs::read(dir.0.join("file.txt.download")).unwrap(), b"rec");
            assert!(!dir.0.join("file.txt").exists());
        }
    }
}

#[tokio::test]
async fn stale_same_name_same_size_same_second_or_legacy_digests_restart_at_zero() {
    for download in [true, false] {
        for case in ["different", "missing", "short", "long", "legacy-sidecar", "both-legacy"] {
            let dir = DownloadDir::new();
            let mut initial = hashed_digest(b"received");
            if matches!(case, "legacy-sidecar" | "both-legacy") {
                initial.content_sha256 = Default::default();
            }
            interrupt_after_prefix(&dir, download, &initial).await;
            let sidecar = dir.0.join("file.txt.digest");
            if case == "legacy-sidecar" {
                let mut json: serde_json::Value =
                    serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
                json.as_object_mut().unwrap().remove("content_sha256");
                std::fs::write(&sidecar, serde_json::to_vec(&json).unwrap()).unwrap();
            }
            let saved = std::fs::read(&sidecar).unwrap();
            let mut incoming = hashed_digest(b"replaced");
            match case {
                "missing" | "both-legacy" => incoming.content_sha256 = Default::default(),
                "short" => incoming.content_sha256 = vec![1; 31].into(),
                "long" => incoming.content_sha256 = vec![2; 33].into(),
                _ => {}
            }
            assert_eq!(incoming.file_size, initial.file_size);
            assert_eq!(incoming.last_modified, initial.last_modified);
            let target = dir.0.join("file.txt");
            let mut job = disk_receiver(&dir, download);
            job.is_resume = true;
            if matches!(case, "short" | "long") {
                assert_eq!(download::resume_size(&target, &incoming).unwrap_err().to_string(), RESCAN);
                // Reject even if a valid earlier offer and its approval were cached.
                job.download_digest(true, &initial).await.unwrap();
                assert!(job.confirm(&approval(0, 3)).await);
                let error = job.download_digest(true, &incoming).await.err().unwrap();
                assert_eq!(error.to_string(), RESCAN);
                assert!(job.confirm(&approval(0, 0)).await);
                assert_eq!(job.write(block()).await.unwrap_err().to_string(), RESCAN);
                assert!(!target.exists());
                assert_eq!(std::fs::read(dir.0.join("file.txt.download")).unwrap(), b"rec");
                assert_eq!(std::fs::read(sidecar).unwrap(), saved);
                assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 2);
                continue;
            }
            assert_eq!(download::resume_size(&target, &incoming).unwrap(), None);
            assert!(matches!(job.download_digest(true, &incoming).await.unwrap(),
                DigestCheckResult::NeedConfirm(info) if !info.is_identical
                    && info.transferred_size == 0 && info.content_sha256.is_empty()
            ));
            assert!(job.confirm(&approval(0, 3)).await);
            assert!(job.write(block()).await.is_err());
            assert!(job.confirm(&approval(0, 0)).await);
            job.write(FileTransferBlock { data: b"replaced".to_vec().into(), ..block() }).await.unwrap();
            job.finish_download().await.unwrap();
            assert_eq!(std::fs::read(target).unwrap(), b"replaced");
            assert_eq!(std::fs::read(dir.0.join("file.txt.download")).unwrap(), b"rec");
            assert_eq!(std::fs::read(sidecar).unwrap(), saved);
        }
    }
}

#[tokio::test]
async fn resume_offer_is_revoked_if_the_saved_hash_changes_before_open() {
    let dir = DownloadDir::new();
    let digest = hashed_digest(b"received");
    interrupt_after_prefix(&dir, true, &digest).await;
    let mut job = dir.job();
    job.is_resume = true;
    assert!(matches!(job.download_digest(true, &digest).await.unwrap(),
        DigestCheckResult::NeedConfirm(info) if info.transferred_size == 3
    ));
    let sidecar = dir.0.join("file.txt.digest");
    let mut saved: FileDigest = serde_json::from_slice(&std::fs::read(&sidecar).unwrap()).unwrap();
    saved.content_sha256.as_mut().unwrap()[0] ^= 1;
    std::fs::write(&sidecar, serde_json::to_vec(&saved).unwrap()).unwrap();
    assert!(job.confirm(&approval(0, 3)).await);
    assert!(job.write(block()).await.is_err());
    assert_eq!(std::fs::read(dir.0.join("file.txt.download")).unwrap(), b"rec");
    assert!(!dir.0.join("file.txt").exists());
}

#[tokio::test]
async fn mismatched_full_hash_never_replaces_an_approved_destination() {
    for download in [true, false] {
        let dir = DownloadDir::new();
        let target = dir.0.join("file.txt");
        std::fs::write(&target, b"original").unwrap();
        let mut job = disk_receiver(&dir, download);
        let digest = hashed_digest(b"replaced");
        job.download_digest(false, &digest).await.unwrap();
        assert!(job.confirm(&approval(0, 0)).await);
        job.write(block()).await.unwrap();
        assert_eq!(job.finish_download().await.unwrap_err().to_string(), RESCAN);
        assert_eq!(std::fs::read(target).unwrap(), b"original");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }
}

#[tokio::test]
async fn replay_with_matching_size_and_mtime_still_needs_an_overwrite_decision() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"existing").unwrap();
    let modified = std::fs::metadata(&target).unwrap().modified().unwrap()
        .duration_since(UNIX_EPOCH).unwrap().as_secs();
    let digest = FileTransferDigest {
        id: 1, file_size: block().data.len() as u64, last_modified: modified, ..Default::default()
    };
    let mut job = upload(&dir);
    job.is_resume = true;
    assert!(matches!(
        job.download_digest(true, &digest).await.unwrap(),
        DigestCheckResult::NeedConfirm(info) if info.is_identical && info.transferred_size == 0
    ));
    assert_eq!(std::fs::read(&target).unwrap(), b"existing");
    assert!(job.confirm(&approval(0, 0)).await);
    job.write(block()).await.unwrap();
    job.finish_upload_file().await.unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"received");
}

#[tokio::test]
async fn disconnect_discards_only_the_interrupted_overwrite_pair() {
    let dir = DownloadDir::new();
    let mut interrupted = upload(&dir);
    let digest = hashed_digest(b"received0123456789ab");
    interrupted.download_digest(false, &digest).await.unwrap();
    interrupted.write(block()).await.unwrap();
    drop(interrupted);
    let target = dir.0.join("file.txt");
    assert_eq!(download::resume_size(&target, &digest).unwrap(), Some(8));
    let other = dir.0.join(format!(".idesk-{}.download", hbb_common::uuid::Uuid::new_v4()));
    std::fs::write(&other, b"other job").unwrap();

    let mut restart = upload(&dir);
    announce(&mut restart, 0, 8).await;
    assert!(restart.confirm(&approval(0, 0)).await);
    restart.write(block()).await.unwrap();
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 5);
    drop(restart);
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    assert_eq!(std::fs::read(other).unwrap(), b"other job");
    assert_eq!(download::resume_size(&target, &digest).unwrap(), Some(8));
    assert!(!target.exists());
}

#[test]
fn staging_open_failure_and_cancelled_handoff_preserve_an_unowned_digest() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    let metadata = dir.0.join("file.txt.digest");
    std::fs::write(&metadata, b"unrelated").unwrap();
    let open = |overwrite| {
        download::DownloadState::open(target.clone(), 0, None, 0, overwrite)
    };
    // The conflicting digest is discovered after the data writer was opened.
    assert!(open(false).is_err());
    assert!(!dir.0.join("file.txt.download").exists());
    assert_eq!(std::fs::read(&metadata).unwrap(), b"unrelated");

    let pending = open(true).unwrap();
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    drop(pending);
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    assert_eq!(std::fs::read(&metadata).unwrap(), b"unrelated");
}

#[tokio::test]
async fn disconnect_never_removes_a_replaced_overwrite_pair() {
    for suffix in ["download", "digest"] {
        let dir = DownloadDir::new();
        let target = dir.0.join("file.txt");
        std::fs::write(&target, b"keep").unwrap();
        let mut restart = dir.job();
        announce(&mut restart, 0, 8).await;
        assert!(restart.confirm(&approval(0, 0)).await);
        restart.write(block()).await.unwrap();
        let path = std::fs::read_dir(&dir.0).unwrap().map(|entry| entry.unwrap().path())
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some(suffix)).unwrap();
        let moved = dir.0.join("moved");
        std::fs::rename(&path, &moved).unwrap();
        std::fs::write(&path, b"replacement").unwrap();
        drop(restart);
        assert_eq!(std::fs::read(path).unwrap(), b"replacement");
        assert_eq!(std::fs::read(target).unwrap(), b"keep");
        assert!(moved.is_file());
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 4);
    }
}

#[tokio::test]
async fn failed_overwrite_rename_discards_the_private_pair() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"original").unwrap();
    let mut job = dir.job();
    announce(&mut job, 0, 8).await;
    assert!(job.confirm(&approval(0, 0)).await);
    job.write(block()).await.unwrap();
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 3);
    assert!(!dir.0.join("file.txt.download").exists());
    assert!(!dir.0.join("file.txt.digest").exists());
    std::fs::remove_file(&target).unwrap();
    std::fs::create_dir(&target).unwrap();
    assert!(job.finish_download().await.is_err());
    assert!(target.is_dir());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);

    let mut next = dir.job();
    let error = next.download_digest(false, &hashed_digest(b"received")).await.err().unwrap();
    assert_eq!(error.to_string(), format!("Failed to save {}: destination is a directory", target.display()));
    assert!(next.confirm(&approval(0, 0)).await);
    assert!(next.write(block()).await.is_err());
    assert!(target.is_dir());
    assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[tokio::test]
async fn upload_cancel_and_confirmed_restart_preserve_unowned_files() {
    for suffix in ["download", "digest"] {
        let dir = DownloadDir::new();
        let other = dir.0.join(format!("file.txt.{suffix}"));
        std::fs::write(&other, b"unrelated").unwrap();
        let mut job = upload(&dir);
        job.remove_download_file();
        assert!(job.write(block()).await.is_err());
        job.remove_download_file();
        announce(&mut job, 0, 8).await;
        job.confirm(&approval(0, 0)).await;
        job.write(block()).await.unwrap();
        job.finish_upload_file().await.unwrap();
        job.remove_download_file();
        assert_eq!(std::fs::read(other).unwrap(), b"unrelated");
        assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    }
}

#[tokio::test]
async fn upload_rejects_concurrent_resume_and_replaced_staging() {
    let dir = DownloadDir::new();
    let mut first = upload(&dir);
    let digest = hashed_digest(b"received0123456789ab");
    first.download_digest(false, &digest).await.unwrap();
    first.write(block()).await.unwrap();
    let mut second = upload(&dir);
    second.is_resume = true;
    assert!(matches!(
        second.download_digest(true, &digest).await.unwrap(),
        DigestCheckResult::NeedConfirm(info) if info.transferred_size == 8
    ));
    second.confirm(&approval(0, 8)).await;
    assert!(second.write(block()).await.is_err());
    second.remove_download_file();
    let staging = dir.0.join("file.txt.download");
    assert_eq!(std::fs::read(&staging).unwrap(), b"received");
    std::fs::rename(&staging, dir.0.join("moved")).unwrap();
    std::fs::write(&staging, b"stranger").unwrap();
    assert!(first.finish_upload_file().await.is_err());
    first.remove_download_file();
    assert_eq!(std::fs::read(&staging).unwrap(), b"stranger");
    assert!(!dir.0.join("file.txt").exists());
}

#[tokio::test]
async fn cancelling_an_active_upload_removes_only_its_own_pair() {
    let dir = DownloadDir::new();
    let mut job = upload(&dir);
    announce(&mut job, 0, 8).await;
    job.write(block()).await.unwrap();
    job.remove_download_file();
    assert!(!dir.0.join("file.txt.download").exists());
    assert!(!dir.0.join("file.txt.digest").exists());
}

#[test]
fn directory_resume_requires_the_same_order_names_sizes_and_timestamps() {
    let dir = DownloadDir::new();
    let files: Vec<_> = ["a", "sub/b"].iter().map(|name| FileEntry {
        name: (*name).into(), size: 3, modified_time: 4, ..Default::default()
    }).collect();
    let mut old = dir.job_with_files(files.clone());
    old.file_num = 1;
    let saved = serde_json::to_string(&old.gen_meta()).unwrap();
    let restore = || {
        let mut job = dir.job();
        job.id = 42;
        job.files.clear();
        job.file_num = 1;
        job.stage_resume(&[saved.clone()]).unwrap();
        job.is_resume = true;
        job.is_last_job = false;
        job
    };
    for change in 0..6 {
        let mut entries = files.clone();
        match change {
            0 => entries.swap(0, 1),
            1 => entries[0].name = "renamed".into(),
            2 => entries[0].size += 1,
            3 => entries[1].modified_time += 1,
            4 => { entries.pop(); }
            _ => entries.push(FileEntry { name: "new".into(), ..Default::default() }),
        }
        let mut job = restore();
        assert!(job.set_files(entries).unwrap_err().to_string().contains("rescan"));
        assert!(job.job_error().is_some());
    }
    let mut legacy = restore();
    legacy.saved_manifest = None;
    assert!(legacy.set_files(files.clone()).is_err());
    let mut same = restore();
    same.set_files(files).unwrap();
    same.set_finished_size_on_resume();
    assert_eq!(same.finished_size, 3);
}

#[tokio::test]
async fn upload_rescans_again_after_the_paused_row_was_loaded() {
    let dir = DownloadDir::new();
    let path = dir.0.join("sub");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("a"), b"before").unwrap();
    let read = || TransferJob::new_read(
        1, JobType::Generic, "/dst".into(),
        DataSource::FilePath(dir.0.clone()), 1, false, false, true,
    ).unwrap();
    let saved = serde_json::to_string(&read().gen_meta()).unwrap();
    let mut waiting = read();
    waiting.stage_resume(&[saved]).unwrap();
    std::fs::write(path.join("a"), b"changed").unwrap();
    assert!(waiting.resume_upload().await.unwrap_err().to_string().contains("rescan"));
    assert!(waiting.is_last_job);
}

#[cfg(unix)]
#[test]
fn unreadable_nested_entry_aborts_the_entire_scan() {
    use std::os::unix::ffi::OsStringExt;
    let dir = DownloadDir::new();
    let sub = dir.0.join("nested");
    std::fs::create_dir(&sub).unwrap();
    std::fs::write(sub.join(std::ffi::OsString::from_vec(vec![0xff])), b"data").unwrap();
    assert!(get_recursive_files(&get_string(&dir.0), true)
        .unwrap_err().to_string().contains("rescan"));
}

#[tokio::test]
async fn invalid_or_changed_source_cannot_restart_from_byte_zero_after_confirming_resume() {
    let dir = DownloadDir::new();
    let path = dir.0.join("source");
    for case in ["past-end", "changed", "closed", "ok"] {
        std::fs::write(&path, b"abcdefgh").unwrap();
        let mut job = TransferJob::new_read(
            1, JobType::Generic, "/dst".into(), DataSource::FilePath(path.clone()),
            0, false, false, true,
        ).unwrap();
        assert!(job.init_data_stream_for_cm().await.unwrap().is_some());
        match case {
            "closed" => { job.data_stream.take(); }
            "changed" => std::fs::write(&path, b"x").unwrap(),
            _ => {}
        }
        let offset = if case == "past-end" { 9 } else { 3 };
        if case == "ok" {
            assert!(job.confirm(&approval(0, offset)).await);
            let block = job.read().await.unwrap().unwrap();
            assert_eq!(block.data.as_ref(), b"defgh");
        } else {
            assert!(!job.confirm(&approval(0, offset)).await);
            assert!(job.read().await.is_err());
            assert!(job.init_data_stream_for_cm().await.is_err());
            assert_eq!(job.job_error().as_deref(), Some(RESCAN));
        }
    }
}

#[tokio::test]
async fn early_done_cannot_publish_a_partial_file_over_a_confirmed_target() {
    let dir = DownloadDir::new();
    for mut job in [dir.job(), upload(&dir)] {
        let target = dir.0.join("file.txt");
        std::fs::write(&target, b"keep").unwrap();
        let digest = FileTransferDigest { id: 1, file_size: 20, last_modified: 3, ..Default::default() };
        job.download_digest(true, &digest).await.unwrap();
        job.confirm(&approval(0, 0)).await;
        job.write(block()).await.unwrap();
        assert!(job.finish_upload_file().await.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
        job.remove_download_file();
    }
}

fn sender(source: PathBuf, detection: bool) -> TransferJob {
    TransferJob::new_read(
        1, JobType::Generic, "remote".into(), DataSource::FilePath(source),
        0, false, false, detection,
    ).unwrap().track_upload()
}

#[tokio::test]
async fn upload_overwrite_round_trip_preserves_residual_sidecars_with_and_without_send_confirm() {
    for (detection, send_confirm, target_exists) in [
        (true, true, true), (true, false, true), (true, false, false), (false, false, true),
    ] {
        let dir = DownloadDir::new();
        let source = dir.0.join("source");
        std::fs::write(&source, b"received").unwrap();
        let target = dir.0.join("file.txt");
        if target_exists {
            std::fs::write(&target, b"old").unwrap();
        }
        let data = dir.0.join("file.txt.download");
        let metadata = dir.0.join("file.txt.digest");
        std::fs::write(&data, b"other data").unwrap();
        std::fs::write(&metadata, b"other metadata").unwrap();
        let mut read = sender(source, detection);
        let mut write = upload(&dir);
        write.enable_overwrite_detection = detection;
        let offer = read.init_data_stream_for_cm().await.unwrap();
        assert_eq!(offer.is_some(), detection);
        if let Some((last_modified, file_size)) = offer {
            let digest = FileTransferDigest { id: 1, last_modified, file_size, ..Default::default() };
            assert!(matches!(
                write.download_digest(false, &digest).await.unwrap(), DigestCheckResult::NeedConfirm(_)
            ));
            assert!(read.acknowledge_upload_digest(0));
            let request = approval(0, 0);
            assert!(read.confirm(&request).await);
            // Unmodified 1.5.5 applies the local choice but omits this message.
            if send_confirm {
                let msg = new_send_confirm(request);
                let Some(message::Union::FileAction(action)) = msg.union else { panic!() };
                let Some(file_action::Union::SendConfirm(req)) = action.union else { panic!() };
                assert!(write.confirm(&req).await);
            }
        }
        while let Some(block) = read.read().await.unwrap() {
            let eof = block.data.is_empty();
            write.write(block).await.unwrap();
            if eof { break; }
        }
        assert!(std::fs::read_dir(&dir.0).unwrap().flatten()
            .any(|file| file.file_name().to_string_lossy().starts_with(".idesk-")));
        write.finish_upload_file().await.unwrap();
        assert!(write.data_stream.is_none());
        assert!(!write.download.as_ref().unwrap().has_active_pair());
        assert_eq!(std::fs::read(target).unwrap(), b"received");
        assert_eq!(std::fs::read(data).unwrap(), b"other data");
        assert_eq!(std::fs::read(metadata).unwrap(), b"other metadata");
    }
}

#[tokio::test]
async fn implicit_overwrite_never_authorizes_downloads_other_files_or_unoffered_offsets() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"original").unwrap();
    let digest = FileTransferDigest { id: 1, file_size: 8, ..Default::default() };
    for detection in [true, false] {
        let mut receiver = dir.job();
        receiver.enable_overwrite_detection = detection;
        receiver.download_digest(false, &digest).await.unwrap();
        assert!(receiver.write(block()).await.is_err());
    }
    let mut receiver = upload(&dir);
    receiver.download_digest(false, &digest).await.unwrap();
    receiver.confirm(&approval(0, 1)).await;
    assert!(receiver.write(block()).await.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");

    let mut receiver = TransferJob::new_write(
        1, JobType::Generic, String::new(), DataSource::FilePath(dir.0.clone()), 0, false, false, true,
    ).with_files(["a", "b"].iter().map(|name| FileEntry {
        name: (*name).into(), ..Default::default()
    }).collect()).unwrap();
    for name in ["a", "b"] {
        std::fs::write(dir.0.join(name), b"original").unwrap();
    }
    receiver.download_digest(false, &digest).await.unwrap();
    assert!(receiver.write(FileTransferBlock { file_num: 1, ..block() }).await.is_err());
    assert_eq!(std::fs::read(dir.0.join("b")).unwrap(), b"original");
}

#[tokio::test]
async fn oversized_resume_is_not_offered_even_if_the_partial_offset_fits() {
    let dir = DownloadDir::new();
    let file_size = u64::from(u32::MAX) + 1;
    let mut partial = upload(&dir);
    let digest = FileTransferDigest { file_size, ..hashed_digest(b"received") };
    partial.download_digest(false, &digest).await.unwrap();
    partial.write(block()).await.unwrap();
    drop(partial);
    let mut receiver = upload(&dir);
    receiver.is_resume = true;
    assert!(matches!(
        receiver.download_digest(true, &digest).await.unwrap(),
        DigestCheckResult::NeedConfirm(info) if !info.is_identical && info.transferred_size == 0
    ));
    receiver.confirm(&approval(0, 8)).await;
    assert!(receiver.write(block()).await.is_err());
    assert_eq!(std::fs::read(dir.0.join("file.txt.download")).unwrap(), b"received");
}

#[test]
fn mtime_failure_after_publication_is_nonfatal() {
    let dir = DownloadDir::new();
    // A missing path forces the same set_file_mtime error path as a read-only provider.
    download::set_published_mtime(&dir.0.join("missing"), 42);
}

#[tokio::test]
async fn two_file_upload_rechecks_both_files_when_the_final_acknowledgement_is_lost() {
    let source = DownloadDir::new();
    let dest = DownloadDir::new();
    for name in ["a", "b"] {
        std::fs::write(source.0.join(name), name.as_bytes()).unwrap();
    }
    let mut read = sender(source.0.clone(), true);
    let mut write = TransferJob::new_write(
        1, JobType::Generic, String::new(), DataSource::FilePath(dest.0.clone()), 0, false, false, true,
    ).with_files(read.files.clone()).unwrap();
    for n in 0..2 {
        let (last_modified, file_size) = read.init_data_stream_for_cm().await.unwrap().unwrap();
        let digest = FileTransferDigest { id: 1, file_num: n, last_modified, file_size, ..Default::default() };
        assert_eq!(read.gen_meta().file_num, (n - 1).max(0)); // no response yet
        assert!(!read.acknowledge_upload_digest(n + 1));
        assert!(matches!(write.download_digest(true, &digest).await.unwrap(), DigestCheckResult::NoSuchFile));
        assert!(write.data_stream.is_none());
        assert!(!write.download.as_ref().unwrap().has_active_pair());
        assert!(read.acknowledge_upload_digest(n));
        assert!(read.confirm(&approval(n, 0)).await);
        write.write(read.read().await.unwrap().unwrap()).await.unwrap();
        assert_eq!(read.gen_meta().file_num, 0); // last data block, before EOF
        let eof = read.read().await.unwrap().unwrap();
        assert!(eof.data.is_empty());
        assert_eq!(read.file_num, n + 1);
        assert_eq!(read.gen_meta().file_num, 0); // EOF sent but not delivered
        write.write(eof).await.unwrap();
        assert_eq!(read.gen_meta().file_num, 0); // no next digest or Done yet
    }
    assert!(!read.accepts_upload_done(2));
    read.mark_done_sent();
    assert!(read.awaiting_upload_done());
    assert!(!read.accepts_upload_done(1));
    assert_eq!(read.gen_meta().file_num, 0);
    let saved = serde_json::to_string(&read.gen_meta()).unwrap();
    write.finish_upload_file().await.unwrap();
    assert!(read.accepts_upload_done(2));
    for name in ["a", "b"] {
        assert_eq!(std::fs::read(dest.0.join(name)).unwrap(), name.as_bytes());
    }
    // Simulate a lost Done response. Recheck the published file on reconnection.
    let mut replay = sender(source.0.clone(), true);
    assert_eq!(replay.file_num, 0);
    replay.stage_resume(&[saved]).unwrap();
    assert!(replay.is_last_job);
    let mut replay = replay.track_upload();
    replay.resume_upload().await.unwrap();
    assert!(!replay.is_last_job);
    assert_eq!(replay.file_num, 0);
    let (last_modified, file_size) = replay.init_data_stream_for_cm().await.unwrap().unwrap();
    let mut resumed = TransferJob::new_write(
        1, JobType::Generic, String::new(), DataSource::FilePath(dest.0.clone()), 0, false, false, true,
    ).with_files(read.files.clone()).unwrap();
    resumed.is_resume = true;
    assert!(matches!(resumed.download_digest(true, &FileTransferDigest {
        id: 1, file_num: 0, last_modified, file_size, ..Default::default()
    }).await.unwrap(), DigestCheckResult::NeedConfirm(info) if info.transferred_size == 0));
}

#[tokio::test]
async fn single_file_retains_its_cursor_until_done_while_a_print_job_completes() {
    let dir = DownloadDir::new();
    let source = dir.0.join("item");
    std::fs::write(&source, b"bytes").unwrap();
    let mut upload = sender(source, true);
    upload.init_data_stream_for_cm().await.unwrap().unwrap();
    assert!(upload.confirm_upload_response(&approval(0, 0)).await);
    assert!(!upload.read().await.unwrap().unwrap().data.is_empty());
    assert!(upload.read().await.unwrap().unwrap().data.is_empty());
    upload.mark_done_sent();
    let mut reads = vec![upload];
    let mut writes = vec![TransferJob::new_write(
        2, JobType::Printer, String::new(), DataSource::MemoryCursor(Cursor::new(Vec::new())),
        0, false, true, false,
    )];
    writes[0].write(FileTransferBlock {
        id: 2, data: vec![42_u8].into(), ..Default::default()
    }).await.unwrap();
    let TransferDone::Receive(printer) = take_transfer_done(2, 1, &mut reads, &mut writes) else {
        panic!("print data was not delivered");
    };
    assert_eq!(printer.get_buf_data().await.unwrap(), Some(vec![42]));
    assert_eq!(reads[0].gen_meta().file_num, 0);
    assert!(reads[0].awaiting_upload_done());
    assert!(matches!(take_transfer_done(1, 1, &mut reads, &mut writes), TransferDone::Notify));
    assert!(reads.is_empty() && writes.is_empty());
}

#[tokio::test]
async fn unverified_peer_skip_requires_rescan_while_local_skip_reports_skipped() {
    let dir = DownloadDir::new();
    let path = dir.0.join("file");
    std::fs::write(&path, b"x").unwrap();
    for from_peer in [true, false] {
        let mut read = sender(path.clone(), true);
        read.is_resume = true;
        read.init_data_stream_for_cm().await.unwrap();
        let mut skip = approval(0, 0);
        skip.set_skip(true);
        if from_peer {
            assert!(read.confirm_upload_response(&skip).await);
        } else {
            assert!(read.confirm(&skip).await);
        }
        assert!(read.job_skipped());
        assert_eq!(read.job_error().as_deref(), Some(if from_peer { RESCAN } else { "skipped" }));
        assert!(read.job_completed());
        assert_eq!(read.file_num, 1);
        assert_eq!(read.gen_meta().file_num, 0);
    }
}

#[tokio::test]
async fn old_receiver_can_hold_the_last_payload_through_skips_and_empty_files() {
    let dir = DownloadDir::new();
    for name in ["a", "b", "c", "d", "e", "f"] {
        std::fs::write(dir.0.join(name), b"x").unwrap();
    }
    let mut read = sender(dir.0.clone(), true);
    // Directory enumeration order varies by platform. Empty the third entry
    // and rescan rather than relying on the lexical order of the names.
    std::fs::write(dir.0.join(&read.files[2].name), b"").unwrap();
    read = sender(dir.0.clone(), true);
    let empty = read.files.iter().position(|f| f.size == 0).unwrap();
    read.files.swap(2, empty);
    // Transport acknowledgements can advance. A saved job must still replay
    // the first file skipped without a verified peer response.
    let check_cursor = |read: &TransferJob, expected: i32| {
        assert_eq!(read.upload_cursor, Some(expected));
        assert_eq!(read.gen_meta().file_num, expected.min(1));
    };
    for n in 0..6 {
        read.init_data_stream_for_cm().await.unwrap().unwrap();
        assert!(!read.acknowledge_upload_digest(n + 1));
        // The receiver may answer before publishing its current staging file.
        // Only the payloads of 0, 3 and 4 prove progress on the preceding file.
        check_cursor(&read, if n == 5 { 3 } else { 0 });
        let mut req = approval(n, 0);
        if n == 1 {
            req.set_skip(true);
        }
        assert!(read.confirm_upload_response(&req).await);
        check_cursor(&read, match n { 4 => 3, 5 => 4, _ => 0 });
        if n == 1 || n == 5 {
            continue;
        }
        if n != 2 {
            assert!(!read.read().await.unwrap().unwrap().data.is_empty());
        }
        assert!(read.read().await.unwrap().unwrap().data.is_empty());
        check_cursor(&read, if n == 4 { 3 } else { 0 });
    }
    assert_eq!(read.job_error().as_deref(), Some(RESCAN));
}

#[test]
fn upload_done_never_consumes_an_overlapping_print_or_download_job() {
    for kind in [JobType::Printer, JobType::Generic] {
        let mut upload = TransferJob::default().track_upload();
        upload.id = 7;
        upload.file_num = 2;
        let mut reads = vec![upload];
        let mut writes = vec![TransferJob::new_write(
            7, kind, String::new(), DataSource::MemoryCursor(std::io::Cursor::new(vec![42])),
            0, false, true, false,
        )];
        assert!(matches!(take_transfer_done(7, 2, &mut reads, &mut writes), TransferDone::Ignore));
        reads[0].mark_done_sent();
        assert!(matches!(take_transfer_done(7, 1, &mut reads, &mut writes), TransferDone::Ignore));
        assert!(matches!(take_transfer_done(7, 2, &mut reads, &mut writes), TransferDone::Notify));
        assert!(reads.is_empty());
        assert_eq!(writes.len(), 1);
        assert!(matches!(take_transfer_done(7, 0, &mut reads, &mut writes),
            TransferDone::Receive(job) if job.r#type == kind));
        assert!(writes.is_empty());
    }
}

#[tokio::test]
async fn skipped_file_and_legacy_upload_do_not_advance_without_a_peer_response() {
    let dir = DownloadDir::new();
    for name in ["a", "b"] {
        std::fs::write(dir.0.join(name), b"x").unwrap();
    }
    let mut read = sender(dir.0.clone(), true);
    read.init_data_stream_for_cm().await.unwrap();
    let mut skip = approval(0, 0);
    skip.set_skip(true);
    assert!(read.acknowledge_upload_digest(0));
    read.confirm(&skip).await;
    assert_eq!(read.gen_meta().file_num, 0);
    read.init_data_stream_for_cm().await.unwrap();
    assert!(read.acknowledge_upload_digest(1));
    assert_eq!(read.gen_meta().file_num, 0);
    let mut legacy = sender(dir.0.clone(), false);
    for _ in 0..2 {
        legacy.init_data_stream_for_cm().await.unwrap();
        assert!(!legacy.read().await.unwrap().unwrap().data.is_empty());
        assert!(legacy.read().await.unwrap().unwrap().data.is_empty());
    }
    assert_eq!(legacy.gen_meta().file_num, 0);
}

#[cfg(any(windows, unix))]
#[test]
fn disk_root_accepts_only_a_valid_relative_target() {
    #[cfg(windows)]
    let root = PathBuf::from(r"D:\");
    #[cfg(unix)]
    let root = PathBuf::from("/");
    let name = format!("idesk-{}-root/sub/file.txt", std::process::id());
    assert_eq!(download::validated_target(&root, &name).unwrap(), root.join(&name));
    for bad in ["", ".", "../file", "/file", "dir/../file", "a/\0b"] {
        assert!(download::validated_target(&root, bad).is_err());
    }
    #[cfg(windows)]
    for bad in [r"C:\file", r"dir\..\file", "dir:stream/file", "dir./file", "a/b*"] {
        assert!(download::validated_target(&root, bad).is_err());
    }
}

#[tokio::test]
async fn finish_queue_orders_the_next_digest_and_done_after_publication() {
    let dir = DownloadDir::new();
    let mut job = dir.job_with_files(["first", "second"].iter()
        .map(|name| FileEntry { name: (*name).into(), ..Default::default() }).collect());
    let mut queue = FinishQueue::default();
    job.download_digest(false, &hashed_digest(b"received")).await.unwrap();
    job.write(block()).await.unwrap();
    assert!(queue.submit(&mut job, FinishBoundary::Digest(1), "digest").is_none());
    assert!(queue.submit(&mut job, FinishBoundary::Block(1), "block").is_none());
    assert!(queue.submit(&mut job, FinishBoundary::Done, "done").is_none());
    assert!(job.data_stream.is_none());
    assert!(queue.is_pending(1));
    assert!(!dir.0.join("file.txt/first").exists());
    let (id, number, result) = queue.next().await;
    assert_eq!((id, number, result.unwrap()), (1, 0, "digest"));
    assert_eq!(std::fs::read(dir.0.join("file.txt/first")).unwrap(), b"received");
    assert_eq!(queue.resume(&mut job, FinishBoundary::Digest(1), "digest"), Some("digest"));
    announce(&mut job, 1, 8).await;
    assert_eq!(queue.next().await.2.unwrap(), "block");
    assert_eq!(queue.resume(&mut job, FinishBoundary::Block(1), "block"), Some("block"));
    job.write(FileTransferBlock { file_num: 1, ..block() }).await.unwrap();
    assert_eq!(queue.next().await.2.unwrap(), "done");
    assert!(queue.resume(&mut job, FinishBoundary::Done, "done").is_none());
    let (_, number, result) = queue.next().await;
    assert_eq!((number, result.unwrap()), (1, "done"));
    assert!(!queue.is_pending(1));
    assert_eq!(std::fs::read(dir.0.join("file.txt/second")).unwrap(), b"received");
    queue.shutdown().await;
}

#[tokio::test]
async fn queued_finish_cancels_before_publication_and_releases_the_target_lock() {
    // The current-thread runtime cannot poll the spawned worker before
    // the first yield. Cancel while its staging guards are already detached.
    for disconnect in [false, true] {
        let dir = DownloadDir::new();
        let mut job = dir.job();
        let mut queue = FinishQueue::default();
        job.download_digest(false, &hashed_digest(b"received")).await.unwrap();
        job.write(block()).await.unwrap();
        assert!(queue.submit(&mut job, FinishBoundary::Done, "done").is_none());
        if !disconnect {
            assert!(queue.submit(&mut job, FinishBoundary::Cancel, "cancel").is_none());
            assert_eq!(queue.next().await.2.unwrap(), "cancel");
        }
        queue.shutdown().await;
        assert!(!queue.is_pending(1));
        assert!(!dir.0.join("file.txt").exists());
        for suffix in ["download", "digest"] {
            assert_eq!(dir.0.join(format!("file.txt.{suffix}")).exists(), disconnect);
        }
        let mut next = dir.job();
        announce(&mut next, 0, 8).await;
        assert!(next.confirm(&approval(0, 0)).await);
        next.write(block()).await.unwrap();
        next.finish_download().await.unwrap();
        assert_eq!(std::fs::read(dir.0.join("file.txt")).unwrap(), b"received");
    }
}

#[test]
fn only_one_of_cancel_and_publication_can_win() {
    let token = FinishCancel::default();
    let flag = token.flag();
    token.cancel(true);
    assert!(flag.load(Ordering::Acquire));
    assert!(token.commit().is_err());
    assert!(token.discard());
    let token = FinishCancel::default();
    token.commit().unwrap();
    token.cancel(true);
    assert!(!token.discard());
    assert!(token.commit().is_err());
}

#[tokio::test]
async fn receiver_without_detection_cannot_offer_or_accept_an_offset() {
    let dir = DownloadDir::new();
    let digest = hashed_digest(b"received");
    interrupt_after_prefix(&dir, true, &digest).await;
    let mut legacy = dir.job();
    legacy.enable_overwrite_detection = false;
    legacy.is_resume = true;
    assert!(matches!(legacy.download_digest(true, &digest).await.unwrap(),
        DigestCheckResult::NeedConfirm(info) if info.transferred_size == 0));
    assert!(legacy.confirm(&approval(0, 3)).await);
    assert!(legacy.write(block()).await.is_err());
    assert_eq!(std::fs::read(dir.0.join("file.txt.download")).unwrap(), b"rec");
}
