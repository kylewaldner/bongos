use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::{Context, Poll, Wake, Waker};

use crate::cancel::CancelToken;

#[derive(Default)]
struct CountingWaker(AtomicUsize);

impl Wake for CountingWaker {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn poll<F: Future<Output = ()> + Unpin>(future: &mut F, waker: &Waker) -> Poll<()> {
    Pin::new(future).poll(&mut Context::from_waker(waker))
}

fn assert_owning<F: Future<Output = ()> + Unpin + Send + 'static>(_: &F) {}

#[test]
fn a_new_token_is_not_cancelled_and_clones_share_the_flag() {
    let token = CancelToken::default();
    assert!(!token.is_cancelled());
    let clone = token.clone();
    clone.cancel();
    assert!(token.is_cancelled());
    assert!(clone.is_cancelled());
}

#[test]
fn cancelled_before_registering_resolves_at_once() {
    let token = CancelToken::new();
    token.cancel();
    let counter = Arc::new(CountingWaker::default());
    let waker = Waker::from(counter.clone());
    let mut future = token.cancelled();
    assert_eq!(poll(&mut future, &waker), Poll::Ready(()));
    assert_eq!(counter.0.load(Ordering::SeqCst), 0);
}

#[test]
fn cancelled_after_registering_wakes_every_waiter() {
    let token = CancelToken::new();
    let first = Arc::new(CountingWaker::default());
    let second = Arc::new(CountingWaker::default());
    let first_waker = Waker::from(first.clone());
    let second_waker = Waker::from(second.clone());
    let mut first_future = token.cancelled();
    let mut second_future = token.cancelled();
    assert_eq!(poll(&mut first_future, &first_waker), Poll::Pending);
    assert_eq!(poll(&mut second_future, &second_waker), Poll::Pending);
    // Polling again with the same waker registers nothing new.
    assert_eq!(poll(&mut first_future, &first_waker), Poll::Pending);

    token.cancel();
    assert_eq!(first.0.load(Ordering::SeqCst), 1);
    assert_eq!(second.0.load(Ordering::SeqCst), 1);
    assert_eq!(poll(&mut first_future, &first_waker), Poll::Ready(()));
    assert_eq!(poll(&mut second_future, &second_waker), Poll::Ready(()));
}

#[test]
fn the_cancelled_future_owns_the_flag() {
    let token = CancelToken::new();
    let canceller = token.clone();
    let mut future = token.cancelled();
    assert_owning(&future);
    drop(token);

    let counter = Arc::new(CountingWaker::default());
    let waker = Waker::from(counter.clone());
    assert_eq!(poll(&mut future, &waker), Poll::Pending);
    canceller.cancel();
    assert_eq!(counter.0.load(Ordering::SeqCst), 1);
    assert_eq!(poll(&mut future, &waker), Poll::Ready(()));
}

#[test]
fn the_cancelled_future_survives_its_last_token() {
    // The flag lives as long as the future even when every token is gone.
    let mut future = CancelToken::new().cancelled();
    let waker = Waker::noop();
    assert_eq!(poll(&mut future, waker), Poll::Pending);
}
