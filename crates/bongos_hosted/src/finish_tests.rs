//! Tests of the give-back over a fake engine, remote and provider. The fake remote keeps one task
//! record and the engine's lane ref, the code remote the pushed tasks, and every call is logged
//! in order, so the tests read what was written and when.

use bongos_hosted_model::healing::{Ending, Filed, StopFacts, StopSource};
use bongos_hosted_model::note::{EndClass, HostedNote, HostedRun, RunEnd, UsageReset, after};

use crate::dispatch::PauseRecord;
use crate::finish::{
    Caller, GaveBack, GiveBackError, GiveBackRequest, GiveBackSeams, Held, JobOutcome, Release,
    give_back, mark_end,
};

const TASK: &str = "t1";
const TREE: &str = "tree-a";
/// The give-back's time.
const NOW: u64 = 900;

pub(crate) fn run(id: &str, attempt: u32) -> HostedRun {
    HostedRun {
        run_id: id.to_string(),
        attempt,
        url: format!("https://example.invalid/runs/{id}"),
    }
}

/// The task's record on the remote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Record {
    /// The run that holds the claim; `None` once released.
    pub(crate) owner: Option<HostedRun>,
    pub(crate) note: Option<HostedNote>,
    pub(crate) halted: bool,
}

/// A fix queue that de-duplicates its stops on their signature, as the real sink's queue does.
#[derive(Default)]
pub(crate) struct FakeQueue {
    /// The signature of each item's stops, by item sequence (from 1).
    items: Vec<String>,
    /// How many stops each item holds.
    stops: Vec<u32>,
    fails: bool,
}

impl FakeQueue {
    fn file(&mut self, facts: &StopFacts) -> Result<Filed, String> {
        if self.fails {
            return Err("the fix queue cannot be reached".to_string());
        }
        let signature = facts.signature();
        let (seq, new) = match self.items.iter().position(|item| *item == signature) {
            Some(at) => {
                self.stops[at] += 1;
                (at + 1, false)
            }
            None => {
                self.items.push(signature);
                self.stops.push(1);
                (self.items.len(), true)
            }
        };
        Ok(Filed {
            id: format!("fixes#{seq}.{}", self.stops[seq - 1]),
            item: format!("fixes#{seq}"),
            new,
            person: facts.person_must_act(false).is_some(),
            stops: self.stops[seq - 1],
        })
    }
}

/// Also the seams of `job_tests`' host, whose end give-back runs [`give_back`] over it.
#[derive(Default)]
pub(crate) struct Fake {
    /// This job's run.
    this_run: Option<HostedRun>,
    pub(crate) record: Option<Record>,
    /// The tasks the lane's worktrees hold.
    local: Vec<String>,
    /// The task branches the code remote has, with the snapshot pushed before each.
    pushed: Vec<String>,
    pub(crate) pause: Option<u64>,
    /// The last pause record written.
    pub(crate) pause_written: Option<PauseRecord>,
    /// The provider's class of a run's end; `None` when it cannot be read.
    run_class: Option<EndClass>,
    succeeded: bool,
    /// Every call, in order.
    calls: Vec<String>,
    /// The writes to the remote (release, pause), in order.
    writes: Vec<String>,
    unreachable: bool,
    push_fails: bool,
    refresh_fails: bool,
    /// Whether `hosted/cancel-<this run>` exists on the remote.
    pub(crate) cancel_record: bool,
    delete_cancel_fails: bool,
    /// How many deletes of the cancel record lose to contention before one can win.
    contention_tries: u32,
    /// The facts of the lane's last run's stop.
    facts: Option<StopFacts>,
    /// The fix queue, while self-healing is on.
    queue: Option<FakeQueue>,
    /// What each filing answered, in order.
    filed: Vec<Filed>,
    release_fails: bool,
    /// The evidence of the lane's run, while self-healing is on: `Some` with whether its write
    /// fails. Off (`None`), the seam writes nothing and logs no call.
    pub(crate) evidence: Option<bool>,
    /// The evidence records written, in order (the run's task each was written for).
    pub(crate) evidence_written: Vec<String>,
    /// The changed-file records, while `queues.fix_scope` is on: `Some` with whether their write
    /// fails. Off (`None`), the seam writes nothing and logs no call.
    changed: Option<bool>,
    /// The changed-file records written, in order (the task each was written for).
    changed_written: Vec<String>,
    /// The lane releases its claim kept halted right after the give-back read it, before the
    /// give-back's own release (the lane's stop racing the job's end).
    lane_releases_after_read: bool,
    /// The leaf the lane works ahead of its parent, with the run that took its record; its record
    /// is cleared (`None`) by the release.
    ahead: Option<(String, HostedRun)>,
    /// The class set for the claim's release (the `ClaimNotes` seam), until a release uses it.
    class: Option<Release>,
    /// The `usage_ends` the last release that wrote a usage limit with no reset time left, as
    /// the real `ClaimNotes` keeps it for the lane.
    released_usage_ends: Option<u32>,
    /// The lane releases its claim with the class set for it right after the give-back read it,
    /// before the give-back's own release.
    lane_class_releases_after_read: bool,
}

impl Fake {
    /// The lane's own release of its claim as it comes to rest (the dispatcher's
    /// `release_every_claim`): one swap that writes the note of the class set for it, if the
    /// lane still holds the record, and forgets the class.
    fn lane_release(&mut self) {
        let class = self.class.take();
        let Some(record) = self.record.as_mut().filter(|record| record.owner.is_some()) else {
            return;
        };
        self.calls.push("lane releases".to_string());
        record.owner = None;
        record.note = match &class {
            Some(Release::Note(end)) => Some(after(record.note.as_ref(), *end, TREE)),
            _ => None,
        };
        let note = record.note.clone();
        self.note_written(class.as_ref(), note.as_ref());
    }

    /// Keeps the count a release with `class` that wrote `note` leaves for the give-back.
    fn note_written(&mut self, class: Option<&Release>, note: Option<&HostedNote>) {
        if let Some(Release::Note(end)) = class {
            self.released_usage_ends = note
                .filter(|_| end.class == EndClass::UsageLimit && end.reset == UsageReset::NotNamed)
                .map(|note| note.usage_ends);
        }
    }

    pub(crate) fn holding(this: HostedRun, holder: HostedRun) -> Self {
        Self {
            this_run: Some(this),
            record: Some(Record {
                owner: Some(holder),
                note: None,
                halted: false,
            }),
            local: vec![TASK.to_string()],
            ..Self::default()
        }
    }

    fn holder(&self) -> Option<&HostedRun> {
        self.record
            .as_ref()
            .and_then(|record| record.owner.as_ref())
    }
}

impl GiveBackSeams for Fake {
    fn local_tasks(&mut self) -> Vec<String> {
        self.calls.push("local tasks".to_string());
        self.local.clone()
    }

