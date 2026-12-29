//! A cancel token: a flag that stops work early, and a future that resolves when it is set.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Poll, Waker};

/// A flag that stops work early. Clones share the flag. Work that waits can also await
/// [`CancelToken::cancelled`], which wakes it when the flag is set.
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<State>);

#[derive(Debug, Default)]
struct State {
    cancelled: AtomicBool,
    wakers: Mutex<Vec<Waker>>,
}

impl State {
    fn wakers(&self) -> MutexGuard<'_, Vec<Waker>> {
        self.wakers.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the flag and wakes every future waiting on [`CancelToken::cancelled`].
    pub fn cancel(&self) {
        self.0.cancelled.store(true, Ordering::SeqCst);
        let wakers = std::mem::take(&mut *self.0.wakers());
        for waker in wakers {
            waker.wake();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancelled.load(Ordering::Relaxed)
    }

    /// Resolves once the flag is set (at once when it already is), whether the future was created
    /// before or after the cancel. The future owns a handle to the flag, so it outlives `self`.
    pub fn cancelled(&self) -> impl Future<Output = ()> + Unpin + Send + 'static {
        let state = Arc::clone(&self.0);
        std::future::poll_fn(move |cx| {
            if state.cancelled.load(Ordering::SeqCst) {
                return Poll::Ready(());
            }
            {
                let mut wakers = state.wakers();
                if !wakers.iter().any(|waker| waker.will_wake(cx.waker())) {
                    wakers.push(cx.waker().clone());
                }
            }
            // Set between the first check and the registration: `cancel` may have taken the
            // wakers before this one was added.
            if state.cancelled.load(Ordering::SeqCst) {
                Poll::Ready(())
            } else {
                Poll::Pending
            }
        })
    }
}
