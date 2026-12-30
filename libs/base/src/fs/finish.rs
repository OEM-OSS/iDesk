use super::{TransferJob, RESCAN};
use hbb_common::{anyhow::anyhow, bail, futures_util::FutureExt, ResultType};
use std::{
    collections::{HashMap, VecDeque},
    panic::AssertUnwindSafe,
    sync::{
        atomic::{AtomicBool, AtomicU8, Ordering},
        Arc,
    },
};
use tokio::sync::mpsc;

const OPEN: u8 = 0;
const INTERRUPTED: u8 = 1;
const CANCELLED: u8 = 2;
const PUBLISHING: u8 = 3;

// The hash loop checks the flag between reads. The final CAS makes cancel
// and the irreversible rename/provider finish mutually exclusive.
#[derive(Debug, Default, Clone)]
pub(super) struct FinishCancel {
    stop: Arc<AtomicBool>,
    phase: Arc<AtomicU8>,
}

impl FinishCancel {
    pub(super) fn flag(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    pub(super) fn check(&self) -> ResultType<()> {
        if self.phase.load(Ordering::Acquire) != OPEN {
            bail!(RESCAN);
        }
        Ok(())
    }

    pub(super) fn commit(&self) -> ResultType<()> {
        self.phase.compare_exchange(OPEN, PUBLISHING, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ()).map_err(|_| anyhow!(RESCAN))
    }

    pub(super) fn cancel(&self, discard: bool) {
        let next = if discard { CANCELLED } else { INTERRUPTED };
        // Explicit cancellation can upgrade a prior interruption, but cannot
        // withdraw a publication that already owns the commit point.
        let previous = self.phase.fetch_max(next, Ordering::AcqRel);
        if previous != PUBLISHING {
            self.stop.store(true, Ordering::Release);
        }
    }

    pub(super) fn discard(&self) -> bool {
        self.phase.load(Ordering::Acquire) == CANCELLED
    }
}

#[derive(Clone, Copy)]
pub enum FinishBoundary {
    Block(i32),
    Digest(i32),
    Done,
    Ordered,
    Cancel,
    Interrupt,
}

// A legacy sender may pipeline payloads without waiting for a digest reply.
// Allow 256 ordinary 128 KiB blocks per pending job. Bound the payload
// separately so a larger peer block cannot grow the buffer beyond 32 MiB.
const MAX_DEFERRED: usize = 256;
const MAX_DEFERRED_BYTES: usize = 32 * 1024 * 1024;

struct Pending<T> {
    number: i32,
    worker: Option<FinishCancel>,
    messages: VecDeque<(T, usize)>,
    bytes: usize,
    cancelling: bool,
    overflow: bool,
}

impl<T> Pending<T> {
    fn defer(&mut self, id: i32, event: T, size: usize, front: bool) {
        if self.messages.len() >= MAX_DEFERRED || size > MAX_DEFERRED_BYTES - self.bytes {
            log::warn!(
                "Finish queue overflow for job {}, file {} ({} messages, {} bytes); rescan required",
                id, self.number, self.messages.len(), self.bytes
            );
            self.overflow = true;
            self.messages.clear();
            self.bytes = 0;
            // Interrupt only before commit. A worker that won the publication
            // CAS must finish its rename/provider call before we report RESCAN.
            if let Some(cancel) = &self.worker {
                cancel.cancel(false);
            }
            return;
        }
        self.bytes += size;
        if front {
            self.messages.push_front((event, size));
        } else {
            self.messages.push_back((event, size));
        }
    }
}

type Completion = (i32, FinishCancel, ResultType<()>);

/// Each loop owns one queue. Keep the original job visible for progress,
/// cancellation and ID exclusion while the worker owns just its open file.
pub struct FinishQueue<T> {
    pending: HashMap<i32, Pending<T>>,
    tx: mpsc::UnboundedSender<Completion>,
    rx: mpsc::UnboundedReceiver<Completion>,
    workers: usize,
    payload_size: fn(&T) -> usize,
}

impl<T> Default for FinishQueue<T> {
    fn default() -> Self {
        Self::with_payload_size(|_| 0)
    }
}

impl<T> FinishQueue<T> {
    pub fn with_payload_size(payload_size: fn(&T) -> usize) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self { pending: HashMap::new(), tx, rx, workers: 0, payload_size }
    }