    fn held(&mut self) -> Result<Option<Held>, String> {
        self.calls.push("held".to_string());
        if self.unreachable {
            return Err("the remote cannot be reached".to_string());
        }
        let held = self.holder().cloned().map(|holder| Held {
            task: TASK.to_string(),
            this_run: Some(&holder) == self.this_run.as_ref(),
            run: Some(holder),
            succeeded: self.succeeded,
            usage_ends: self
                .record
                .as_ref()
                .and_then(|r| r.note.as_ref())
                .map_or(0, |n| n.usage_ends),
        });
        if self.lane_releases_after_read
            && let Some(record) = self.record.as_mut()
        {
            self.calls.push("lane releases kept halted".to_string());
            record.owner = None;
            record.halted = true;
            record.note = None;
        }
        if self.lane_class_releases_after_read {
            self.lane_release();
        }
        Ok(held)
    }

    fn released_usage_ends(&mut self) -> Option<u32> {
        self.released_usage_ends
    }

    fn held_ahead(&mut self) -> Result<Option<Held>, String> {
        let Some((leaf, run)) = self.ahead.clone() else {
            return Ok(None);
        };
        self.calls.push("held ahead".to_string());
        Ok(Some(Held {
            task: leaf,
            this_run: Some(&run) == self.this_run.as_ref(),
            run: Some(run),
            succeeded: false,
            usage_ends: 0,
        }))
    }

    fn release_ahead(&mut self, leaf: &str) -> Result<bool, String> {
        self.calls.push(format!("release ahead {leaf}"));
        self.writes.push(format!("release ahead {leaf}"));
        Ok(self.ahead.take().is_some())
    }

    fn push(&mut self, task: &str) -> Result<(), String> {
        if self.push_fails || self.unreachable {
            self.calls.push(format!("push {task} failed"));
            return Err("the code remote refused the push".to_string());
        }
        // A last snapshot, then the task branch.
        self.calls.push(format!("snapshot {task}"));
        self.calls.push(format!("push {task}"));
        if !self.pushed.iter().any(|pushed| pushed == task) {
            self.pushed.push(task.to_string());
        }
        Ok(())
    }

    fn push_evidence(&mut self, task: &str) -> Result<bool, String> {
        let Some(fails) = self.evidence else {
            return Ok(false);
        };
        if fails || self.unreachable {
            self.calls.push(format!("evidence {task} failed"));
            return Err("the state remote refused the evidence".to_string());
        }
        self.calls.push(format!("evidence {task}"));
        self.evidence_written.push(task.to_string());
        self.writes.push("evidence".to_string());
        Ok(true)
    }

    fn record_changed(&mut self, task: &str) -> Result<bool, String> {
        let Some(fails) = self.changed else {
            return Ok(false);
        };
        if fails {
            self.calls.push(format!("changed {task} failed"));
            return Err("git diff failed".to_string());
        }
        self.calls.push(format!("changed {task}"));
        self.changed_written.push(task.to_string());
        self.writes.push(format!("changed {task}"));
        Ok(true)
    }

    fn run_class(&mut self, run: &HostedRun) -> Option<EndClass> {
        self.calls.push(format!("run view {}", run.run_id));
        self.run_class
    }

    fn stop_facts(&mut self, task: &str) -> Option<StopFacts> {
        self.calls.push(format!("stop facts {task}"));
        self.facts.clone()
    }

    fn files_stops(&self) -> bool {
        self.queue.is_some()
    }

    fn file_stop(&mut self, facts: &StopFacts) -> Result<Filed, String> {
        self.calls.push("file stop".to_string());
        let queue = self.queue.as_mut().expect("filed only with a queue");
        let filed = queue.file(facts)?;
        self.filed.push(filed.clone());
        Ok(filed)
    }

    fn set_class(&mut self, task: &str, release: Release) {
        self.calls.push(format!("class {task} {release:?}"));
        self.class = Some(release);
    }

    fn release(&mut self, task: &str, release: Release) -> Result<bool, String> {
        if self.unreachable || self.release_fails {
            return Err("the remote cannot be reached".to_string());
        }
        // A release that ended forgets the class set for it, written or not.
        self.class = None;
        // One compare-and-swap: only a record this engine's lane still holds is written.
        let Some(record) = self.record.as_mut().filter(|record| record.owner.is_some()) else {
            return Ok(false);
        };
        self.calls.push(format!("release {task}"));
        record.owner = None;
        match release.clone() {
            Release::Note(end) => {
                record.note = Some(after(record.note.as_ref(), end, TREE));
                let note = record.note.clone();
                self.note_written(Some(&release), note.as_ref());
                self.writes.push(format!("task {task}"));
                return Ok(true);
            }
            Release::KeepHalted => record.halted = true,
            Release::HeldByFix { item } => {
                record.halted = true;
                let note = record.note.get_or_insert_with(|| HostedNote {
                    attempts: 0,
                    class: EndClass::RunnerLost,
                    tree: String::new(),
                    cancels: 0,
                    held_by: None,
                    ending: None,
                    limit_ends: 0,
                    usage_ends: 0,
                    give_backs: 0,
                });
                note.held_by = Some(item.clone());
                note.ending = Some(Ending::FixQueued { item });
            }
            Release::Plain => record.note = None,
        }
        self.writes.push(format!("task {task}"));
        Ok(true)
    }

    fn delete_cancel(&mut self) -> Result<bool, String> {
        if self.delete_cancel_fails || self.unreachable {
            self.calls.push("delete cancel failed".to_string());
            return Err("the remote cannot be reached".to_string());
        }
        if !self.cancel_record {
            return Ok(false);
        }
        if self.contention_tries > 0 {
            self.contention_tries -= 1;
            self.calls.push("delete cancel contended".to_string());
            return Err(
                "state contention: another bongos kept changing the shared state, gave up after 1 tries"
                    .to_string(),
            );
        }
        self.calls.push("delete cancel".to_string());
        self.cancel_record = false;
        self.writes.push("cancel".to_string());
        Ok(true)
    }

    fn write_pause(&mut self, pause: PauseRecord) -> Result<bool, String> {
        let until = pause.until;
        if self.pause.is_some_and(|pause| pause >= until) {
            return Ok(false);
        }
        self.calls.push(format!("pause {until}"));
        self.pause = Some(until);
        self.pause_written = Some(pause);
        self.writes.push("pause".to_string());
        Ok(true)
    }

    fn refresh(&mut self) -> Result<(), String> {
        self.calls.push("refresh".to_string());
        if self.refresh_fails {
            Err("refresh refused".to_string())
        } else {
            Ok(())
        }
    }

    fn dispatch_dispatcher(&mut self) -> Result<(), String> {
        self.calls.push("dispatch".to_string());
        Ok(())
    }

    fn halted_unheld(&mut self, task: &str) -> Result<bool, String> {
        self.calls.push(format!("halted unheld {task}"));
        Ok(self.record.as_ref().is_some_and(|record| {
            record.owner.is_none()
                && record.halted
                && record
                    .note
                    .as_ref()
                    .is_none_or(|note| note.held_by.is_none())
        }))
    }

