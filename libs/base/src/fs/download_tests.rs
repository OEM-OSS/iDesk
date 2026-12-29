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

fn approval(file_num: i32, offset: u32) -> FileTransferSendConfirmRequest {
    FileTransferSendConfirmRequest {
        id: 1,
        file_num,
        union: Some(file_transfer_send_confirm_request::Union::OffsetBlk(offset)),
        ..Default::default()
    }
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

#[tokio::test]
async fn download_requires_confirmation_to_overwrite() {
    let dir = DownloadDir::new();
    let target = dir.0.join("file.txt");
    std::fs::write(&target, b"original").unwrap();
    let mut job = dir.job();
    assert!(job.write(block()).await.is_err());
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert!(!dir.0.join("file.txt.download").exists());

    job.confirm(&approval(0, 0)).await;
    job.write(block()).await.unwrap();
    assert!(job.set_files(vec![FileEntry::default()]).is_err());
    job.finish_download().unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"received");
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
    job.write(block()).await.unwrap();
    let second = dir.0.join("file.txt/second.txt");
    std::fs::write(&second, b"original").unwrap();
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
    job.finish_download().unwrap();
    assert_eq!(std::fs::read(&second).unwrap(), b"received");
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
        let mut digest = FileTransferDigest {
            id: 1,
            file_size: block().data.len() as _,
            last_modified: 1,
            ..Default::default()
        };
        let mut interrupted = dir.job();
        interrupted.set_digest(digest.file_size, digest.last_modified);
        let partial = FileTransferBlock {
            data: b"rec".to_vec().into(),
            ..block()
        };
        interrupted.write(partial).await.unwrap();
        drop(interrupted);

        let mut job = dir.job();
        job.is_resume = resuming;
        digest.last_modified += u64::from(changed);
        job.set_digest(digest.file_size, digest.last_modified);
        let confirmation = match job.download_digest(true, &digest).unwrap() {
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
        job.finish_download().unwrap();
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
    let job = dir.job();
    job.modify_time();
    job.remove_download_file();
    assert_eq!(std::fs::read(&target).unwrap(), b"original");
    assert_eq!(std::fs::read(&staging).unwrap(), b"another transfer");

    let metadata_only = DownloadDir::new();
    let metadata = metadata_only.0.join("file.txt.digest");
    std::fs::write(&metadata, b"unrelated file").unwrap();
    assert!(metadata_only.job().write(block()).await.is_err());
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
    assert!(job.write(block()).await.is_err());
    job.modify_time();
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
        assert!(job.write(block()).await.is_err());
        job.modify_time();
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
    first.set_digest(20, 3);
    first.write(block()).await.unwrap();
    let mut second = upload(&dir);
    second.is_resume = true;
    second.set_digest(20, 3);
    let digest = FileTransferDigest {
        id: 1, file_size: 20, last_modified: 3, ..Default::default()
    };
    assert!(matches!(
        second.download_digest(true, &digest).unwrap(),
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
        job.download_digest(true, &digest).unwrap();
        job.set_digest(20, 3);
        job.confirm(&approval(0, 0)).await;
        job.write(block()).await.unwrap();
        assert!(job.finish_upload_file().await.is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        job.remove_download_file();
    }
}