    pub fn submit(&mut self, job: &mut TransferJob, boundary: FinishBoundary, event: T) -> Option<T> {
        if let Some(pending) = self.pending.get_mut(&job.id()) {
            if matches!(boundary, FinishBoundary::Cancel | FinishBoundary::Interrupt) {
                if let Some(cancel) = &pending.worker {
                    cancel.cancel(matches!(boundary, FinishBoundary::Cancel));
                }
                pending.messages.clear();
                pending.bytes = 0;
                pending.messages.push_back((event, 0));
                pending.cancelling = true;
            } else if !pending.cancelling && !pending.overflow {
                let size = (self.payload_size)(&event);
                pending.defer(job.id(), event, size, false);
            }
            return None;
        }
        self.resume(job, boundary, event)
    }

    // Replay skips the input FIFO but still checks for another file boundary.
    pub fn resume(&mut self, job: &mut TransferJob, boundary: FinishBoundary, event: T) -> Option<T> {
        job.background_finish = true;
        let active = job.pending_download_number();
        #[cfg(any(target_os = "android", all(test, unix)))]
        let active = active.or_else(|| job.pending_document_number());
        let Some(number) = active else { return Some(event) };
        match boundary {
            FinishBoundary::Block(n) | FinishBoundary::Digest(n) if n != number => {}
            FinishBoundary::Done => {}
            _ => return Some(event),
        }
        let id = job.id();
        let cancel = FinishCancel::default();
        let state = self.pending.entry(id).or_insert_with(|| Pending {
            number, worker: None, messages: VecDeque::new(), bytes: 0, cancelling: false, overflow: false,
        });
        state.number = number;
        state.worker = Some(cancel.clone());
        let size = (self.payload_size)(&event);
        state.defer(id, event, size, true);
        self.workers += 1;
        let tx = self.tx.clone();
        #[cfg(any(target_os = "android", all(test, unix)))]
        if job.is_document() {
            spawn_finish(tx, id, cancel.clone(), job.take_document_finish(cancel));
            return None;
        }
        spawn_finish(tx, id, cancel.clone(), job.take_download_finish(cancel));
        None
    }

    fn complete(&mut self, (id, token, result): Completion) -> Option<(i32, i32, ResultType<T>)> {
        self.workers -= 1;
        let pending = self.pending.get_mut(&id)?;
        if !Arc::ptr_eq(&pending.worker.as_ref()?.phase, &token.phase) {
            return None; // A late completion belongs to a removed job.
        }
        pending.worker = None;
        // An overflow invalidates the deferred sequence even if the previous
        // file finished successfully. next() reports it once, in job order.
        if !pending.cancelling && !pending.overflow {
            if let Err(err) = result {
                let number = pending.number;
                self.pending.remove(&id);
                return Some((id, number, Err(err)));
            }
        }
        None
    }

    // Cancellation-safe in select!: a completion is never held across an await.
    pub async fn next(&mut self) -> (i32, i32, ResultType<T>) {
        loop {
            if let Some((&id, pending)) = self.pending.iter_mut().find(|(_, p)| p.worker.is_none()) {
                let number = pending.number;
                let event = if pending.overflow && !pending.cancelling {
                    Err(anyhow!(RESCAN))
                } else {
                    match pending.messages.pop_front() {
                        Some((event, size)) => {
                            pending.bytes -= size;
                            Ok(event)
                        }
                        None => Err(anyhow!(RESCAN)),
                    }
                };
                if pending.messages.is_empty() || event.is_err() {
                    self.pending.remove(&id);
                }
                return (id, number, event);
            }
            let finished = self.rx.recv().await.expect("queue retains its sender");
            if let Some(failure) = self.complete(finished) {
                return failure;
            }
        }
    }

    pub fn is_pending(&self, id: i32) -> bool {
        self.pending.contains_key(&id)
    }

    pub fn forget(&mut self, id: i32) {
        if let Some(cancel) = self.pending.remove(&id).and_then(|p| p.worker) {
            cancel.cancel(true);
        }
    }

    fn interrupt(&self) {
        for worker in self.pending.values().filter_map(|p| p.worker.as_ref()) {
            worker.cancel(false);
        }
    }

    pub async fn shutdown(&mut self) {
        self.interrupt();
        self.pending.clear();
        while self.workers != 0 {
            let _ = self.rx.recv().await.expect("queue retains its sender");
            self.workers -= 1;
        }
    }
}

impl<T> Drop for FinishQueue<T> {
    fn drop(&mut self) {
        self.interrupt();
    }
}