    fn hold(&mut self, task: &str, item: &str) -> Result<bool, String> {
        let Some(record) = self
            .record
            .as_mut()
            .filter(|record| record.owner.is_none() && record.halted)
        else {
            return Ok(false);
        };
        self.calls.push(format!("hold {task} {item}"));
        let note = record.note.get_or_insert_with(|| HostedNote {
            attempts: 0,
            class: EndClass::RunnerLost,
            tree: String::new(),
            cancels: 0,
            held_by: None,
            ending: None,
            limit_ends: 0,
            usage_ends: 0,
            give_backs: 0,
        });
        note.held_by = Some(item.to_string());
        note.ending = Some(Ending::FixQueued {
            item: item.to_string(),
        });
        self.writes.push(format!("task {task}"));
        Ok(true)
    }
}

fn request(caller: Caller, outcome: JobOutcome) -> GiveBackRequest {
    GiveBackRequest {
        caller,
        outcome,
        pause_until: None,
        now: NOW,
        no_reset_pause_minutes: 30,
        max_pause_minutes: 360,
    }
}

fn ended(class: EndClass) -> JobOutcome {
    JobOutcome::Ended(class)
}

fn index(fake: &Fake, call: &str) -> usize {
    fake.calls
        .iter()
        .position(|made| made == call)
        .unwrap_or_else(|| panic!("no call {call}: {:?}", fake.calls))
}

#[test]
fn finish_after_a_clean_job_nothing_new_is_written() {
    // The dispatcher released the claim at the lane's clean end: nothing is held.
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    if let Some(record) = fake.record.as_mut() {
        record.owner = None;
    }
    fake.local.clear();
    let before = fake.record.clone();
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::AtRest)).unwrap();
    assert_eq!(done, GaveBack::default());
    assert!(fake.writes.is_empty(), "{:?}", fake.writes);
    assert_eq!(fake.record, before);
    assert!(!fake.calls.contains(&"dispatch".to_string()));
}

#[test]
fn finish_with_no_claim_and_no_worktree_does_nothing() {
    let mut fake = Fake::default();
    for caller in [Caller::Start, Caller::End, Caller::Finish] {
        let done = give_back(&mut fake, &request(caller, ended(EndClass::RunnerLost))).unwrap();
        assert_eq!(done, GaveBack::default(), "{caller:?}");
    }
    assert!(fake.writes.is_empty());
    assert!(fake.pushed.is_empty());
    assert!(
        fake.calls
            .iter()
            .all(|call| call == "held" || call == "local tasks"),
        "{:?}",
        fake.calls
    );
}

#[test]
fn finish_a_timed_out_job_is_released_with_job_time_limit_and_its_branch_pushed() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let done = give_back(
        &mut fake,
        &request(Caller::End, ended(EndClass::JobTimeLimit)),
    )
    .unwrap();
    let record = fake.record.clone().unwrap();
    assert_eq!(record.owner, None);
    let end = RunEnd {
        class: EndClass::JobTimeLimit,
        usage_limit: false,
        cancel_recorded: false,
        reset: UsageReset::Named,
    };
    assert_eq!(record.note, Some(after(None, end, TREE)));
    assert_eq!(record.note.as_ref().map(|note| note.attempts), Some(1));
    assert!(!record.halted);
    assert_eq!(fake.pushed, [TASK]);
    assert_eq!(done.released, Some((TASK.to_string(), Release::Note(end))));
    assert!(done.refreshed && done.dispatched);
}

#[test]
fn finish_a_halted_or_deferred_job_keeps_the_task_halted() {
    for outcome in [JobOutcome::Halted, JobOutcome::Deferred] {
        let mut fake = Fake::holding(run("7", 1), run("7", 1));
        give_back(&mut fake, &request(Caller::End, outcome)).unwrap();
        let record = fake.record.clone().unwrap();
        assert_eq!(record.owner, None, "{outcome:?}");
        assert!(record.halted, "{outcome:?}");
    }
}

#[test]
fn finish_a_succeeded_task_clears_the_note() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.succeeded = true;
    fake.record.as_mut().unwrap().note = Some(after(
        None,
        RunEnd {
            class: EndClass::RunnerLost,
            usage_limit: false,
            cancel_recorded: false,
            reset: UsageReset::Named,
        },
        TREE,
    ));
    give_back(
        &mut fake,
        &request(Caller::End, ended(EndClass::JobTimeLimit)),
    )
    .unwrap();
    assert_eq!(fake.record.unwrap().note, None);
}

#[test]
fn finish_a_fan_waited_end_does_not_count() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.record.as_mut().unwrap().note = Some(after(
        None,
        RunEnd {
            class: EndClass::RunnerLost,
            usage_limit: false,
            cancel_recorded: false,
            reset: UsageReset::Named,
        },
        TREE,
    ));
    let done = give_back(&mut fake, &request(Caller::End, ended(EndClass::FanWaited))).unwrap();
    let end = RunEnd {
        class: EndClass::FanWaited,
        usage_limit: true,
        cancel_recorded: false,
        reset: UsageReset::Named,
    };
    assert_eq!(done.released, Some((TASK.to_string(), Release::Note(end))));
    let note = fake.record.unwrap().note.unwrap();
    assert_eq!(note.class, EndClass::FanWaited);
    assert_eq!(note.attempts, 1, "a fan that waited is not a try");
}

#[test]
fn finish_the_fan_waited_word_round_trips() {
    let word = crate::finish::class_word(EndClass::FanWaited);
    assert_eq!(word, "fan-waited");
    assert_eq!(crate::finish::parse_class(word), Some(EndClass::FanWaited));
}

// A lane that works the leaf c1 ahead of its parent holds no task record: its end pushes the leaf's
// branch (with the parent's merged tip) and only then releases the work-ahead record.
#[test]
fn finish_pushes_a_worked_ahead_leafs_branch_before_releasing_its_record() {
    let mut fake = Fake {
        this_run: Some(run("7", 1)),
        ahead: Some(("c1".to_string(), run("7", 1))),
        ..Fake::default()
    };

    let done = give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap();

    assert_eq!(done.pushed, ["c1"]);
    assert_eq!(done.released_ahead.as_deref(), Some("c1"));
    assert!(done.released.is_none(), "no task claim is released");
    assert_eq!(fake.pushed, ["c1"]);
    assert!(index(&fake, "push c1") < index(&fake, "release ahead c1"));
    assert!(fake.ahead.is_none());
}

// A failed push keeps the work-ahead record held, as it keeps a task claim.
#[test]
fn finish_a_failed_push_of_a_worked_ahead_leaf_keeps_its_record() {
    let mut fake = Fake {
        this_run: Some(run("7", 1)),
        ahead: Some(("c1".to_string(), run("7", 1))),
        push_fails: true,
        ..Fake::default()
    };

    let error = give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled)));

    assert!(
        matches!(error, Err(GiveBackError::Push { .. })),
        "{error:?}"
    );
    assert!(fake.ahead.is_some());
    assert!(fake.writes.is_empty());
}

