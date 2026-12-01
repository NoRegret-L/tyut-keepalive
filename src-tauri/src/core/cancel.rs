// SPDX-License-Identifier: MPL-2.0
use std::{sync::{Condvar, Mutex}, time::Duration};

#[derive(Default)]
pub(crate) struct Cancellation {
    cancelled: Mutex<bool>,
    changed: Condvar,
}
impl Cancellation {
    pub(crate) fn new() -> Self { Self::default() }
    pub(crate) fn is_cancelled(&self) -> bool {
        *self.cancelled.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub(crate) fn cancel(&self) {
        *self.cancelled.lock().unwrap_or_else(|e| e.into_inner()) = true;
        self.changed.notify_all();
    }
    // The predicate and notification share a mutex: no lost wakeup or polling.
    pub(crate) fn wait(&self, delay: Duration) -> bool {
        let guard = self.cancelled.lock().unwrap_or_else(|e| e.into_inner());
        let (guard, _) = self.changed.wait_timeout_while(guard, delay, |v| !*v)
            .unwrap_or_else(|e| e.into_inner());
        !*guard
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cancellation_wakes_wait_and_is_sticky() {
        use std::{sync::{Arc, mpsc}, thread};
        let token = Arc::new(Cancellation::new());
        let other = token.clone();
        let (ready_tx, ready_rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            ready_tx.send(()).unwrap();
            done_tx.send(other.wait(Duration::from_secs(60))).unwrap();
        });
        ready_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        token.cancel();
        assert!(!done_rx.recv_timeout(Duration::from_secs(3)).unwrap());
        worker.join().unwrap();
        assert!(token.is_cancelled());
        assert!(!token.wait(Duration::from_secs(60)));
        assert!(Cancellation::new().wait(Duration::ZERO));
    }
}
