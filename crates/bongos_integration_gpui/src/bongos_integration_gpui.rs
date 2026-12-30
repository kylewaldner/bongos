//! GPUI adapters for the integration crates, which stay free of GPUI themselves.

use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant},
};

use bongos_core::time::{AsyncClock, Clock, Timestamp};

/// `bongos_core`'s clock traits for the GPUI background executor, which core cannot name.
pub struct ExecutorClock(pub gpui::BackgroundExecutor);

impl ExecutorClock {
    pub fn new(executor: gpui::BackgroundExecutor) -> Self {
        Self(executor)
    }
}

impl Clock for ExecutorClock {
    fn now(&self) -> Timestamp {
        Timestamp::from_system_time(std::time::SystemTime::now())
    }

    fn monotonic(&self) -> Instant {
        self.0.now()
    }

    /// Blocks the calling thread. The registry never calls it; it only uses `timer`.
    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

impl AsyncClock for ExecutorClock {
    fn timer(&self, duration: Duration) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(self.0.timer(duration))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    #[gpui::test]
    async fn monotonic_and_timer_follow_the_fake_clock(cx: &mut TestAppContext) {
        let clock = ExecutorClock::new(cx.executor());

        let start = clock.monotonic();
        cx.executor().advance_clock(Duration::from_secs(2));
        assert_eq!(clock.monotonic() - start, Duration::from_secs(2));

        let done = Arc::new(AtomicBool::new(false));
        let timer = clock.timer(Duration::from_secs(5));
        let flag = done.clone();
        let task = cx.executor().spawn(async move {
            timer.await;
            flag.store(true, Ordering::SeqCst);
        });
        cx.executor().run_until_parked();
        assert!(!done.load(Ordering::SeqCst));

        cx.executor().advance_clock(Duration::from_secs(4));
        cx.executor().run_until_parked();
        assert!(!done.load(Ordering::SeqCst));

        cx.executor().advance_clock(Duration::from_secs(1));
        cx.executor().run_until_parked();
        assert!(done.load(Ordering::SeqCst));
        task.await;
    }
}
