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
// Never retain an unbounded stream behind a slow disk.
const MAX_DEFERRED: usize = 64;

struct Pending<T> {
    number: i32,
    worker: Option<FinishCancel>,
    messages: VecDeque<T>,
    cancelling: bool,
    overflow: bool,
}

type Completion = (i32, FinishCancel, ResultType<()>);

/// Each loop owns one queue. Keep the original job visible for progress,
/// cancellation and ID exclusion while the worker owns just its open file.
pub struct FinishQueue<T> {
    pending: HashMap<i32, Pending<T>>,
    tx: mpsc::UnboundedSender<Completion>,
    rx: mpsc::UnboundedReceiver<Completion>,
    workers: usize,
}

impl<T> Default for FinishQueue<T> {
    fn default() -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self { pending: HashMap::new(), tx, rx, workers: 0 }
    }
}

impl<T> FinishQueue<T> {
    pub fn submit(&mut self, job: &mut TransferJob, boundary: FinishBoundary, event: T) -> Option<T> {
        if let Some(pending) = self.pending.get_mut(&job.id()) {
            if matches!(boundary, FinishBoundary::Cancel | FinishBoundary::Interrupt) {
                if let Some(cancel) = &pending.worker {
                    cancel.cancel(matches!(boundary, FinishBoundary::Cancel));
                }
                pending.messages.clear();
                pending.messages.push_back(event);
                pending.cancelling = true;
            } else if !pending.cancelling && !pending.overflow {
                if pending.messages.len() >= MAX_DEFERRED {
                    if let Some(cancel) = &pending.worker {
                        cancel.cancel(false);
                    }
                    pending.overflow = true;
                } else {
                    pending.messages.push_back(event);
                }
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
            number, worker: None, messages: VecDeque::new(), cancelling: false, overflow: false,
        });
        state.number = number;
        state.messages.push_front(event);
        state.worker = Some(cancel.clone());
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
        if !pending.cancelling {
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
                    pending.messages.pop_front().ok_or_else(|| anyhow!(RESCAN))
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
