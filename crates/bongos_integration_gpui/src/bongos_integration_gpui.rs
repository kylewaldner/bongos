//! GPUI adapters for the integration crates, which stay free of GPUI themselves.

mod credential_slot;

pub use credential_slot::{ClientFactory, CredentialSlot, EnvReader, ReadErrorMode, SlotSpec};

use std::{
    future::Future,
    pin::Pin,
    time::{Duration, Instant},
};

use bongos_core::time::{AsyncClock, Clock, Timestamp};
use bongos_integration_core::IntegrationStatus;
use gpui::{App, AppContext as _, Context, Entity, Global};

struct GlobalStatuses(Entity<IntegrationStatuses>);

impl Global for GlobalStatuses {}

/// The latest status each integration published, one per name.
#[derive(Default)]
pub struct IntegrationStatuses {
    statuses: Vec<IntegrationStatus>,
}

impl IntegrationStatuses {
    /// Registers the global; a second call keeps the first.
    pub fn init(cx: &mut App) {
        if cx.has_global::<GlobalStatuses>() {
            return;
        }
        let entity = cx.new(|_| Self::default());
        cx.set_global(GlobalStatuses(entity));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<GlobalStatuses>().0.clone()
    }

    /// Replaces the status with the same name, or adds it, and notifies observers.
    pub fn publish(&mut self, status: IntegrationStatus, cx: &mut Context<Self>) {
        match self.statuses.iter_mut().find(|s| s.name == status.name) {
            Some(existing) => *existing = status,
            None => self.statuses.push(status),
        }
        cx.notify();
    }

    pub fn get(&self, name: &str) -> Option<&IntegrationStatus> {
        self.statuses.iter().find(|s| s.name == name)
    }

    pub fn all(&self) -> &[IntegrationStatus] {
        &self.statuses
    }
}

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

    fn status(name: &'static str, detail: &str) -> bongos_integration_core::IntegrationStatus {
        bongos_integration_core::IntegrationStatus {
            name,
            state: bongos_integration_core::LinkState::Ready,
            detail: Some(detail.to_string()),
            chips: Vec::new(),
            counters: Default::default(),
        }
    }

    #[gpui::test]
    fn statuses_publish_by_name_and_notify(cx: &mut TestAppContext) {
        cx.update(IntegrationStatuses::init);
        let statuses = cx.update(|cx| IntegrationStatuses::global(cx));
        let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let count = notified.clone();
        let _subscription = cx.update(|cx| {
            cx.observe(&statuses, move |_, _| {
                count.fetch_add(1, Ordering::SeqCst);
            })
        });

        statuses.update(cx, |s, cx| s.publish(status("linear", "one"), cx));
        statuses.update(cx, |s, cx| s.publish(status("notion", "two"), cx));
        statuses.update(cx, |s, cx| s.publish(status("linear", "three"), cx));

        assert_eq!(notified.load(Ordering::SeqCst), 3);
        statuses.read_with(cx, |s, _| {
            assert_eq!(s.all().len(), 2);
            assert_eq!(s.get("linear").unwrap().detail.as_deref(), Some("three"));
            assert_eq!(s.get("notion").unwrap().detail.as_deref(), Some("two"));
            assert!(s.get("slack").is_none());
        });
    }
}

#[cfg(test)]
mod credential_slot_tests;
