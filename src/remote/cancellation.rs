use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::Notify;

/// A cancellation flag shared by synchronous file operations and async FTP waits.
#[derive(Default)]
pub(crate) struct Cancellation {
    flag: AtomicBool,
    notify: Notify,
}

impl Cancellation {
    pub(crate) fn cancel(&self) {
        self.flag.store(true, Ordering::Relaxed);
        self.notify.notify_waiters();
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Relaxed)
    }

    pub(crate) fn flag(&self) -> &AtomicBool {
        &self.flag
    }

    pub(crate) fn check(&self) -> io::Result<()> {
        if self.is_cancelled() { Err(interrupted()) } else { Ok(()) }
    }

    pub(super) async fn wait(&self) {
        let cancelled = self.notify.notified();
        if !self.is_cancelled() {
            cancelled.await;
        }
    }
}

pub(super) fn interrupted() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}
