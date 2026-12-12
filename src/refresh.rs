use std::sync::Mutex;
use tokio::sync::{Mutex as Queue, Notify};

/// One batch across subscriptions and rulesets, including concurrent commands.
/// A full batch drains before another starts. Cancellation drops a slot just
/// like a completed request, even if its owner never receives the result.
pub(crate) struct ChunkedLoader {
    batch: Mutex<Batch>,
    queue: Queue<()>,
    ready: Notify,
}

struct Batch {
    limit: usize,
    started: usize,
    running: usize,
}

impl ChunkedLoader {
    pub fn new(limit: usize) -> Self {
        Self {
            batch: Mutex::new(Batch {
                limit,
                started: 0,
                running: 0,
            }),
            queue: Queue::new(()),
            ready: Notify::new(),
        }
    }

    pub fn set_limit(&self, limit: usize) {
        self.batch.lock().unwrap().limit = limit;
        self.ready.notify_one();
    }

    pub fn limit(&self) -> usize {
        self.batch.lock().unwrap().limit
    }

    pub async fn acquire(&self) -> Slot<'_> {
        // Only the head of the FIFO waits for the batch to drain.
        let _turn = self.queue.lock().await;
        loop {
            {
                let mut batch = self.batch.lock().unwrap();
                if batch.started < batch.limit {
                    batch.started += 1;
                    batch.running += 1;
                    return Slot(self);
                }
            }
            self.ready.notified().await;
        }
    }
}

pub(crate) struct Slot<'a>(&'a ChunkedLoader);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut batch = self.0.batch.lock().unwrap();
        batch.running -= 1;
        if batch.running == 0 {
            batch.started = 0;
            self.0.ready.notify_one();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::{FutureExt, poll};

    #[tokio::test]
    async fn chunks_drain_before_refill_and_resize_without_interrupting_work() {
        let loader = ChunkedLoader::new(2);
        let first = loader.acquire().await;
        let second = loader.acquire().await;
        let mut next = std::pin::pin!(loader.acquire());
        assert!(poll!(&mut next).is_pending());
        drop(first);
        assert!(poll!(&mut next).is_pending());
        loader.set_limit(1);
        assert!(poll!(&mut next).is_pending());
        drop(second);
        let third = next.await;
        assert!(loader.acquire().now_or_never().is_none());
        loader.set_limit(2);
        let fourth = loader.acquire().await;
        assert!(loader.acquire().now_or_never().is_none());
        drop((third, fourth));
        assert!(loader.acquire().now_or_never().is_some());
    }
}