// A job's start gives back only another run's work-ahead record; its own run's stays.
#[test]
fn finish_a_start_keeps_a_work_ahead_record_of_its_own_run() {
    let mut fake = Fake {
        this_run: Some(run("7", 1)),
        ahead: Some(("c1".to_string(), run("7", 1))),
        ..Fake::default()
    };
    give_back(
        &mut fake,
        &request(Caller::Start, JobOutcome::Ended(EndClass::RunnerLost)),
    )
    .unwrap();
    assert!(fake.ahead.is_some());

    fake.this_run = Some(run("8", 1));
    let done = give_back(
        &mut fake,
        &request(Caller::Start, JobOutcome::Ended(EndClass::RunnerLost)),
    )
    .unwrap();
    assert_eq!(done.pushed, ["c1"]);
    assert!(fake.ahead.is_none());
}

#[test]
fn finish_a_usage_limit_writes_the_pause_and_does_not_count() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let request = GiveBackRequest {
        pause_until: Some(1_000),
        ..request(Caller::End, ended(EndClass::UsageLimit))
    };
    let done = give_back(&mut fake, &request).unwrap();
    assert_eq!(fake.pause, Some(1_000));
    assert_eq!(done.paused, Some(1_000));
    assert_eq!(
        fake.pause_written,
        Some(PauseRecord {
            until: 1_000,
            reason: Some("usage limit reached by run 7 of task t1".to_string()),
            since: Some(NOW),
        })
    );
    let note = fake.record.unwrap().note.unwrap();
    assert_eq!(note.class, EndClass::UsageLimit);
    assert_eq!(note.attempts, 0, "a usage limit is not a try");
    // Pushed, released, then paused, then the refresh and the dispatch.
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    give_back(&mut fake, &request).unwrap();
    let order: Vec<usize> = ["push t1", "release t1", "pause 1000", "refresh", "dispatch"]
        .iter()
        .map(|call| index(&fake, call))
        .collect();
    assert!(
        order.windows(2).all(|pair| pair[0] < pair[1]),
        "{:?}",
        fake.calls
    );
}

#[test]
fn finish_a_usage_limit_with_no_reset_time_writes_a_default_pause_and_counts_the_end() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let done = give_back(
        &mut fake,
        &request(Caller::End, ended(EndClass::UsageLimit)),
    )
    .unwrap();
    let until = NOW + 30 * 60;
    assert_eq!(fake.pause, Some(until));
    assert_eq!(done.paused, Some(until));
    assert_eq!(
        fake.pause_written,
        Some(PauseRecord {
            until,
            reason: Some(
                "usage limit reached by run 7 of task t1; no reset time: default pause of 30 minutes"
                    .to_string()
            ),
            since: Some(NOW),
        })
    );
    let note = fake.record.unwrap().note.unwrap();
    assert_eq!(note.class, EndClass::UsageLimit);
    assert_eq!((note.attempts, note.usage_ends), (0, 1));
}

#[test]
fn finish_repeated_usage_limits_with_no_reset_time_grow_the_pause_and_end_in_a_halt() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let mut minutes = Vec::new();
    for _ in 0..3 {
        fake.record.as_mut().unwrap().owner = Some(run("7", 1));
        fake.pause = None;
        give_back(
            &mut fake,
            &request(Caller::End, ended(EndClass::UsageLimit)),
        )
        .unwrap();
        minutes.push((fake.pause.unwrap() - NOW) / 60);
    }
    assert_eq!(minutes, [30, 60, 120]);
    let note = fake.record.unwrap().note.unwrap();
    assert_eq!(note.usage_ends, 3);
    assert!(bongos_hosted_model::note::reached(&note, 3, 6, 3));
}

#[test]
fn finish_a_no_reset_usage_limit_the_lane_released_counts_once_grows_the_pause_and_halts() {
    // The job's own order: its end sets the class (mark-end), the lane's release as it comes to
    // rest writes the class's note, and the job's end give-back then finds no claim held.
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let mut minutes = Vec::new();
    for end in 1..=3 {
        fake.record.as_mut().unwrap().owner = Some(run("7", 1));
        fake.pause = None;
        mark_end(&mut fake, EndClass::UsageLimit, None).unwrap();
        fake.lane_release();
        let done = give_back(
            &mut fake,
            &request(Caller::End, ended(EndClass::UsageLimit)),
        )
        .unwrap();
        assert_eq!(done.released, None, "the lane released the claim");
        let note = fake.record.as_ref().unwrap().note.clone().unwrap();
        assert_eq!(
            (note.attempts, note.usage_ends),
            (0, end),
            "after end {end}"
        );
        assert_eq!(
            bongos_hosted_model::note::reached(&note, 3, 6, 3),
            end == 3,
            "after end {end}"
        );
        minutes.push((fake.pause.unwrap() - NOW) / 60);
    }
    assert_eq!(minutes, [30, 60, 120]);
}

#[test]
fn finish_a_no_reset_usage_limit_the_lane_releases_after_the_read_counts_once() {
    // The lane's release lands between the give-back's read of the claim and its own release:
    // the end is counted by the lane's release alone, and the pause is of the count read.
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let mut minutes = Vec::new();
    for end in 1..=2 {
        fake.record.as_mut().unwrap().owner = Some(run("7", 1));
        fake.pause = None;
        mark_end(&mut fake, EndClass::UsageLimit, None).unwrap();
        fake.lane_class_releases_after_read = true;
        let done = give_back(
            &mut fake,
            &request(Caller::End, ended(EndClass::UsageLimit)),
        )
        .unwrap();
        fake.lane_class_releases_after_read = false;
        assert_eq!(done.released, None, "the lane released the claim");
        let note = fake.record.as_ref().unwrap().note.clone().unwrap();
        assert_eq!(note.usage_ends, end, "after end {end}");
        minutes.push((fake.pause.unwrap() - NOW) / 60);
    }
    assert_eq!(minutes, [30, 60]);
}

#[test]
fn finish_mark_end_with_a_reset_time_clears_the_count_at_the_lane_release() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    mark_end(&mut fake, EndClass::UsageLimit, None).unwrap();
    fake.lane_release();
    assert_eq!(
        fake.record
            .as_ref()
            .unwrap()
            .note
            .as_ref()
            .unwrap()
            .usage_ends,
        1
    );
    fake.record.as_mut().unwrap().owner = Some(run("7", 1));
    mark_end(&mut fake, EndClass::UsageLimit, Some(1_000)).unwrap();
    fake.lane_release();
    assert_eq!(
        fake.record
            .as_ref()
            .unwrap()
            .note
            .as_ref()
            .unwrap()
            .usage_ends,
        0
    );
    assert_eq!(fake.released_usage_ends, None);
}

