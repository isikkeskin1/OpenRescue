use crate::{Error, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    /// `None` when the amount of work is genuinely not known.
    pub total: Option<u64>,
}

const UNKNOWN: u64 = u64::MAX;

/// Cancellation and measured progress, shared between a worker and its owner.
#[derive(Clone, Default)]
pub struct Job(Arc<Inner>);

struct Inner {
    cancelled: Arc<AtomicBool>,
    done: AtomicU64,
    total: AtomicU64,
}

impl Default for Inner {
    fn default() -> Self {
        Self {
            cancelled: Arc::default(),
            done: AtomicU64::new(0),
            total: AtomicU64::new(UNKNOWN),
        }
    }
}

impl Job {
    pub fn new() -> Self {
        Self::default()
    }
    /// Shares cancellation with this job but measures its own progress.
    pub fn child(&self) -> Self {
        Self(Arc::new(Inner {
            cancelled: self.0.cancelled.clone(),
            ..Inner::default()
        }))
    }
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::Relaxed);
    }
    /// Engines call this at least once per block of work.
    pub fn check(&self) -> Result<()> {
        if self.0.cancelled.load(Ordering::Relaxed) {
            Err(Error::Cancelled)
        } else {
            Ok(())
        }
    }
    pub fn set_total(&self, total: u64) {
        self.0.total.store(total, Ordering::Relaxed);
    }
    pub fn set_done(&self, done: u64) {
        self.0.done.store(done, Ordering::Relaxed);
    }
    pub fn progress(&self) -> Progress {
        let total = self.0.total.load(Ordering::Relaxed);
        Progress {
            done: self.0.done.load(Ordering::Relaxed),
            total: (total != UNKNOWN).then_some(total),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_shares_cancellation_but_not_progress() {
        let parent = Job::new();
        let child = parent.child();
        child.set_done(9);
        assert_eq!(parent.progress().done, 0);
        parent.cancel();
        assert!(child.check().is_err());
    }
}
