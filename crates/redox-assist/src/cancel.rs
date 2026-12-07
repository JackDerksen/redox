use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// Cancels an in-flight request from another thread.
///
/// Cancelling shuts the request's socket down, so a blocked read returns at
/// once and llama-server sees the client go away and stops generating.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    inner: Arc<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
    cancelled: AtomicBool,
    stream: Mutex<Option<TcpStream>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.inner.cancelled.store(true, Ordering::SeqCst);
        if let Some(stream) = lock(&self.inner.stream).take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.cancelled.load(Ordering::SeqCst)
    }

    /// Ties `stream` to this token until the returned guard drops.
    pub(crate) fn attach(&self, stream: &TcpStream) -> io::Result<Attached<'_>> {
        let clone = stream.try_clone()?;
        let mut slot = lock(&self.inner.stream);
        if self.is_cancelled() {
            let _ = clone.shutdown(Shutdown::Both);
        } else {
            *slot = Some(clone);
        }
        Ok(Attached { token: self })
    }
}

pub(crate) struct Attached<'a> {
    token: &'a CancelToken,
}

impl Drop for Attached<'_> {
    fn drop(&mut self) {
        lock(&self.token.inner.stream).take();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