#[test]
fn finish_a_start_that_gives_back_a_dead_usage_limit_keeps_the_count() {
    let mut fake = Fake::holding(run("8", 1), run("7", 1));
    let end = RunEnd {
        class: EndClass::UsageLimit,
        usage_limit: true,
        cancel_recorded: false,
        reset: UsageReset::NotNamed,
    };
    fake.record.as_mut().unwrap().note = Some(after(None, end, TREE));
    fake.run_class = Some(EndClass::UsageLimit);
    give_back(&mut fake, &request(Caller::Start, JobOutcome::AtRest)).unwrap();
    let note = fake.record.unwrap().note.unwrap();
    assert_eq!((note.attempts, note.usage_ends), (0, 1));
}

#[test]
fn finish_a_no_reset_pause_never_passes_the_longest_pause() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let end = RunEnd {
        class: EndClass::UsageLimit,
        usage_limit: true,
        cancel_recorded: false,
        reset: UsageReset::NotNamed,
    };
    let mut note = after(None, end, TREE);
    for _ in 0..9 {
        note = after(Some(&note), end, TREE);
    }
    fake.record.as_mut().unwrap().note = Some(note);
    give_back(
        &mut fake,
        &request(Caller::End, ended(EndClass::UsageLimit)),
    )
    .unwrap();
    assert_eq!(fake.pause, Some(NOW + 360 * 60));
}

#[test]
fn finish_a_later_pause_is_kept() {
    let mut fake = Fake::default();
    fake.pause = Some(5_000);
    let request = GiveBackRequest {
        pause_until: Some(1_000),
        ..request(Caller::Finish, ended(EndClass::UsageLimit))
    };
    let done = give_back(&mut fake, &request).unwrap();
    assert_eq!(fake.pause, Some(5_000));
    assert_eq!(done.paused, None);
    assert!(fake.writes.is_empty());
}

#[test]
fn finish_a_start_gives_back_another_runs_claim_with_the_class_of_that_run() {
    // The earlier run timed out at the provider.
    let mut fake = Fake::holding(run("8", 1), run("7", 1));
    fake.local.clear();
    fake.run_class = Some(EndClass::JobTimeLimit);
    give_back(&mut fake, &request(Caller::Start, JobOutcome::AtRest)).unwrap();
    assert!(fake.calls.contains(&"run view 7".to_string()));
    let record = fake.record.clone().unwrap();
    assert_eq!(record.owner, None, "given back before the job picks");
    assert_eq!(record.note.unwrap().class, EndClass::JobTimeLimit);

    // An earlier attempt of the same run is another run too; its end cannot be read.
    let mut fake = Fake::holding(run("7", 2), run("7", 1));
    fake.run_class = None;
    give_back(&mut fake, &request(Caller::Start, JobOutcome::AtRest)).unwrap();
    assert_eq!(
        fake.record.unwrap().note.unwrap().class,
        EndClass::RunnerLost
    );
}

#[test]
fn finish_a_start_keeps_a_claim_of_its_own_run() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let before = fake.record.clone();
    let done = give_back(&mut fake, &request(Caller::Start, JobOutcome::AtRest)).unwrap();
    assert_eq!(done, GaveBack::default());
    assert_eq!(fake.record, before);
    assert!(fake.writes.is_empty());
}

#[test]
fn finish_pushes_a_last_snapshot_before_the_task_branch_and_both_before_the_release() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    give_back(
        &mut fake,
        &request(Caller::Finish, ended(EndClass::RunnerLost)),
    )
    .unwrap();
    assert!(index(&fake, "snapshot t1") < index(&fake, "push t1"));
    assert!(index(&fake, "push t1") < index(&fake, "release t1"));
}

#[test]
fn finish_run_twice_the_second_changes_nothing() {
    for caller in [Caller::End, Caller::Finish] {
        let mut fake = Fake::holding(run("7", 1), run("7", 1));
        let request = GiveBackRequest {
            pause_until: Some(1_000),
            ..request(caller, ended(EndClass::UsageLimit))
        };
        give_back(&mut fake, &request).unwrap();
        let (record, pause, pushed, writes) = (
            fake.record.clone(),
            fake.pause,
            fake.pushed.clone(),
            fake.writes.len(),
        );
        let second = give_back(&mut fake, &request).unwrap();
        assert_eq!(fake.record, record, "{caller:?}");
        assert_eq!(fake.pause, pause);
        assert_eq!(fake.pushed, pushed);
        assert_eq!(fake.writes.len(), writes, "{:?}", fake.writes);
        assert_eq!(second.released, None);
        assert!(!second.dispatched);
    }
}

#[test]
fn finish_with_the_remote_unreachable_fails_and_leaves_the_claim() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.unreachable = true;
    let error = give_back(
        &mut fake,
        &request(Caller::Finish, ended(EndClass::RunnerLost)),
    );
    assert!(error.is_err());
    assert_eq!(fake.record.unwrap().owner, Some(run("7", 1)));
    assert!(fake.writes.is_empty());
}

#[test]
fn finish_a_failed_push_leaves_the_claim_held() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.push_fails = true;
    let error = give_back(
        &mut fake,
        &request(Caller::End, ended(EndClass::JobTimeLimit)),
    );
    assert!(
        matches!(error, Err(GiveBackError::Push { .. })),
        "{error:?}"
    );
    assert_eq!(fake.record.clone().unwrap().owner, Some(run("7", 1)));
    assert!(!fake.calls.iter().any(|call| call.starts_with("release")));
    // The slot's next job gives it back once the push goes through.
    fake.push_fails = false;
    fake.this_run = Some(run("8", 1));
    give_back(&mut fake, &request(Caller::Start, JobOutcome::AtRest)).unwrap();
    assert_eq!(fake.record.unwrap().owner, None);
}

#[test]
fn finish_with_no_host_running_still_pushes_and_releases() {
    // `github finish` after the job's host stopped: the lane's worktrees are not known to a host
    // (no local task), and the claim is still on the remote.
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.local.clear();
    give_back(
        &mut fake,
        &request(Caller::Finish, ended(EndClass::RunnerLost)),
    )
    .unwrap();
    assert_eq!(fake.pushed, [TASK]);
    assert_eq!(fake.record.unwrap().owner, None);
}

#[test]
fn finish_a_failed_refresh_is_reported_not_a_failure() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.refresh_fails = true;
    let done = give_back(
        &mut fake,
        &request(Caller::End, ended(EndClass::RunnerLost)),
    )
    .unwrap();
    assert!(!done.refreshed);
    assert!(done.dispatched);
    assert_eq!(done.notes.len(), 1, "{:?}", done.notes);
}

#[test]
fn finish_the_three_callers_set_the_class_then_release_once() {
    for caller in [Caller::Start, Caller::End, Caller::Finish] {
        let mut fake = Fake::holding(run("8", 1), run("7", 1));
        give_back(&mut fake, &request(caller, ended(EndClass::RunnerLost))).unwrap();
        let releases = fake
            .calls
            .iter()
            .filter(|call| call.starts_with("release"))
            .count();
        assert_eq!(releases, 1, "{caller:?}: {:?}", fake.calls);
        let class = fake
            .calls
            .iter()
            .position(|call| call.starts_with("class t1"))
            .unwrap();
        assert!(class < index(&fake, "release t1"), "{caller:?}");
    }
}