fn spawn_finish(
    tx: mpsc::UnboundedSender<Completion>,
    id: i32,
    token: FinishCancel,
    task: impl std::future::Future<Output = ResultType<()>> + Send + 'static,
) {
    tokio::spawn(async move {
        let result = AssertUnwindSafe(task).catch_unwind().await.unwrap_or_else(|_| Err(anyhow!(RESCAN)));
        let _ = tx.send((id, token, result));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        fs::{DataSource, JobType},
        message_proto::{FileEntry, FileTransferBlock},
    };
    use std::{fs, path::PathBuf};

    const BLOCK: usize = 128 * 1024;

    // Use the real staging worker, with (sequence, payload length) for the
    // following file so the boundary tests don't have to allocate 32 MiB.
    async fn staged() -> (PathBuf, TransferJob, FinishQueue<(usize, usize)>) {
        let root = std::env::temp_dir().join(format!("idesk_finish_{}", hbb_common::uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let files = ["first", "second"].iter()
            .map(|name| FileEntry { name: (*name).into(), ..Default::default() }).collect();
        let mut job = TransferJob::new_write(
            7, JobType::Generic, "/remote".into(), DataSource::FilePath(root.clone()),
            0, false, false, false,
        ).with_files(files).unwrap();
        job.write(FileTransferBlock {
            id: 7, file_num: 0, data: b"published".to_vec().into(), ..Default::default()
        }).await.unwrap();
        (root, job, FinishQueue::with_payload_size(|entry: &(usize, usize)| entry.1))
    }

    #[tokio::test]
    async fn deferred_queue_accepts_256_blocks_and_replays_in_order() {
        assert_eq!(MAX_DEFERRED, 256);
        assert_eq!(MAX_DEFERRED_BYTES, 256 * BLOCK);
        let (root, mut job, mut queue) = staged().await;
        for i in 0..256 {
            assert!(queue.submit(&mut job, FinishBoundary::Block(1), (i, BLOCK)).is_none());
        }
        assert_eq!(queue.pending[&7].bytes, 256 * BLOCK);
        for i in 0..256 {
            let (id, number, next) = queue.next().await;
            assert_eq!((id, number, next.unwrap()), (7, 0, (i, BLOCK)));
        }
        assert!(!queue.is_pending(7));
        assert_eq!(fs::read(root.join("first")).unwrap(), b"published");
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn deferred_overflow_waits_for_finish_and_preserves_a_published_file() {
        use hbb_common::futures_util::poll;

        for published in [false, true] {
            let (root, mut job, mut queue) = staged().await;
            // Tiny blocks isolate the message limit from the byte limit.
            for i in 0..256 {
                assert!(queue.submit(&mut job, FinishBoundary::Block(1), (i, 1)).is_none());
            }
            let token = queue.pending[&7].worker.clone().unwrap();
            // On the current-thread runtime we can force either side of commit.
            if published {
                let finished = queue.rx.recv().await.unwrap();
                assert!(finished.2.is_ok());
                queue.tx.send(finished).unwrap();
            }
            assert!(queue.submit(&mut job, FinishBoundary::Block(1), (256, 1)).is_none());
            assert!(queue.submit(&mut job, FinishBoundary::Done, (257, 0)).is_none());
            assert!(queue.pending[&7].overflow);
            assert!(queue.pending[&7].messages.is_empty());
            assert_eq!(token.flag().load(Ordering::Acquire), !published);
            if !published {
                let mut next = Box::pin(queue.next());
                assert!(poll!(&mut next).is_pending());
            }
            let (id, number, result) = queue.next().await;
            assert_eq!((id, number), (7, 0));
            assert_eq!(result.unwrap_err().to_string(), RESCAN);
            assert!(!queue.is_pending(7));
            assert_eq!(queue.workers, 0);
            if published {
                assert_eq!(fs::read(root.join("first")).unwrap(), b"published");
            } else {
                assert!(!root.join("first").exists());
            }
            assert!(!root.join("second").exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[tokio::test]
    async fn deferred_bytes_cannot_exceed_32_mib_even_with_fewer_messages() {
        let (root, mut job, mut queue) = staged().await;
        assert!(queue.submit(&mut job, FinishBoundary::Block(1), (0, MAX_DEFERRED_BYTES)).is_none());
        assert!(!queue.pending[&7].overflow);
        assert!(queue.submit(&mut job, FinishBoundary::Block(1), (1, 1)).is_none());
        assert!(queue.pending[&7].overflow);
        assert_eq!(queue.next().await.2.unwrap_err().to_string(), RESCAN);
        assert!(!queue.is_pending(7));
        fs::remove_dir_all(root).unwrap();
    }
}
