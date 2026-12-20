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

fn run(id: u64, name: &str, status: &str) -> bongos_forge::RunInfo {
    bongos_forge::RunInfo {
        id,
        status: status.into(),
        conclusion: None,
        attempt: 1,
        workflow: String::new(),
        url: format!("https://example.invalid/runs/{id}"),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: name.into(),
    }
}

fn live(id: u64, kind: &str) -> crate::cancel::LiveRun {
    crate::cancel::LiveRun {
        run_id: id,
        name: format!("bongos {kind}-1"),
        kind: kind.into(),
        cap: 2,
    }
}

#[test]
fn every_live_run_of_every_lane_workflow_is_listed() {
    use crate::cancel::live_runs;
    let forge = FakeForge::new();
    forge.push_runs_list(Ok(vec![
        run(9, "bongos build-1", "in_progress"),
        run(8, "bongos build-2", "queued"),
        run(7, "bongos build-1", "completed"),
    ]));
    forge.push_runs_list(Ok(vec![run(5, "bongos docs-1", "in_progress")]));
    let host = RepoRef::parse("owner/host").unwrap();
    let kinds = [("build".to_string(), 2), ("docs".to_string(), 1)];
    let found = live_runs(&*forge, &CallOptions::default(), &host, &kinds).unwrap();
    let ids: Vec<(u64, &str)> = found
        .iter()
        .map(|run| (run.run_id, run.kind.as_str()))
        .collect();
    assert_eq!(ids, [(9, "build"), (8, "build"), (5, "docs")]);
    let listed: Vec<String> = forge
        .calls()
        .iter()
        .filter(|call| call.method == "runs_list")
        .filter_map(|call| {
            call.args
                .iter()
                .find(|arg| arg.starts_with("bongos-lane-"))
                .cloned()
        })
        .collect();
    assert_eq!(listed, ["bongos-lane-build.yml", "bongos-lane-docs.yml"]);
}

#[test]
fn cancel_takes_the_selected_run_and_asks_among_several_live_ones() {
    use crate::cancel::{CancelChoice, choose_run};
    let runs = vec![live(9, "build"), live(8, "build"), live(5, "docs")];
    // The run selected in the Runs panel, even when it is not the first.
    assert_eq!(
        choose_run(runs.clone(), Some("5")),
        CancelChoice::Run(live(5, "docs"))
    );
    // Several live and none selected (or the selection is not a live lane run): a pick of all.
    assert_eq!(
        choose_run(runs.clone(), None),
        CancelChoice::Pick(runs.clone())
    );
    assert_eq!(
        choose_run(runs.clone(), Some("local-run-3")),
        CancelChoice::Pick(runs.clone())
    );
    assert_eq!(
        choose_run(runs.clone(), Some("4")),
        CancelChoice::Pick(runs)
    );
    // One live run is the target with no question.
    assert_eq!(
        choose_run(vec![live(9, "build")], None),
        CancelChoice::Run(live(9, "build"))
    );
    assert_eq!(choose_run(Vec::new(), Some("9")), CancelChoice::Nothing);
    assert_eq!(live(9, "build").label(), "run 9 (bongos build-1)");
}