#[test]
fn finish_mark_end_sets_the_class_and_releases_nothing() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let task = mark_end(&mut fake, EndClass::JobTimeLimit, None).unwrap();
    assert_eq!(task.as_deref(), Some(TASK));
    assert!(
        fake.calls
            .iter()
            .any(|call| call.starts_with("class t1 Note"))
    );
    assert!(fake.writes.is_empty());
    assert_eq!(
        mark_end(&mut Fake::default(), EndClass::JobTimeLimit, None),
        Ok(None)
    );
}

#[test]
fn a_give_back_for_a_cancel_releases_with_the_note_and_deletes_the_record_it_honored() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.cancel_record = true;
    let done = give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap();
    assert!(done.cancel_deleted, "{done:?}");
    assert!(!fake.cancel_record);
    // The first cancel since the tree last changed does not count; the claim is released.
    let record = fake.record.as_ref().unwrap();
    assert_eq!(record.owner, None);
    let note = record.note.as_ref().unwrap();
    assert_eq!(
        (note.class, note.attempts, note.cancels),
        (EndClass::Cancelled, 0, 1)
    );
    // The record goes after the claim, never before it.
    assert!(index(&fake, "release t1") < index(&fake, "delete cancel"));
    assert!(done.text().contains("deleted the cancel record"));
}

#[test]
fn a_second_cancel_on_the_same_tree_counts() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.record.as_mut().unwrap().note = Some(after(
        None,
        RunEnd {
            class: EndClass::Cancelled,
            usage_limit: false,
            cancel_recorded: true,
            reset: UsageReset::Named,
        },
        TREE,
    ));
    fake.cancel_record = true;
    give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap();
    let note = fake.record.as_ref().unwrap().note.clone().unwrap();
    assert_eq!((note.attempts, note.cancels), (1, 2));
}

#[test]
fn a_cancel_record_is_left_when_the_release_failed_and_never_deleted_by_another_class() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.cancel_record = true;
    fake.unreachable = true;
    give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap_err();
    assert!(fake.cancel_record, "the claim stays, so does the record");

    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.cancel_record = true;
    let done = give_back(
        &mut fake,
        &request(Caller::End, ended(EndClass::JobTimeLimit)),
    )
    .unwrap();
    assert!(!done.cancel_deleted);
    assert!(fake.cancel_record);
    // A start's give-back of an earlier run's claim never deletes the record of this run.
    let mut fake = Fake::holding(run("8", 1), run("7", 1));
    fake.cancel_record = true;
    give_back(&mut fake, &request(Caller::Start, JobOutcome::AtRest)).unwrap();
    assert!(fake.cancel_record);
}

#[test]
fn a_cancel_record_that_cannot_be_deleted_is_reported_and_the_give_back_still_succeeds() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.cancel_record = true;
    fake.delete_cancel_fails = true;
    let done = give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap();
    assert!(!done.cancel_deleted);
    assert!(done.released.is_some());
    assert!(done.notes.iter().any(|note| note.contains("cancel record")));
}

#[test]
fn a_cancel_record_delete_that_loses_to_contention_is_tried_again() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.cancel_record = true;
    fake.contention_tries = 3;
    let done = give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap();
    assert!(done.cancel_deleted, "{done:?}");
    assert!(!fake.cancel_record);
    assert!(done.notes.is_empty(), "{:?}", done.notes);
    assert_eq!(fake.writes.iter().filter(|w| *w == "cancel").count(), 1);
}

#[test]
fn a_cancel_record_delete_that_keeps_losing_is_reported_and_the_release_still_counts() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.cancel_record = true;
    fake.contention_tries = 100;
    let done = give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap();
    assert!(!done.cancel_deleted);
    assert!(fake.cancel_record, "the record stays");
    assert!(done.released.is_some());
    assert_eq!(
        done.notes
            .iter()
            .filter(|note| note.contains("the cancel record was not deleted"))
            .count(),
        1,
        "{:?}",
        done.notes
    );
    assert_eq!(
        fake.calls
            .iter()
            .filter(|call| *call == "delete cancel contended")
            .count(),
        crate::finish::DELETE_CANCEL_ATTEMPTS as usize
    );
}

#[test]
fn a_cancel_give_back_run_twice_changes_nothing_the_second_time() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.cancel_record = true;
    give_back(&mut fake, &request(Caller::End, ended(EndClass::Cancelled))).unwrap();
    let writes = fake.writes.len();
    let again = give_back(
        &mut fake,
        &request(Caller::Finish, ended(EndClass::Cancelled)),
    )
    .unwrap();
    assert_eq!(fake.writes.len(), writes);
    assert!(!again.cancel_deleted && again.released.is_none());
}

fn halt_facts() -> StopFacts {
    StopFacts {
        run: Some("7".to_string()),
        workflow: Some("lane".to_string()),
        task: Some(TASK.to_string()),
        reason: "tests failed".to_string(),
        class: "task".to_string(),
        source: StopSource::Halt,
        evidence: Some("hosted/evidence-7".to_string()),
        extra: bongos_hosted_model::healing::StopExtra::default(),
    }
}

/// A job holding its claim, with self-healing on and `facts` as its last run's stop.
fn healing(facts: StopFacts) -> Fake {
    Fake {
        facts: Some(facts),
        queue: Some(FakeQueue::default()),
        ..Fake::holding(run("7", 1), run("7", 1))
    }
}

fn filings(fake: &Fake) -> usize {
    fake.calls
        .iter()
        .filter(|call| *call == "file stop")
        .count()
}

#[test]
fn healing_a_halted_jobs_claim_is_kept_held_by_the_filed_item() {
    let mut fake = healing(halt_facts());
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    let item = "fixes#1".to_string();
    assert_eq!(
        done.released,
        Some((TASK.to_string(), Release::HeldByFix { item: item.clone() }))
    );
    let record = fake.record.clone().unwrap();
    assert_eq!(record.owner, None);
    assert!(record.halted);
    let note = record.note.unwrap();
    assert_eq!(note.held_by, Some(item.clone()));
    assert_eq!(note.ending, Some(Ending::FixQueued { item }));
    // Filed after the push, set and released after the filing.
    assert!(index(&fake, "push t1") < index(&fake, "file stop"));
    assert!(index(&fake, "file stop") < index(&fake, "release t1"));
    assert!(
        done.text().contains("fix queued: fixes#1"),
        "{}",
        done.text()
    );
    assert!(done.notes.is_empty(), "{:?}", done.notes);
}

#[test]
fn healing_a_deferred_third_fix_round_job_files_a_fix_item() {
    let facts = StopFacts {
        source: StopSource::Deferred {
            stop_item: Some("fix-rounds".to_string()),
        },
        reason: "blocked".to_string(),
        ..halt_facts()
    };
    let mut fake = healing(facts.clone());
    let done = give_back(&mut fake, &request(Caller::Finish, JobOutcome::Deferred)).unwrap();
    assert_eq!(
        done.released,
        Some((
            TASK.to_string(),
            Release::HeldByFix {
                item: "fixes#1".to_string()
            }
        ))
    );
    assert_eq!(fake.filed.len(), 1);
    assert!(!fake.filed[0].person, "fix rounds are a plain task failure");
    assert_eq!(fake.queue.unwrap().items, [facts.signature()]);
}

