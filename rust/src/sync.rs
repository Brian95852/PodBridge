//! Small threading helpers.

use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Locks even if another thread panicked while holding the lock: a stuck stream is worse than a slightly stale value.
pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// A flag that can be waited on, shared by clones.
#[derive(Clone, Default)]
pub struct Cancel(Arc<(Mutex<bool>, Condvar)>);

impl Cancel {
    pub fn cancel(&self) {
        *lock(&self.0.0) = true;
        self.0.1.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        *lock(&self.0.0)
    }

    /// Waits up to `duration`; true if cancelled.
    pub fn wait(&self, duration: Duration) -> bool {
        let until = Instant::now() + duration;
        let mut cancelled = lock(&self.0.0);
        while !*cancelled {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            cancelled = self.0.1.wait_timeout(cancelled, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        true
    }
}
