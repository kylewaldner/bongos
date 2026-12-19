use std::cell::RefCell;
use std::collections::BTreeMap;

use bongos_forge::{CallOptions, FakeForge, RepoRef};

use crate::cancel::{
    CancelOutcome, CancelStore, cancel_through_forge, intervals_elapsed, lane_body_holds_task,
    offer_run_cancel, request_cancel, requested_at,
};

#[derive(Default)]
struct MemoryStore {
    records: RefCell<BTreeMap<String, String>>,
    creates: RefCell<u32>,
}

impl CancelStore for MemoryStore {
    fn read(&self, name: &str) -> Result<Option<String>, String> {
        Ok(self.records.borrow().get(name).cloned())
    }

    fn create(&self, name: &str, body: &str) -> Result<bool, String> {
        *self.creates.borrow_mut() += 1;
        let mut records = self.records.borrow_mut();
        if records.contains_key(name) {
            return Ok(false);
        }
        records.insert(name.to_string(), body.to_string());
        Ok(true)
    }
}

#[test]
fn a_cancel_writes_one_record_named_for_the_run() {
    let store = MemoryStore::default();
    let outcome = request_cancel(&store, "4242", 1000).unwrap();
    assert_eq!(outcome, CancelOutcome::Requested);
    let records = store.records.borrow();
    assert_eq!(records.len(), 1);
    let body = records.get("cancel-4242").expect("the record");
    assert_eq!(requested_at(body), Some(1000));
}

#[test]
fn a_second_cancel_of_the_same_run_does_nothing() {
    let store = MemoryStore::default();
    request_cancel(&store, "4242", 1000).unwrap();
    let before = store.records.borrow().clone();
    let outcome = request_cancel(&store, "4242", 5000).unwrap();
    assert_eq!(outcome, CancelOutcome::AlreadyRequested { at: Some(1000) });
    assert_eq!(*store.records.borrow(), before);
    assert_eq!(*store.creates.borrow(), 1, "no second write was tried");
    // Another run is its own record.
    request_cancel(&store, "4343", 5000).unwrap();
    assert_eq!(store.records.borrow().len(), 2);
}

#[test]
fn losing_the_race_to_another_writer_writes_nothing() {
    struct Racing(MemoryStore);
    impl CancelStore for Racing {
        fn read(&self, name: &str) -> Result<Option<String>, String> {
            // Absent at the first look, there at the second.
            let first = *self.0.creates.borrow() == 0;
            if first {
                return Ok(None);
            }
            self.0.read(name)
        }
        fn create(&self, name: &str, _: &str) -> Result<bool, String> {
            self.0
                .records
                .borrow_mut()
                .insert(name.to_string(), "at = 7\n".into());
            *self.0.creates.borrow_mut() += 1;
            Ok(false)
        }
    }
    let store = Racing(MemoryStore::default());
    let outcome = request_cancel(&store, "9", 1000).unwrap();
    assert_eq!(outcome, CancelOutcome::AlreadyRequested { at: Some(7) });
}

#[test]
fn run_cancel_is_offered_after_two_intervals_with_the_task_held() {
    // 300 second intervals.
    assert_eq!(intervals_elapsed(1000, 1299, 300), 0);
    assert_eq!(intervals_elapsed(1000, 1300, 300), 1);
    assert_eq!(intervals_elapsed(1000, 1600, 300), 2);
    assert_eq!(intervals_elapsed(1000, 500, 300), 0);
    assert!(!offer_run_cancel(0, true));
    assert!(!offer_run_cancel(1, true));
    assert!(offer_run_cancel(2, true));
    assert!(offer_run_cancel(9, true));
    // The job let go of its task: it stopped, nothing to offer.
    assert!(!offer_run_cancel(2, false));
    assert!(!offer_run_cancel(9, false));
}

#[test]
fn a_lane_body_holds_a_task_only_with_a_task_key() {
    assert!(lane_body_holds_task("task = \"t1\"\n"));
    assert!(!lane_body_holds_task("progress = 3\n"));
    assert!(!lane_body_holds_task("not toml ["));
}

#[test]
fn the_offer_calls_run_cancel_once() {
    let forge = FakeForge::new();
    forge.default_run_cancel(Ok(()));
    let repo = RepoRef::parse("owner/host").unwrap();
    let line = cancel_through_forge(&*forge, &CallOptions::default(), &repo, 4242);
    assert!(line.contains("cancelled"), "{line}");
    let calls = forge.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].method, "run_cancel");
}