#[test]
fn healing_a_person_only_stop_files_a_marked_item_and_still_holds_the_claim() {
    let facts = StopFacts {
        reason: "missing_secret".to_string(),
        ..halt_facts()
    };
    let mut fake = healing(facts);
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert!(fake.filed[0].person);
    assert_eq!(
        done.released,
        Some((
            TASK.to_string(),
            Release::HeldByFix {
                item: "fixes#1".to_string()
            }
        ))
    );
    let note = fake.record.unwrap().note.unwrap();
    assert_eq!(note.held_by.as_deref(), Some("fixes#1"));
}

#[test]
fn healing_a_sink_error_keeps_todays_halted_claim_and_is_reported() {
    let mut fake = healing(halt_facts());
    fake.queue.as_mut().unwrap().fails = true;
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    let record = fake.record.unwrap();
    assert!(record.halted);
    assert_eq!(record.note, None);
    assert!(
        done.notes
            .iter()
            .any(|note| note.contains("not filed") && note.contains("cannot be reached")),
        "{:?}",
        done.notes
    );
}

#[test]
fn healing_off_files_nothing_and_every_path_is_as_before() {
    // Facts known, no queue: off.
    for outcome in [JobOutcome::Halted, JobOutcome::Deferred] {
        let mut fake = Fake {
            facts: Some(halt_facts()),
            ..Fake::holding(run("7", 1), run("7", 1))
        };
        let done = give_back(&mut fake, &request(Caller::End, outcome)).unwrap();
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
        assert_eq!(filings(&fake), 0);
        // The facts are read for the project's triggers; with none declared nothing is said.
        assert!(done.notes.is_empty());
    }
    // With self-healing on, the other ends never file.
    for (caller, outcome) in [
        (Caller::End, JobOutcome::AtRest),
        (Caller::End, ended(EndClass::JobTimeLimit)),
        (Caller::Finish, ended(EndClass::RunnerLost)),
    ] {
        let mut fake = healing(halt_facts());
        let done = give_back(&mut fake, &request(caller, outcome)).unwrap();
        assert!(
            !matches!(done.released, Some((_, Release::HeldByFix { .. }))),
            "{outcome:?}"
        );
        assert_eq!(filings(&fake), 0, "{outcome:?}");
    }
    let mut fake = healing(halt_facts());
    fake.this_run = Some(run("8", 1));
    give_back(&mut fake, &request(Caller::Start, JobOutcome::Halted)).unwrap();
    assert_eq!(filings(&fake), 0, "a start never files");
    // An automatic end has no facts: kept halted, nothing filed.
    let mut fake = healing(halt_facts());
    fake.facts = None;
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    assert_eq!(filings(&fake), 0);
}

#[test]
fn healing_files_nothing_with_no_claim_or_a_failed_push() {
    let mut fake = healing(halt_facts());
    fake.record.as_mut().unwrap().owner = None;
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert_eq!(done.released, None);
    assert_eq!(filings(&fake), 0);

    let mut fake = healing(halt_facts());
    fake.push_fails = true;
    let error = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted));
    assert!(
        matches!(error, Err(GiveBackError::Push { .. })),
        "{error:?}"
    );
    assert_eq!(filings(&fake), 0);
    assert!(fake.writes.is_empty());
    assert_eq!(fake.record.unwrap().owner, Some(run("7", 1)));
}

#[test]
fn healing_a_task_the_lane_already_kept_halted_is_held_by_the_filed_item() {
    // The lane halted and released its claim kept halted before the give-back read it.
    let mut fake = healing(halt_facts());
    {
        let record = fake.record.as_mut().unwrap();
        record.owner = None;
        record.halted = true;
    }
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    let item = "fixes#1".to_string();
    assert_eq!(
        done.released,
        Some((TASK.to_string(), Release::HeldByFix { item: item.clone() }))
    );
    assert_eq!(filings(&fake), 1);
    let note = fake.record.clone().unwrap().note.unwrap();
    assert_eq!(note.held_by, Some(item.clone()));
    assert_eq!(note.ending, Some(Ending::FixQueued { item }));
    assert!(index(&fake, "file stop") < index(&fake, "hold t1 fixes#1"));
    assert!(done.refreshed && done.dispatched);
    // A second give-back finds the task held already: nothing more is filed or written.
    let writes = fake.writes.len();
    let again = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert_eq!(again.released, None);
    assert_eq!(filings(&fake), 1);
    assert_eq!(fake.writes.len(), writes);
}

#[test]
fn healing_a_task_the_lane_released_after_the_read_is_held_by_the_filed_item() {
    // The give-back read the claim held, then the lane's own stop released it kept halted: the
    // give-back's release finds nothing to write, and the filed item holds the record instead.
    let mut fake = Fake {
        lane_releases_after_read: true,
        ..healing(halt_facts())
    };
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    let item = "fixes#1".to_string();
    assert_eq!(
        done.released,
        Some((TASK.to_string(), Release::HeldByFix { item: item.clone() }))
    );
    assert_eq!(filings(&fake), 1);
    let record = fake.record.clone().unwrap();
    assert!(record.owner.is_none() && record.halted);
    let note = record.note.unwrap();
    assert_eq!(note.held_by, Some(item.clone()));
    assert_eq!(note.ending, Some(Ending::FixQueued { item }));
    assert!(index(&fake, "file stop") < index(&fake, "hold t1 fixes#1"));
    assert!(!fake.calls.iter().any(|call| call == "release t1"));
    assert!(done.refreshed && done.dispatched);
}

#[test]
fn a_task_the_lane_released_after_the_read_with_healing_off_is_left_kept_halted() {
    let mut fake = Fake {
        lane_releases_after_read: true,
        facts: Some(halt_facts()),
        ..Fake::holding(run("7", 1), run("7", 1))
    };
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert_eq!(done.released, None);
    assert_eq!(filings(&fake), 0);
    assert!(!fake.calls.iter().any(|call| call.starts_with("hold ")));
    let record = fake.record.unwrap();
    assert!(record.owner.is_none() && record.halted && record.note.is_none());
}

#[test]
fn healing_a_failed_release_leaves_the_item_and_the_next_give_back_reaches_it_again() {
    let mut fake = healing(halt_facts());
    fake.release_fails = true;
    give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap_err();
    assert_eq!(fake.filed.len(), 1);
    assert_eq!(fake.record.clone().unwrap().owner, Some(run("7", 1)));
    fake.release_fails = false;
    let done = give_back(&mut fake, &request(Caller::Finish, JobOutcome::Halted)).unwrap();
    assert_eq!(fake.filed.len(), 2);
    assert_eq!(fake.filed[0].item, fake.filed[1].item);
    assert!(
        !fake.filed[1].new,
        "the second filing folds into the first item"
    );
    assert_eq!(
        done.released,
        Some((
            TASK.to_string(),
            Release::HeldByFix {
                item: "fixes#1".to_string()
            }
        ))
    );
    let releases = fake
        .calls
        .iter()
        .filter(|call| call.starts_with("release"))
        .count();
    assert_eq!(releases, 1, "one swap: {:?}", fake.calls);
}

#[test]
fn evidence_a_give_back_writes_the_final_record_after_the_push_and_before_the_release() {
    for caller in [Caller::End, Caller::Finish] {
        let mut fake = Fake::holding(run("7", 1), run("7", 1));
        fake.evidence = Some(false);
        let done = give_back(&mut fake, &request(caller, JobOutcome::Halted)).unwrap();
        assert!(done.evidence_written, "{caller:?}");
        assert_eq!(fake.evidence_written, [TASK], "{caller:?}");
        let evidence = index(&fake, &format!("evidence {TASK}"));
        assert!(
            index(&fake, &format!("push {TASK}")) < evidence,
            "{caller:?}"
        );
        assert!(
            evidence < index(&fake, &format!("release {TASK}")),
            "{caller:?}"
        );
        assert!(
            done.text().contains("wrote the evidence"),
            "{}",
            done.text()
        );
    }
}

#[test]
fn evidence_a_failed_write_is_reported_and_the_release_goes_on() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.evidence = Some(true);
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert!(!done.evidence_written);
    assert!(fake.evidence_written.is_empty());
    assert_eq!(
        done.released.as_ref().map(|(task, _)| task.as_str()),
        Some(TASK)
    );
    assert_eq!(fake.record.clone().unwrap().owner, None);
    assert!(
        done.notes
            .iter()
            .any(|note| note.starts_with("the evidence was not written")),
        "{:?}",
        done.notes
    );
    assert!(done.text().contains("the evidence was not written"));
}

#[test]
fn evidence_off_a_give_back_writes_none_and_reports_as_before() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap();
    assert!(!done.evidence_written);
    assert!(fake.evidence_written.is_empty());
    assert!(!fake.writes.contains(&"evidence".to_string()));
    assert!(!fake.calls.iter().any(|call| call.starts_with("evidence")));
    assert_eq!(
        done.text(),
        "pushed 1 task(s); released the claim; dispatched the dispatcher"
    );
}

#[test]
fn evidence_a_failed_push_writes_no_evidence_and_releases_nothing() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.evidence = Some(false);
    fake.push_fails = true;
    give_back(&mut fake, &request(Caller::End, JobOutcome::Halted)).unwrap_err();
    assert!(fake.evidence_written.is_empty());
    assert_eq!(fake.record.clone().unwrap().owner, Some(run("7", 1)));
}

#[test]
fn evidence_with_no_claim_a_give_back_asks_for_no_evidence() {
    let mut fake = Fake::default();
    fake.evidence = Some(false);
    for caller in [Caller::Start, Caller::End, Caller::Finish] {
        let done = give_back(&mut fake, &request(caller, JobOutcome::Halted)).unwrap();
        assert_eq!(done, GaveBack::default(), "{caller:?}");
    }
    assert!(fake.evidence_written.is_empty());
}

#[test]
fn evidence_a_start_giving_back_another_runs_claim_writes_no_evidence() {
    let mut fake = Fake::holding(run("8", 1), run("7", 1));
    fake.local.clear();
    fake.evidence = Some(false);
    let done = give_back(&mut fake, &request(Caller::Start, JobOutcome::AtRest)).unwrap();
    assert_eq!(
        done.released.as_ref().map(|(task, _)| task.as_str()),
        Some(TASK)
    );
    assert!(!done.evidence_written);
    assert!(fake.evidence_written.is_empty());
    assert!(!fake.calls.iter().any(|call| call.starts_with("evidence")));
}

#[test]
fn changed_a_give_back_writes_the_record_after_the_push_and_before_the_release() {
    for caller in [Caller::End, Caller::Finish] {
        let mut fake = Fake::holding(run("7", 1), run("7", 1));
        fake.changed = Some(false);
        let done = give_back(&mut fake, &request(caller, JobOutcome::AtRest)).unwrap();
        assert_eq!(done.changed, [TASK], "{caller:?}");
        assert_eq!(fake.changed_written, [TASK], "{caller:?}");
        let changed = index(&fake, &format!("changed {TASK}"));
        assert!(
            index(&fake, &format!("push {TASK}")) < changed,
            "{caller:?}"
        );
        assert!(
            changed < index(&fake, &format!("release {TASK}")),
            "{caller:?}"
        );
        assert!(
            done.text().contains("wrote 1 changed-file record(s)"),
            "{}",
            done.text()
        );
    }
}

#[test]
fn changed_a_failed_push_writes_no_record() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.changed = Some(false);
    fake.push_fails = true;
    give_back(&mut fake, &request(Caller::End, JobOutcome::AtRest)).unwrap_err();
    assert!(fake.changed_written.is_empty());
    assert!(!fake.calls.iter().any(|call| call.starts_with("changed")));
    assert_eq!(fake.record.clone().unwrap().owner, Some(run("7", 1)));
}

#[test]
fn changed_a_failed_record_is_reported_and_the_release_goes_on() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    fake.changed = Some(true);
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::AtRest)).unwrap();
    assert!(done.changed.is_empty());
    assert_eq!(
        done.released.as_ref().map(|(task, _)| task.as_str()),
        Some(TASK)
    );
    assert_eq!(fake.record.clone().unwrap().owner, None);
    // Tried once, never again by the give-back.
    let tries = fake
        .calls
        .iter()
        .filter(|call| call.starts_with("changed"))
        .count();
    assert_eq!(tries, 1, "{:?}", fake.calls);
    assert!(
        done.notes
            .iter()
            .any(|note| note.starts_with("a changed-file record was not written: git diff failed")),
        "{:?}",
        done.notes
    );
}

#[test]
fn changed_off_a_give_back_writes_none_and_reports_as_before() {
    let mut fake = Fake::holding(run("7", 1), run("7", 1));
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::AtRest)).unwrap();
    assert!(done.changed.is_empty());
    assert!(fake.changed_written.is_empty());
    assert_eq!(
        done.text(),
        "pushed 1 task(s); released the claim; dispatched the dispatcher"
    );
}

#[test]
fn changed_with_nothing_pushed_no_record_is_asked_for() {
    let mut fake = Fake::default();
    fake.changed = Some(false);
    let done = give_back(&mut fake, &request(Caller::End, JobOutcome::AtRest)).unwrap();
    assert_eq!(done, GaveBack::default());
    assert!(!fake.calls.iter().any(|call| call.starts_with("changed")));
}

#[test]
fn finish_the_given_back_word_round_trips() {
    let word = crate::finish::class_word(EndClass::GivenBack);
    assert_eq!(word, "given-back");
    assert_eq!(crate::finish::parse_class(word), Some(EndClass::GivenBack));
}
