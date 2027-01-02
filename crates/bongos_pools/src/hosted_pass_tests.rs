use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use bongos_forge::RunInfo;
use bongos_hosted::checkouts::Repository;
use bongos_hosted::dispatch::PassWrite;
use bongos_hosted::triggers::{
    DueTrigger, SweepInput, TipClaim, TriggerAction, TriggerEffects, TriggerSweep,
};
use bongos_hosted::triggers::{FiringRecord, firing_key};
use bongos_pools_model::TaskFacts;
use bongos_project_repo_model::authority::RetryPolicy;
use chrono::{DateTime, Utc};

use crate::hosted_pass::{
    CONDITION_FALSE, CONDITION_TRUE, PassEffects, PassSweep, PushChecks, TipAsk,
    declared_repository_in, fix_pass_queue, pass_queues, push_remote_for,
};
use crate::remote_queues::RemoteQueueStore;
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::remote_triggers::{RemoteTriggerMarks, TriggerMark, trigger_key};
use crate::trigger_push::PushRemote;
use crate::triggers_tests::{base, entry, file, hours, minutes, nightly, utc_zone};

/// Answers the tips it was given, one per ask, counts the asks and keeps the size of each batch
/// of asks.
struct FakeTips {
    answers: VecDeque<Result<Option<String>, String>>,
    asked: Arc<std::sync::atomic::AtomicU32>,
    batches: Arc<Mutex<Vec<usize>>>,
}

impl TipAsk for FakeTips {
    fn tip(&mut self, _remote: &PushRemote, _branch: &str) -> Result<Option<String>, String> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.answers.pop_front().unwrap_or(Ok(None))
    }

    fn tips(&mut self, asks: &[(PushRemote, String)]) -> Vec<Result<Option<String>, String>> {
        self.batches.lock().unwrap().push(asks.len());
        asks.iter()
            .map(|(remote, branch)| self.tip(remote, branch))
            .collect()
    }
}

struct Bench {
    remote: Arc<FakeRemote>,
    marks: Arc<RemoteTriggerMarks>,
    effects: PassEffects,
    /// The tasks the sweeps' conditions read.
    tasks: Vec<TaskFacts>,
    batches: Arc<Mutex<Vec<usize>>>,
}

impl Bench {
    fn new() -> Bench {
        let remote = Arc::new(FakeRemote::default());
        let clock = Clock::new();
        let seconds = clock.clone();
        let marks = Arc::new(RemoteTriggerMarks::new(
            engine("hosted-build-1"),
            remote.clone(),
            Arc::new(move || seconds.seconds()),
            RetryPolicy::default(),
            Arc::new(InstantWaiter),
        ));
        let queues = Arc::new(RemoteQueueStore::new(
            engine("hosted-build-1"),
            remote.clone(),
            Arc::new(move || clock.seconds()),
            RetryPolicy::default(),
            Arc::new(InstantWaiter),
            600,
        ));
        Bench {
            remote,
            effects: PassEffects {
                marks: marks.clone(),
                queues,
                checks: PushChecks {
                    queues: bongos_pools_model::parse_queues(QUEUES).unwrap().decls,
                    tasks: BTreeSet::from(["t1".to_string()]),
                    secret_patterns: vec!["sk-[a-z0-9]{8}".to_string()],
                },
            },
            marks,
            tasks: Vec::new(),
            batches: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn sweep(&self, triggers: &str, tips: Vec<Result<Option<String>, String>>) -> PassSweep {
        self.sweep_counting(triggers, tips).0
    }

    fn sweep_counting(
        &self,
        triggers: &str,
        tips: Vec<Result<Option<String>, String>>,
    ) -> (PassSweep, Arc<std::sync::atomic::AtomicU32>) {
        let asked = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let decls = bongos_pools_model::parse_triggers(triggers).unwrap().decls;
        let sweep = PassSweep {
            project: "p".to_string(),
            decls: Arc::new(decls),
            marks: self.marks.clone(),
            queues: self.effects.queues.clone(),
            remotes: BTreeMap::from([(
                "app".to_string(),
                PushRemote {
                    url: "https://example.com/o/app.git".to_string(),
                    git_dir: std::path::PathBuf::new(),
                    token: None,
                    credential_helper: None,
                    envs: Vec::new(),
                },
            )]),
            tips: Box::new(FakeTips {
                answers: tips.into(),
                asked: asked.clone(),
                batches: self.batches.clone(),
            }),
            tasks: Arc::new(self.tasks.clone()),
            tolerance_minutes: 30,
            zone: utc_zone(),
            stops: crate::trigger_stops::PassStops::new(crate::trigger_stops::StopGate {
                sink: None,
                project_writes: false,
                time_limits: false,
            }),
        };
        (sweep, asked)
    }

    /// Claims each of `due` as the pass would (by tip when it has one, else by due time), and
    /// says which claims fire: a recorded value moves its mark and fires nothing.
    fn claim(&self, due: &[DueTrigger]) -> Vec<bool> {
        due.iter()
            .map(|due| match &due.tip {
                Some(tip) => {
                    self.effects.claim_tip(&due.name, tip, Vec::new()).unwrap() == TipClaim::Moved
                        && due.action != TriggerAction::Record
                }
                None => self
                    .effects
                    .claim_mark(&due.name, due.due, Vec::new())
                    .unwrap(),
            })
            .collect()
    }

    /// Pushes an item with `test` onto the remote queue `fixes`.
    fn push_item(&self, test: &str) {
        smol::block_on(self.effects.queues.enqueue_with(
            "fixes",
            &bongos_work_model::new_id(),
            BTreeMap::from([("test".to_string(), test.to_string())]),
            None,
            "a person",
        ))
        .unwrap();
    }
}

/// The queues the pushes are checked against: `fixes`, with a text field and an optional task.
const QUEUES: &str = "schema = 1\n[[queue]]\nname = \"fixes\"\n\
    item = { test = { type = \"text\" }, task = { type = \"task\", optional = true } }\n";

fn task(id: &str, kind: Option<&str>, done: bool) -> TaskFacts {
    TaskFacts {
        id: id.to_string(),
        work_kind: kind.map(str::to_string),
        ancestors: Vec::new(),
        state_done: done,
        checks_owed: false,
        checks_done: false,
    }
}

fn run(id: u64, status: &str, conclusion: Option<&str>) -> RunInfo {
    RunInfo {
        id,
        status: status.to_string(),
        conclusion: conclusion.map(str::to_string),
        attempt: 1,
        workflow: ".github/workflows/bongos-lane-build.yml".to_string(),
        url: format!("https://example.invalid/runs/{id}"),
        created_at: "2026-12-17T10:00:00Z".to_string(),
        name: "bongos build-1".to_string(),
    }
}

fn seconds(time: DateTime<Utc>) -> u64 {
    u64::try_from(time.timestamp()).unwrap()
}

fn pusher() -> String {
    file(&[entry(
        "deploy",
        "{ push = { repository = \"app\", branch = \"main\" } }",
        "{ workflow = \"check\", inputs = { sha = \"push.sha\", flavor = \"literal:full\" } }",
        "",
    )])
}

// A timer slot within the tolerance is due; once its mark is claimed it is not due again, and a
// slot older than the tolerance is missed.
#[test]
fn a_timer_is_due_at_its_slot_until_the_mark_is_claimed() {
    let bench = Bench::new();
    let mut sweep = bench.sweep(&file(&[nightly("")]), Vec::new());
    let slot = base() + hours(3);

    assert!(sweep.due(seconds(slot - minutes(1))).unwrap().is_empty());

    let due = sweep.due(seconds(slot + minutes(5))).unwrap();
    assert_eq!(
        due,
        [DueTrigger {
            name: "nightly".to_string(),
            due: seconds(slot),
            tip: None,
            action: TriggerAction::Workflow {
                inputs: BTreeMap::new()
            },
        }]
    );
    assert_eq!(
        bench
            .effects
            .claim_mark("nightly", seconds(slot), Vec::new()),
        Ok(true)
    );
    assert_eq!(
        bench
            .effects
            .claim_mark("nightly", seconds(slot), Vec::new()),
        Ok(false),
        "a due time is claimed once"
    );
    assert!(sweep.due(seconds(slot + minutes(6))).unwrap().is_empty());

    // The next day's slot is due on its own; one the sweep reached too late is missed.
    let next = slot + hours(24);
    assert!(sweep.due(seconds(next + minutes(31))).unwrap().is_empty());
    assert_eq!(sweep.due(seconds(next + minutes(10))).unwrap().len(), 1);
}

// An `every` timer with no mark records its first evaluation as the mark, then fires one
// interval after it.
#[test]
fn an_every_timer_counts_from_its_first_evaluation() {
    let bench = Bench::new();
    let triggers = file(&[entry(
        "poll",
        "{ timer = { every = \"1h\" } }",
        "{ workflow = \"check\" }",
        "",
    )]);
    let mut sweep = bench.sweep(&triggers, Vec::new());
    let start = base() + hours(5);

    assert!(sweep.due(seconds(start)).unwrap().is_empty());
    assert!(
        bench.remote.body(&trigger_key("poll").unwrap()).is_some(),
        "the first evaluation is the mark"
    );
    assert!(sweep.due(seconds(start + minutes(30))).unwrap().is_empty());
    let due = sweep.due(seconds(start + minutes(61))).unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].due, seconds(start + hours(1)));
}

// A push trigger is due with the tip it saw and the inputs resolved; its first tip is recorded
// without firing, a tip it holds fires nothing, a new tip moves the mark once.
#[test]
fn a_push_trigger_is_due_with_its_tip_and_the_mark_decides_whether_it_fires() {
    let bench = Bench::new();
    let tip = |sha: &str| Ok(Some(sha.repeat(40)));
    let (mut sweep, asked) = bench.sweep_counting(
        &pusher(),
        vec![tip("a"), tip("a"), tip("b"), tip("b"), Ok(None)],
    );
    let now = seconds(base() + hours(1));

    let first = sweep.due(now).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].tip.as_deref(), Some("a".repeat(40).as_str()));
    assert_eq!(first[0].due, now);
    assert_eq!(
        first[0].action,
        TriggerAction::Workflow {
            inputs: BTreeMap::from([
                ("flavor".to_string(), "full".to_string()),
                ("sha".to_string(), "a".repeat(40)),
            ])
        }
    );
    let claim = |due: &DueTrigger| {
        bench
            .effects
            .claim_tip(&due.name, due.tip.as_deref().unwrap(), Vec::new())
            .unwrap()
    };
    assert_eq!(claim(&first[0]), TipClaim::Recorded);
    assert_eq!(claim(&sweep.due(now).unwrap()[0]), TipClaim::Unchanged);
    let moved = sweep.due(now).unwrap();
    assert_eq!(moved[0].tip.as_deref(), Some("b".repeat(40).as_str()));
    assert_eq!(claim(&moved[0]), TipClaim::Moved);
    assert_eq!(claim(&sweep.due(now).unwrap()[0]), TipClaim::Unchanged);
    // A branch the remote does not have is not due, and nothing is cleared.
    assert!(sweep.due(now).unwrap().is_empty());
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 5);
}

#[test]
fn a_push_trigger_whose_remote_fails_or_is_unknown_is_not_due() {
    let bench = Bench::new();
    let mut failing = bench.sweep(&pusher(), vec![Err("no route".to_string())]);
    assert!(failing.due(1).unwrap().is_empty());

    let unknown = file(&[entry(
        "deploy",
        "{ push = { repository = \"other\", branch = \"main\" } }",
        "{ workflow = \"check\" }",
        "",
    )]);
    let (mut sweep, asked) = bench.sweep_counting(&unknown, vec![Ok(Some("c".repeat(40)))]);
    assert!(sweep.due(1).unwrap().is_empty());
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0);
}

// A trigger that reads a source it cannot is not due; the others still are.
#[test]
fn a_trigger_with_an_unreadable_source_is_not_due() {
    let bench = Bench::new();
    let triggers = file(&[
        entry(
            "needs-item",
            "{ timer = { at = [\"03:00\"] } }",
            "{ workflow = \"check\", inputs = { goal = \"item.goal\" } }",
            "",
        ),
        nightly("").replace("nightly", "fine"),
    ]);
    let mut sweep = bench.sweep(&triggers, Vec::new());
    let due = sweep.due(seconds(base() + hours(3) + minutes(1))).unwrap();
    assert_eq!(
        due.iter().map(|due| due.name.as_str()).collect::<Vec<_>>(),
        ["fine"]
    );
}

// A queue push action carries its resolved fields, and the pass writes them to the remote queue.
#[test]
fn a_push_action_lands_in_the_remote_queue() {
    let bench = Bench::new();
    let triggers = format!(
        "{}{}",
        file(&[]),
        entry(
            "feed",
            "{ timer = { at = [\"03:00\"] } }",
            "{ push = { queue = \"fixes\", fields = { test = \"literal:look at it\" } } }",
            "",
        )
    );
    let mut sweep = bench.sweep(&triggers, Vec::new());
    let due = sweep.due(seconds(base() + hours(3) + minutes(1))).unwrap();
    let TriggerAction::QueuePush { queue, fields } = &due[0].action else {
        panic!("{:?}", due[0].action);
    };
    assert_eq!(queue, "fixes");
    bench.effects.push_queue("feed", queue, fields).unwrap();
    let view = smol::block_on(bench.effects.queues.view("fixes")).unwrap();
    assert_eq!(view.items.len(), 1);
    assert_eq!(view.items[0].item.fields["test"], "look at it");
    assert_eq!(view.items[0].item.pushed.by, "trigger feed");
}

// A pushed item is checked as a push from the app is: an undeclared queue, fields its declaration
// does not have, a task the graph does not know and a secret are each refused, and nothing is
// written.
#[test]
fn a_push_action_is_checked_before_it_is_written() {
    let bench = Bench::new();
    let fields = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, text)| (name.to_string(), text.to_string()))
            .collect()
    };
    let refused = |queue: &str, given: BTreeMap<String, String>| {
        bench.effects.push_queue("feed", queue, &given).unwrap_err()
    };
    assert!(refused("nowhere", fields(&[("test", "x")])).contains("no queue `nowhere`"));
    assert!(refused("fixes", fields(&[("colour", "x")])).contains("no item field `colour`"));
    assert!(refused("fixes", fields(&[])).contains("`test` is required"));
    assert!(refused("fixes", fields(&[("test", "x"), ("task", "t9")])).contains("t9"));
    assert!(refused("fixes", fields(&[("test", "key sk-abcdefgh")])).contains("`test`"));
    let view = smol::block_on(bench.effects.queues.view("fixes")).unwrap();
    assert!(view.items.is_empty(), "nothing refused is written");

    bench
        .effects
        .push_queue("feed", "fixes", &fields(&[("test", "x"), ("task", "t1")]))
        .unwrap();
    let view = smol::block_on(bench.effects.queues.view("fixes")).unwrap();
    assert_eq!(view.items.len(), 1);
}

// The tips of every push trigger of a sweep are asked in one batch, so their `git ls-remote`
// calls run at once.
#[test]
fn the_push_tips_of_a_sweep_are_asked_at_once() {
    let bench = Bench::new();
    let triggers = file(&[
        entry(
            "deploy",
            "{ push = { repository = \"app\", branch = \"main\" } }",
            "{ workflow = \"check\" }",
            "",
        ),
        entry(
            "preview",
            "{ push = { repository = \"app\", branch = \"next\" } }",
            "{ workflow = \"check\" }",
            "",
        ),
        nightly(""),
    ]);
    let tip = |sha: &str| Ok(Some(sha.repeat(40)));
    let mut sweep = bench.sweep(&triggers, vec![tip("a"), tip("b")]);
    let due = sweep.due(seconds(base() + hours(1))).unwrap();
    assert_eq!(*bench.batches.lock().unwrap(), [2]);
    let tips: Vec<(&str, &str)> = due
        .iter()
        .map(|due| (due.name.as_str(), due.tip.as_deref().unwrap()))
        .collect();
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    assert_eq!(tips, [("deploy", a.as_str()), ("preview", b.as_str())]);
}

// A condition records its value first, fires once when it turns true and only moves its mark
// when it turns false; `all_done` over a work kind is true only when every matching task is.
#[test]
fn a_condition_fires_when_it_turns_true() {
    let mut bench = Bench::new();
    let triggers = file(&[
        entry(
            "shipped",
            "{ task_done = \"a\" }",
            "{ workflow = \"check\" }",
            "",
        ),
        entry(
            "features",
            "{ all_done = { work_kind = \"feature\" } }",
            "{ workflow = \"check\" }",
            "",
        ),
    ]);
    let now = seconds(base() + hours(1));
    let sweep_with = |bench: &mut Bench, tasks: Vec<TaskFacts>| {
        bench.tasks = tasks;
        let mut sweep = bench.sweep(&triggers, Vec::new());
        sweep.due(now).unwrap()
    };

    let first = sweep_with(
        &mut bench,
        vec![
            task("a", None, false),
            task("f1", Some("feature"), true),
            task("f2", Some("feature"), false),
        ],
    );
    assert_eq!(first.len(), 2);
    assert!(first.iter().all(|due| due.action == TriggerAction::Record));
    assert!(
        first
            .iter()
            .all(|due| due.tip.as_deref() == Some(CONDITION_FALSE))
    );
    assert_eq!(
        bench.claim(&first),
        [false, false],
        "the first value only records"
    );

    let done = vec![
        task("a", None, true),
        task("f1", Some("feature"), true),
        task("f2", Some("feature"), true),
    ];
    let turned = sweep_with(&mut bench, done.clone());
    assert!(
        turned
            .iter()
            .all(|due| due.tip.as_deref() == Some(CONDITION_TRUE))
    );
    assert!(matches!(turned[0].action, TriggerAction::Workflow { .. }));
    assert_eq!(bench.claim(&turned), [true, true], "each fires once");
    let still = sweep_with(&mut bench, done);
    assert_eq!(bench.claim(&still), [false, false]);

    // It turns false and true again: it fires again.
    let reopened = sweep_with(&mut bench, vec![task("a", None, false)]);
    assert_eq!(bench.claim(&reopened[..1]), [false]);
    let again = sweep_with(&mut bench, vec![task("a", None, true)]);
    assert_eq!(bench.claim(&again[..1]), [true]);
}

// A copying queue trigger fires once for each item pushed after its first evaluation, with the
// item's fields as its sources; a consumer fires for the oldest open item after its mark, one
// per pass.
#[test]
fn a_queue_trigger_fires_once_per_item() {
    let bench = Bench::new();
    let triggers = file(&[
        entry(
            "copy",
            "{ queue = \"fixes\", consume = false }",
            "{ workflow = \"check\", inputs = { failing = \"item.test\" } }",
            "",
        ),
        entry(
            "consume",
            "{ queue = \"fixes\", consume = true }",
            "{ workflow = \"fix\", inputs = { failing = \"item.test\" } }",
            "",
        ),
    ]);
    let now = seconds(base() + hours(1));
    let mut sweep = bench.sweep(&triggers, Vec::new());
    bench.push_item("old");

    // The copier's first evaluation records the newest item; the consumer takes the open one.
    let first = sweep.due(now).unwrap();
    assert_eq!(first.len(), 1, "{first:?}");
    assert_eq!(first[0].name, "consume");
    assert_eq!(
        first[0].action,
        TriggerAction::Workflow {
            inputs: BTreeMap::from([("failing".to_string(), "old".to_string())])
        }
    );
    assert_eq!(bench.claim(&first), [true]);

    bench.push_item("one");
    bench.push_item("two");
    let next = sweep.due(now).unwrap();
    let names: Vec<(&str, u64)> = next
        .iter()
        .map(|due| (due.name.as_str(), due.due))
        .collect();
    assert_eq!(names, [("copy", 2), ("copy", 3), ("consume", 2)]);
    assert_eq!(bench.claim(&next), [true, true, true]);
    let last = sweep.due(now).unwrap();
    let names: Vec<(&str, u64)> = last
        .iter()
        .map(|due| (due.name.as_str(), due.due))
        .collect();
    assert_eq!(
        names,
        [("consume", 3)],
        "the copier copied both; one item a pass is consumed"
    );
    assert_eq!(bench.claim(&last), [true]);
    assert!(sweep.due(now).unwrap().is_empty());
}

// A `run_ended` trigger fires once for each run that ended with its result after its first
// evaluation, in id order up to the first run still live; one that names a workflow is not swept.
#[test]
fn a_run_ended_trigger_fires_once_per_ended_run() {
    let bench = Bench::new();
    let triggers = file(&[
        entry(
            "after-failure",
            "{ run_ended = { result = \"failed\" } }",
            "{ workflow = \"check\" }",
            "",
        ),
        entry(
            "named",
            "{ run_ended = { workflow = \"check\", result = \"failed\" } }",
            "{ workflow = \"check\" }",
            "",
        ),
    ]);
    let mut sweep = bench.sweep(&triggers, Vec::new());
    let due_in = |sweep: &mut PassSweep, runs: &[RunInfo]| {
        sweep
            .due_in(&SweepInput {
                now: 1,
                runs: Some(runs),
                own_runs: &BTreeMap::new(),
                claimed_runs: &BTreeMap::new(),
            })
            .unwrap()
    };

    // A listing cut short judges nothing and records nothing.
    assert!(
        sweep
            .due_in(&SweepInput {
                now: 1,
                runs: None,
                own_runs: &BTreeMap::new(),
                claimed_runs: &BTreeMap::new(),
            })
            .unwrap()
            .is_empty()
    );
    // The first evaluation records the runs ended so far.
    assert!(due_in(&mut sweep, &[run(10, "completed", Some("failure"))]).is_empty());

    let runs = [
        run(10, "completed", Some("failure")),
        run(11, "in_progress", None),
        run(12, "completed", Some("failure")),
    ];
    assert!(due_in(&mut sweep, &runs).is_empty(), "12 waits for 11");

    let runs = [
        run(11, "completed", Some("success")),
        run(12, "completed", Some("failure")),
        run(13, "completed", Some("timed_out")),
        run(14, "completed", Some("cancelled")),
    ];
    let due = due_in(&mut sweep, &runs);
    let ids: Vec<u64> = due.iter().map(|due| due.due).collect();
    assert_eq!(ids, [12, 13]);
    assert!(due.iter().all(|due| due.name == "after-failure"));
    assert_eq!(bench.claim(&due), [true, true]);
    assert!(due_in(&mut sweep, &runs).is_empty(), "each run fires once");
}

// A dispatcher action is due like any other; the pass does nothing with it.
#[test]
fn a_dispatcher_action_is_due_as_a_dispatcher_action() {
    let bench = Bench::new();
    let triggers = file(&[entry(
        "wake",
        "{ timer = { at = [\"03:00\"] } }",
        "{ dispatcher = {} }",
        "",
    )]);
    let mut sweep = bench.sweep(&triggers, Vec::new());
    let due = sweep.due(seconds(base() + hours(3) + minutes(1))).unwrap();
    assert_eq!(due[0].action, TriggerAction::Dispatcher);
}

// The declared repository of a project file, and the remote built from it: no token variable set
// means no token and no helper; one set means both, and its value never shows in the debug text.
#[test]
fn a_declared_repository_gives_its_remote() {
    let project = "title = \"p\"\n[code_repository.app]\nurl = \"https://example.com/o/app.git\"\ntoken = \"APP_TOKEN\"\n[code_repository.bare]\n";
    assert!(declared_repository_in(project, "bare").is_none());
    assert!(declared_repository_in(project, "nowhere").is_none());
    assert!(declared_repository_in("= not toml", "app").is_none());
    let app = declared_repository_in(project, "app").unwrap();
    assert_eq!(
        app,
        Repository {
            name: "app".to_string(),
            url: "https://example.com/o/app.git".to_string(),
            token_variable: "APP_TOKEN".to_string(),
            keep: Vec::new(),
        }
    );

    let headless = std::path::Path::new("/opt/bongos/headless");
    let dir = std::path::PathBuf::from("/state/trigger-sweep");
    let without = push_remote_for(&app, headless, dir.clone(), &|_| None);
    assert_eq!(without.url, app.url);
    assert_eq!(without.git_dir, dir);
    assert!(without.token.is_none() && without.credential_helper.is_none());

    let with = push_remote_for(&app, headless, dir, &|name| {
        (name == "APP_TOKEN").then(|| "s3cret".into())
    });
    assert_eq!(with.token.as_ref().unwrap().variable, "APP_TOKEN");
    assert_eq!(
        with.credential_helper.as_deref(),
        Some("!'/opt/bongos/headless' --git-credential 'APP_TOKEN'")
    );
    assert!(!format!("{with:?}").contains("s3cret"));
}

fn firing_write(id: &str) -> PassWrite {
    PassWrite {
        key: firing_key(id),
        expected: None,
        body: FiringRecord {
            trigger: "deploy".to_string(),
            due: 1,
            inputs: BTreeMap::new(),
            claimed: None,
        }
        .to_toml_string(),
    }
}

// Invariant: crash between two writes, in the pass. The mark and the firing record are one swap:
// a firing record that cannot be written leaves the mark where it was, and a new tip's swap
// writes both, with no pending claim.
#[test]
fn the_pass_writes_the_mark_and_the_firing_record_in_one_swap() {
    let bench = Bench::new();
    let (a, b) = ("a".repeat(40), "b".repeat(40));
    let key = trigger_key("deploy").unwrap();
    assert_eq!(
        bench
            .effects
            .claim_tip("deploy", &a, vec![firing_write("deploy-1")]),
        Ok(TipClaim::Recorded)
    );
    assert!(
        bench.remote.body(&firing_key("deploy-1")).is_none(),
        "the first tip writes no firing"
    );

    // A record already there (written by another pass) makes the swap fail: neither is written.
    bench.remote.put(firing_key("deploy-2"), "taken");
    let mark = bench.remote.body(&key);
    assert!(
        bench
            .effects
            .claim_tip("deploy", &b, vec![firing_write("deploy-2")])
            .is_err()
    );
    assert_eq!(bench.remote.body(&key), mark, "the mark did not move");
    assert_eq!(bench.remote.body(&firing_key("deploy-2")).unwrap(), "taken");

    assert_eq!(
        bench
            .effects
            .claim_tip("deploy", &b, vec![firing_write("deploy-3")]),
        Ok(TipClaim::Moved)
    );
    let moved: TriggerMark = toml::from_str(&bench.remote.body(&key).unwrap()).unwrap();
    assert_eq!(moved.tip, Some(b));
    assert_eq!(moved.pending, None);
    assert!(bench.remote.body(&firing_key("deploy-3")).is_some());

    // A timer's mark is written with its firing record the same way.
    bench.remote.put(firing_key("nightly-7"), "taken");
    assert!(
        bench
            .effects
            .claim_mark("nightly", 7, vec![firing_write("nightly-7")])
            .is_err()
    );
    assert!(
        bench
            .remote
            .body(&trigger_key("nightly").unwrap())
            .is_none()
    );
    assert_eq!(
        bench
            .effects
            .claim_mark("nightly", 7, vec![firing_write("nightly-8")]),
        Ok(true)
    );
    assert!(
        bench
            .remote
            .body(&trigger_key("nightly").unwrap())
            .is_some()
    );
    assert!(bench.remote.body(&firing_key("nightly-8")).is_some());
}

// The hosted pass reads the queues the hosted kinds pull only while `queues.links` is on: with it
// off it names none, so it reads no queue record.
#[test]
fn the_pass_reads_the_pulled_queues_only_while_links_is_on() {
    let table = bongos_lanes_model::parse(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n\
         pulls = [{ queue = \"fixes\", workflow = \"fix\" }, { queue = \"chores\", workflow = \"fix\" }]\n\
         [[kind]]\nname = \"review\"\ncount = 1\npulls = { queue = \"fixes\", workflow = \"fix\" }\n\
         [[kind]]\nname = \"desk\"\ncount = 1\npulls = { queue = \"local\", workflow = \"fix\" }\n",
    )
    .unwrap();
    let hosted = ["build".to_string(), "review".to_string()];

    assert!(pass_queues(false, &table, &hosted).is_empty());
    assert_eq!(pass_queues(true, &table, &hosted), ["chores", "fixes"]);
    assert!(pass_queues(true, &table, &[]).is_empty());
}

// The pass's `fix_scope` follows `queues.fix_scope`: on by default, off when the setting is.
#[gpui::test]
fn the_pass_names_carry_the_fix_scope_setting(cx: &mut gpui::TestAppContext) {
    use settings::Settings as _;
    let table = bongos_lanes_model::parse("schema = 1\n").unwrap();
    let healing = bongos_hosted_model::SelfHealing::default();
    let names_of = |cx: &mut gpui::TestAppContext| {
        cx.update(|cx| crate::hosted_pass::pass_queue_names(&table, &[], &healing, cx))
    };
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        crate::QueuesSettings::register(cx);
    });
    assert!(names_of(cx).fix_scope);
    for on in [false, true] {
        cx.update(|cx| {
            crate::QueuesSettings::override_global(
                crate::QueuesSettings {
                    max_attempts: 3,
                    failures_kept: 5,
                    links: false,
                    fix_scope: on,
                },
                cx,
            );
        });
        assert_eq!(names_of(cx).fix_scope, on);
    }
}

// The give-back writes changed-file records only with `queues.fix_scope` on: unregistered the
// hook says off, and by default it says on.
#[gpui::test]
fn the_changed_records_hook_follows_the_fix_scope_setting(cx: &mut gpui::TestAppContext) {
    use settings::Settings as _;
    assert!(!cx.update(|cx| crate::hosted_pass::changed_records(cx)));
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        crate::QueuesSettings::register(cx);
    });
    assert!(cx.update(|cx| crate::hosted_pass::changed_records(cx)));
    for on in [false, true] {
        cx.update(|cx| {
            crate::QueuesSettings::override_global(
                crate::QueuesSettings {
                    max_attempts: 3,
                    failures_kept: 5,
                    links: false,
                    fix_scope: on,
                },
                cx,
            );
            bongos_lanes::github_host::set_changed_records(
                std::rc::Rc::new(crate::hosted_pass::changed_records),
                cx,
            );
        });
        assert_eq!(
            cx.update(|cx| bongos_lanes::github_host::changed_records_on(cx)),
            on
        );
    }
}

// While self-healing is on the pass also reads the fix queue (`[self_healing] queue`), for the
// health step's releases, links on or off; off, it reads no queue it did not read before.
#[test]
fn the_pass_reads_the_fix_queue_only_while_self_healing_is_on() {
    use bongos_hosted_model::SelfHealing;
    use crate::hosted_pass::PassQueueNames;
    let table = bongos_lanes_model::parse(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n\
         pulls = { queue = \"fixes\", workflow = \"fix\" }\n",
    )
    .unwrap();
    let hosted = ["build".to_string()];
    let names = |links: bool, healing: &SelfHealing| PassQueueNames {
        fix_scope: false,
        links: pass_queues(links, &table, &hosted),
        fix: fix_pass_queue(healing),
    };

    let off = SelfHealing {
        queue: Some("fixes".to_string()),
        ..SelfHealing::default()
    };
    assert!(!off.enabled);
    assert_eq!(fix_pass_queue(&off), None);
    assert!(names(false, &off).read().is_empty(), "off reads no queue");
    assert_eq!(names(true, &off).read(), ["fixes"], "as before: the links");

    let on = SelfHealing::on_for_tests("heals");
    assert_eq!(fix_pass_queue(&on), Some("heals".to_string()));
    assert_eq!(names(false, &on).read(), ["heals"]);
    assert_eq!(
        names(false, &on).links,
        Vec::<String>::new(),
        "the plan follows no links"
    );
    assert_eq!(
        names(true, &SelfHealing::on_for_tests("fixes")).read(),
        ["fixes"],
        "read once"
    );
    assert_eq!(fix_pass_queue(&SelfHealing::on_for_tests("bad/name")), None);
}

/// The queue names of the pass's direct call, over the registered queues settings with `links`
/// and `fix_scope` as given.
mod direct_queue_names {
    use bongos_hosted_model::SelfHealing;
    use settings::Settings as _;

    use crate::hosted_pass::{PassQueueNames, pass_queue_names};

    fn table() -> bongos_lanes_model::LaneTable {
        bongos_lanes_model::parse(
            "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n\
             pulls = [{ queue = \"fixes\", workflow = \"fix\" }, { queue = \"chores\", workflow = \"fix\" }]\n\
             [[kind]]\nname = \"desk\"\ncount = 1\npulls = { queue = \"local\", workflow = \"fix\" }\n",
        )
        .unwrap()
    }

    fn set_queues(links: bool, fix_scope: bool, cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            if !cx.has_global::<settings::SettingsStore>() {
                let store = settings::SettingsStore::test(cx);
                cx.set_global(store);
                crate::QueuesSettings::register(cx);
            }
            crate::QueuesSettings::override_global(
                crate::QueuesSettings {
                    max_attempts: 3,
                    failures_kept: 5,
                    links,
                    fix_scope,
                },
                cx,
            );
        });
    }

    fn names(
        kinds: &[&str],
        healing: &SelfHealing,
        cx: &mut gpui::TestAppContext,
    ) -> PassQueueNames {
        let kinds: Vec<String> = kinds.iter().map(|kind| kind.to_string()).collect();
        let table = table();
        cx.update(|cx| pass_queue_names(&table, &kinds, healing, cx))
    }

    // With `queues.links` off the direct call names no links queue, so the pass reads no queue
    // record while self-healing is off.
    #[gpui::test]
    fn with_links_off_the_direct_call_reads_no_queue(cx: &mut gpui::TestAppContext) {
        set_queues(false, false, cx);
        let names = names(&["build"], &SelfHealing::default(), cx);
        assert!(names.links.is_empty());
        assert_eq!(names.fix, None);
        assert!(names.read().is_empty());
    }

    // With `queues.links` on the direct call names the queues the hosted kinds pull and the fix
    // queue of self-healing, and its `fix_scope` follows `queues.fix_scope`.
    #[gpui::test]
    fn with_links_on_the_direct_call_names_the_pulled_and_fix_queues(
        cx: &mut gpui::TestAppContext,
    ) {
        let healing = SelfHealing::on_for_tests("heals");
        for fix_scope in [false, true] {
            set_queues(true, fix_scope, cx);
            assert_eq!(
                names(&["build"], &healing, cx),
                PassQueueNames {
                    links: vec!["chores".to_string(), "fixes".to_string()],
                    fix: Some("heals".to_string()),
                    fix_scope,
                }
            );
        }
        assert_eq!(
            names(&["build"], &healing, cx).read(),
            ["chores", "fixes", "heals"]
        );
    }

    // With no hosted kind there is no pulled queue to name, links on or off.
    #[gpui::test]
    fn with_no_hosted_kind_the_direct_call_names_no_queue(cx: &mut gpui::TestAppContext) {
        for links in [false, true] {
            set_queues(links, false, cx);
            let names = names(&[], &SelfHealing::default(), cx);
            assert!(names.links.is_empty(), "links {links}");
            assert!(names.read().is_empty(), "links {links}");
        }
    }

    // With the queues settings not registered the direct call gives the default names, with no
    // panic.
    #[gpui::test]
    fn with_no_queues_settings_the_direct_call_gives_the_default_names(
        cx: &mut gpui::TestAppContext,
    ) {
        assert_eq!(
            names(&["build"], &SelfHealing::default(), cx),
            PassQueueNames::default()
        );
    }
}

// The whole pass over a fix queue's record: the factory's queue names make the pass read the fix
// queue, its health step finds the item ended, releases the halted task the item held and deletes
// the evidence the item named. The store, the forge and the step's seams are fakes over one
// in-memory remote; the queue record is the remote queue store's own.
pub(crate) mod fix_queue_pass {
    use std::sync::Arc;

    use bongos_forge::{CallOptions, FakeForge, RepoRef};
    use bongos_hosted::dispatch::{
        DISPATCHER_ENGINE, PassOptions, PassSeams, PassStore, PassWrite, Records, SeamInput,
        SeamReport, Stored, run_pass,
    };
    use bongos_hosted::health::{self, CedeWrite, EndedItem, HealthSeams, WriteError};
    use bongos_hosted_model::{HostedSettings, SelfHealing};
    use crate::hosted_pass::PassQueueNames;
    use bongos_lanes_model::TaskId;
    use bongos_pools_model::{Healing, ItemState, StopEntry};
    use bongos_project_repo::{RecordWrite, SharedState};
    use bongos_project_repo_model::authority::{LockRecord, RecordKey, RetryPolicy};

    use super::{fix_pass_queue, pass_queues};
    use crate::remote_queues::{QueueRecord, RemoteQueueStore, queue_key};
    use crate::remote_queues_tests::{held_for, put_halted_for, released_by_fix};
    use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};

    const QUEUE: &str = "fixes";
    const EVIDENCE: &str = "evidence-run-1";
    /// A Unix time for the pass; never the wall clock.
    const NOW: u64 = 1_800_000_000;

    fn changes(error: bongos_project_repo::StateError) -> String {
        error.to_string()
    }

    /// The pass's store over the remote: reads, lists the `hosted/` records and swaps as the
    /// project's authority does.
    pub(crate) struct RemoteStore(pub(crate) Arc<FakeRemote>);

    impl PassStore for RemoteStore {
        fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
            let fresh =
                smol::block_on(self.0.read_fresh(keys)).map_err(|error| error.to_string())?;
            Ok(fresh
                .records
                .into_iter()
                .map(|(key, record)| {
                    (
                        key,
                        Stored {
                            version: record.version,
                            body: record.body,
                        },
                    )
                })
                .collect())
        }

        fn list_hosted(&self) -> Result<Vec<String>, String> {
            Ok(self
                .0
                .records
                .records
                .lock()
                .unwrap()
                .keys()
                .filter_map(|key| match key {
                    RecordKey::Hosted(name) => Some(name.clone()),
                    _ => None,
                })
                .collect())
        }

        fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
            let writes = writes
                .into_iter()
                .map(|write| RecordWrite {
                    key: write.key,
                    expected: write.expected,
                    body: Some(write.body),
                })
                .collect();
            smol::block_on(self.0.swap(writes))
                .map(drop)
                .map_err(changes)
        }

        fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
            let writes = keys
                .into_iter()
                .map(|(key, version)| RecordWrite {
                    key,
                    expected: Some(version),
                    body: None,
                })
                .collect();
            smol::block_on(self.0.swap(writes))
                .map(drop)
                .map_err(changes)
        }
    }

    /// The health step's seams over the same remote: the queue's record is read as the queue
    /// store writes it, a release is the claims' own, a delete one swap.
    struct RemoteHealth(Arc<FakeRemote>);

    impl HealthSeams for RemoteHealth {
        fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String> {
            RemoteStore(self.0.clone()).read_fresh(keys)
        }

        fn cede(&mut self, _writes: Vec<CedeWrite>) -> Result<(), WriteError> {
            Err(WriteError::Remote("this pass cedes nothing".to_string()))
        }

        fn delete(&mut self, key: &RecordKey, version: &str) -> Result<(), WriteError> {
            RemoteStore(self.0.clone())
                .delete(vec![(key.clone(), version.to_string())])
                .map_err(WriteError::Remote)
        }

        fn create(&mut self, _key: &RecordKey, _body: &str) -> Result<bool, String> {
            Err("this pass creates nothing".to_string())
        }

        fn rewrite(
            &mut self,
            _key: &RecordKey,
            _version: &str,
            _body: &str,
        ) -> Result<(), WriteError> {
            Err(WriteError::Remote("this pass rewrites nothing".to_string()))
        }

        fn expired_locks(&mut self) -> Result<Vec<(String, LockRecord)>, String> {
            Ok(Vec::new())
        }

        fn break_lock(&mut self, _name: &str, _seen: &LockRecord) -> Result<(), WriteError> {
            Err(WriteError::Remote("this pass breaks no lock".to_string()))
        }

        fn tree(&mut self, _task: &str) -> Option<String> {
            None
        }

        fn project(&self) -> String {
            "p".to_string()
        }

        fn ended_items(&mut self, _queue: &str, body: &str) -> Result<Vec<EndedItem>, String> {
            let record: QueueRecord = toml::from_str(body).map_err(|error| error.to_string())?;
            Ok(record
                .items
                .iter()
                .map(|remote| &remote.item)
                .filter(|item| matches!(item.state, ItemState::Done | ItemState::Closed))
                .map(|item| EndedItem {
                    name: bongos_pools_model::links::item_name(item),
                    evidence: item
                        .healing
                        .iter()
                        .flat_map(|healing| &healing.stops)
                        .filter_map(|stop| stop.evidence.clone())
                        .collect(),
                })
                .collect())
        }

        fn release_held(&mut self, task: &str, item: &str) -> Result<bool, String> {
            smol::block_on(bongos_lanes::remote_claims::release_held(
                &*self.0,
                &TaskId::new(task),
                item,
                RetryPolicy::default(),
                &InstantWaiter,
            ))
            .map_err(|error| error.to_string())
        }
    }

    /// The pass with the health step alone.
    struct HealthOnly(RemoteHealth);

    impl PassSeams for HealthOnly {
        fn health(&mut self, input: &SeamInput) -> SeamReport {
            health::give_back(&mut self.0, input)
        }
    }

    fn settings() -> HostedSettings {
        let mut settings = HostedSettings::default();
        settings.switches.health_actions = true;
        settings.self_healing = SelfHealing::on_for_tests(QUEUE);
        settings
    }

    /// A fix item of the queue that ended `state`, naming the evidence of a stop of task `t1`,
    /// beside an item still open that names other evidence.
    async fn ended_fix(remote: &Arc<FakeRemote>, state: ItemState) {
        let clock = Clock::new();
        let desk = RemoteQueueStore::new(
            engine("desk"),
            remote.clone(),
            Arc::new(move || clock.seconds()),
            RetryPolicy::default(),
            Arc::new(InstantWaiter),
            600,
        );
        for id in ["id-1", "id-2"] {
            desk.enqueue(QUEUE, id, Default::default(), "kim")
                .await
                .unwrap();
        }
        desk.change_items(QUEUE, "ending", |items| {
            for (item, evidence) in items.iter_mut().zip([EVIDENCE, "evidence-run-2"]) {
                item.healing = Some(Healing {
                    stops: vec![StopEntry {
                        run: "run".to_string(),
                        task: "t1".to_string(),
                        at: "now".to_string(),
                        evidence: Some(format!("hosted/{evidence}")),
                    }],
                    count: 1,
                    depth: 1,
                    ..Healing::default()
                });
            }
            // Settled in the record without the eager release, as a crash before it leaves it.
            items[0].state = state;
            Ok(Some(()))
        })
        .await
        .unwrap();
    }

    #[gpui::test]
    async fn the_pass_releases_a_task_held_by_an_ended_fix_and_deletes_its_evidence(
        _cx: &mut gpui::TestAppContext,
    ) {
        for state in [ItemState::Done, ItemState::Closed] {
            let remote = Arc::new(FakeRemote::default());
            ended_fix(&remote, state).await;
            put_halted_for(&remote, "t1", "fixes#1");
            put_halted_for(&remote, "t2", "fixes#2");
            for name in [EVIDENCE, "evidence-run-2"] {
                remote.put(RecordKey::Hosted(name.to_string()), "run = \"x\"\n");
            }
            let settings = settings();
            // The queues the pass reads are the factory's: the fix queue while self-healing is on.
            let table = bongos_lanes_model::parse("schema = 1\n").unwrap();
            let names = PassQueueNames {
                fix_scope: false,
                links: pass_queues(false, &table, &[]),
                fix: fix_pass_queue(&settings.self_healing),
            };
            assert_eq!(names.read(), [QUEUE]);
            let options = PassOptions {
                engine: DISPATCHER_ENGINE.to_string(),
                report_only: false,
                now: NOW,
                settings,
                kinds: Vec::new(),
                task_ids: vec!["t1".to_string(), "t2".to_string()],
                repo: RepoRef::parse("owner/project").unwrap(),
                git_ref: "main".to_string(),
                call: CallOptions::default(),
                queues: names.read(),
                budget: false,
            };
            let forge = FakeForge::new();
            forge.default_runs_list(Ok(Vec::new()));
            let mut seams = HealthOnly(RemoteHealth(remote.clone()));

            let report = run_pass(
                &RemoteStore(remote.clone()),
                &*forge,
                &mut seams,
                &|_| Default::default(),
                &options,
            )
            .unwrap();

            assert!(
                released_by_fix(&remote, "t1"),
                "{state:?}: {:?}",
                report.seams.notes
            );
            assert_eq!(
                held_for(&remote, "t2"),
                Some("fixes#2".to_string()),
                "an item still open keeps its hold"
            );
            assert_eq!(remote.body(&RecordKey::Hosted(EVIDENCE.to_string())), None);
            assert!(
                remote
                    .body(&RecordKey::Hosted("evidence-run-2".to_string()))
                    .is_some(),
                "the open item's evidence is kept"
            );
            assert!(remote.body(&queue_key(QUEUE).unwrap()).is_some());
        }
    }

    /// The pass with the trigger step alone, as the hosted pass seams run it.
    struct TriggersOnly(crate::hosted_pass::PassTriggers);

    impl PassSeams for TriggersOnly {
        fn triggers(&mut self, input: &SeamInput) -> SeamReport {
            bongos_hosted::triggers::HostedTriggers {
                sweep: &mut *self.0.sweep,
                effects: &*self.0.effects,
            }
            .triggers(input)
        }
    }

    /// The claimed firing record of trigger `trigger`, claimed by run `run`.
    fn claimed_firing(remote: &FakeRemote, trigger: &str, run: u64) {
        let record = bongos_hosted::triggers::FiringRecord {
            trigger: trigger.to_string(),
            due: run,
            inputs: Default::default(),
            claimed: Some(bongos_hosted::triggers::FiringClaim {
                engine: "hosted-trigger-1".to_string(),
                run_id: run.to_string(),
            }),
        };
        remote.put(
            bongos_hosted::triggers::firing_key(&format!("{trigger}-{run}")),
            &record.to_toml_string(),
        );
    }

    /// One pass over `remote` whose lane runs list as `runs`, its trigger step made as the
    /// pass's factory makes it, with its stop gate.
    fn trigger_pass(
        remote: &Arc<FakeRemote>,
        runs: Vec<bongos_forge::RunInfo>,
        cx: &mut gpui::TestAppContext,
    ) {
        trigger_pass_with(remote, runs, true, cx);
    }

    /// [`trigger_pass`] with self-healing on or off.
    fn trigger_pass_with(
        remote: &Arc<FakeRemote>,
        runs: Vec<bongos_forge::RunInfo>,
        healing: bool,
        cx: &mut gpui::TestAppContext,
    ) {
        let mut hosted = HostedSettings::default();
        if healing {
            hosted.self_healing = SelfHealing::on_for_tests(QUEUE);
        }
        let request = crate::hosted_pass::PassTriggersRequest {
            project: "p".to_string(),
            engine: engine(DISPATCHER_ENGINE),
            state: remote.clone(),
            retry: RetryPolicy::default(),
            triggers_text: String::new(),
            queues_text: String::new(),
            tasks: Vec::new(),
            repositories: Vec::new(),
            self_healing: hosted.self_healing.clone(),
            unattended_approvals: false,
        };
        let triggers = cx.update(|cx| {
            let stops = crate::hosted_pass::pass_stop_gate(&request, cx);
            crate::hosted_pass::pass_triggers(
                request,
                crate::TriggerLimits::default(),
                Default::default(),
                Vec::new(),
                stops,
                cx.background_executor(),
            )
        });
        let options = PassOptions {
            engine: DISPATCHER_ENGINE.to_string(),
            report_only: false,
            now: NOW,
            settings: hosted,
            kinds: vec!["trigger".to_string()],
            task_ids: vec!["t1".to_string()],
            repo: RepoRef::parse("owner/project").unwrap(),
            git_ref: "main".to_string(),
            call: CallOptions::default(),
            queues: Vec::new(),
            budget: false,
        };
        let forge = FakeForge::new();
        forge.default_runs_list(Ok(runs));
        run_pass(
            &RemoteStore(remote.clone()),
            &*forge,
            &mut TriggersOnly(triggers),
            &|_| Default::default(),
            &options,
        )
        .unwrap();
    }

    // The pass files its own trigger run that ended failed as a stop, once, through the stop sink
    // and with `workflows.project_writes` on: not a success, not a run a task claim names (the
    // give-back files that one), and not again on the next pass, which no longer holds its claimed
    // firing record.
    #[gpui::test]
    fn the_pass_files_its_own_failed_trigger_run_once(cx: &mut gpui::TestAppContext) {
        let seen = crate::trigger_stops_tests::Seen::default();
        let asked = crate::trigger_stops_tests::set_recording_sink(&seen, cx);
        crate::trigger_stops_tests::set_project_writes(cx, true);
        let remote = Arc::new(FakeRemote::default());
        for run in [42, 43, 44] {
            claimed_firing(&remote, "nightly", run);
        }
        remote.put(
            RecordKey::Task("t1".to_string()),
            "lane = \"trigger-1\"\nengine = \"hosted-trigger-1\"\n\
             [run]\nrun_id = \"43\"\nattempt = 1\nurl = \"u\"\n",
        );
        let runs = vec![
            super::run(42, "completed", Some("failure")),
            super::run(43, "completed", Some("failure")),
            super::run(44, "completed", Some("success")),
        ];

        trigger_pass(&remote, runs.clone(), cx);
        let filed = seen.lock().unwrap().clone();
        assert_eq!(filed.len(), 1, "{filed:?}");
        assert_eq!(filed[0].run.as_deref(), Some("42"));
        assert_eq!(filed[0].class, crate::trigger_stops::TRIGGER_RUN_CLASS);
        assert_eq!(
            filed[0].source,
            bongos_hosted_model::healing::StopSource::Trigger {
                trigger: "nightly".to_string()
            }
        );
        assert_eq!(asked.lock().unwrap().as_slice(), ["p"]);
        assert_eq!(
            remote.body(&bongos_hosted::triggers::firing_key("nightly-42")),
            None,
            "the ended run's firing record is gone"
        );

        claimed_firing(&remote, "nightly", 45);
        trigger_pass(&remote, runs.clone(), cx);
        assert_eq!(seen.lock().unwrap().len(), 1, "filed once");

        // With `workflows.project_writes` off nothing is filed and no sink is asked for.
        crate::trigger_stops_tests::set_project_writes(cx, false);
        claimed_firing(&remote, "nightly", 46);
        let mut more = runs;
        more.push(super::run(46, "completed", Some("failure")));
        trigger_pass(&remote, more, cx);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(
            asked.lock().unwrap().len(),
            2,
            "the off pass asked for no sink"
        );
    }

    // With self-healing off the pass files nothing and asks for no sink.
    #[gpui::test]
    fn the_pass_with_self_healing_off_files_nothing(cx: &mut gpui::TestAppContext) {
        let seen = crate::trigger_stops_tests::Seen::default();
        let asked = crate::trigger_stops_tests::set_recording_sink(&seen, cx);
        crate::trigger_stops_tests::set_project_writes(cx, true);
        let remote = Arc::new(FakeRemote::default());
        claimed_firing(&remote, "nightly", 42);
        trigger_pass_with(
            &remote,
            vec![super::run(42, "completed", Some("failure"))],
            false,
            cx,
        );
        assert!(seen.lock().unwrap().is_empty());
        assert!(asked.lock().unwrap().is_empty());
    }

    /// Sets `pools.enabled` in the settings the trigger and dead-hold steps read.
    pub(crate) fn set_pools(cx: &mut gpui::TestAppContext, on: bool) {
        use gpui::BorrowAppContext as _;
        use settings::Settings as _;
        crate::trigger_stops_tests::set_project_writes(cx, false);
        cx.update(|cx| {
            if crate::PoolsSettings::try_get(cx).is_none() {
                crate::PoolsSettings::register(cx);
            }
            cx.update_global::<settings::SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.pools.get_or_insert_default().enabled = Some(on);
                });
            });
        });
    }

    /// A trigger step request over `remote` with `triggers_text` as its triggers file.
    fn triggers_request(
        remote: &Arc<FakeRemote>,
        triggers_text: String,
    ) -> crate::hosted_pass::PassTriggersRequest {
        crate::hosted_pass::PassTriggersRequest {
            project: "p".to_string(),
            engine: engine(DISPATCHER_ENGINE),
            state: remote.clone(),
            retry: RetryPolicy::default(),
            triggers_text,
            queues_text: String::new(),
            tasks: Vec::new(),
            repositories: Vec::new(),
            self_healing: SelfHealing::default(),
            unattended_approvals: false,
        }
    }

    /// The gated trigger step of `request`, with a known executable and sweep directory unless
    /// `headless` or `dir` is false; also whether the sweep directory was asked for.
    fn gated(
        request: crate::hosted_pass::PassTriggersRequest,
        headless: bool,
        dir: bool,
        cx: &mut gpui::TestAppContext,
    ) -> (
        bongos_hosted_model::parts::Gated<crate::hosted_pass::PassTriggers>,
        bool,
    ) {
        let asked = std::cell::Cell::new(false);
        let gated = cx.update(|cx| {
            crate::hosted_pass::gated_pass_triggers_with(
                request,
                headless.then(|| std::path::PathBuf::from("/opt/bongos/headless")),
                || {
                    asked.set(true);
                    dir.then(|| std::path::PathBuf::from("/state/trigger-sweep"))
                },
                cx,
            )
        });
        (gated, asked.get())
    }

    /// The triggers due in one sweep at `NOW` over the lane runs `runs`.
    fn due_in(
        triggers: &mut crate::hosted_pass::PassTriggers,
        runs: &[bongos_forge::RunInfo],
    ) -> Vec<(String, u64)> {
        triggers
            .sweep
            .due_in(&bongos_hosted::triggers::SweepInput {
                now: NOW,
                runs: Some(runs),
                own_runs: &Default::default(),
                claimed_runs: &Default::default(),
            })
            .unwrap()
            .into_iter()
            .map(|due| (due.name, due.due))
            .collect()
    }

    fn after_failure() -> String {
        crate::triggers_tests::file(&[crate::triggers_tests::entry(
            "after-failure",
            "{ run_ended = { result = \"failed\" } }",
            "{ workflow = \"check\" }",
            "",
        )])
    }

    // With `pools.enabled` off (or the pools settings not registered) the pass has no trigger
    // step, and neither the executable nor the sweep directory matters.
    #[gpui::test]
    fn with_pools_off_the_pass_has_no_trigger_step(cx: &mut gpui::TestAppContext) {
        use bongos_hosted_model::parts::Gate;
        let remote = Arc::new(FakeRemote::default());
        let (unregistered, asked) =
            gated(triggers_request(&remote, after_failure()), true, true, cx);
        assert_eq!(unregistered.gate(), Some(Gate::PoolsOff));
        assert!(!asked);

        set_pools(cx, false);
        let (off, asked) = gated(triggers_request(&remote, after_failure()), true, true, cx);
        assert_eq!(off.gate(), Some(Gate::PoolsOff));
        assert!(off.on().is_none(), "no trigger step");
        assert!(!asked, "the sweep directory is not asked for");
        let mark = crate::remote_triggers::trigger_key("after-failure").unwrap();
        assert!(remote.body(&mark).is_none());
    }

    // With pools on and no executable or no sweep directory the pass has no trigger step either,
    // and says which is missing.
    #[gpui::test]
    fn with_no_executable_or_sweep_dir_the_pass_has_no_trigger_step(cx: &mut gpui::TestAppContext) {
        use bongos_hosted_model::parts::Gate;
        set_pools(cx, true);
        let remote = Arc::new(FakeRemote::default());
        let (no_exe, asked) = gated(triggers_request(&remote, after_failure()), false, true, cx);
        assert_eq!(no_exe.gate(), Some(Gate::NoExecutable));
        assert!(!asked);
        let (no_dir, asked) = gated(triggers_request(&remote, after_failure()), true, false, cx);
        assert_eq!(no_dir.gate(), Some(Gate::NoSweepDir));
        assert!(asked);
    }

    // With pools on the trigger step is built and sweeps the triggers file: its first evaluation
    // records the runs ended so far, and a run that fails after it is due.
    #[gpui::test]
    fn with_pools_on_the_trigger_step_sweeps(cx: &mut gpui::TestAppContext) {
        set_pools(cx, true);
        let remote = Arc::new(FakeRemote::default());
        let (on, asked) = gated(triggers_request(&remote, after_failure()), true, true, cx);
        assert!(asked);
        let mut triggers = on.on().expect("the trigger step is on");
        let first = [super::run(10, "completed", Some("failure"))];
        assert!(due_in(&mut triggers, &first).is_empty());
        let runs = [
            super::run(10, "completed", Some("failure")),
            super::run(11, "completed", Some("failure")),
        ];
        assert_eq!(
            due_in(&mut triggers, &runs),
            [("after-failure".to_string(), 11)]
        );
    }

    // With no triggers file the trigger step is on and sweeps nothing.
    #[gpui::test]
    fn with_no_triggers_file_the_sweep_is_empty(cx: &mut gpui::TestAppContext) {
        set_pools(cx, true);
        let remote = Arc::new(FakeRemote::default());
        let (on, _) = gated(triggers_request(&remote, String::new()), true, true, cx);
        let mut triggers = on.on().expect("the trigger step is on");
        let runs = [super::run(10, "completed", Some("failure"))];
        assert!(due_in(&mut triggers, &runs).is_empty());
        assert!(due_in(&mut triggers, &runs).is_empty());
    }

    // With run reporting off a run that timed out ended automatically (`job-time-limit`): it is
    // not a stop. (Run reporting is on by default and files it; see
    // `a_timed_out_pass_run_is_filed_once`.)
    #[gpui::test]
    fn the_pass_does_not_file_a_timed_out_run(cx: &mut gpui::TestAppContext) {
        let seen = crate::trigger_stops_tests::Seen::default();
        crate::trigger_stops_tests::set_recording_sink(&seen, cx);
        crate::trigger_stops_tests::set_project_writes(cx, true);
        crate::trigger_stops_tests::set_run_reporting(cx, false);
        let remote = Arc::new(FakeRemote::default());
        claimed_firing(&remote, "nightly", 42);
        trigger_pass(
            &remote,
            vec![super::run(42, "completed", Some("timed_out"))],
            cx,
        );
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(
            remote.body(&bongos_hosted::triggers::firing_key("nightly-42")),
            None,
            "the timed-out run still ended its firing"
        );
    }

    fn claimed_task(remote: &FakeRemote, run: u64) {
        remote.put(
            RecordKey::Task("t1".to_string()),
            &format!(
                "lane = \"trigger-1\"\nengine = \"hosted-trigger-1\"\n\
                 [run]\nrun_id = \"{run}\"\nattempt = 1\nurl = \"u\"\n"
            ),
        );
    }

    // With run reporting on, a pass run at the job time limit is filed once as that stop, and a
    // second pass after the good filing files nothing.
    #[gpui::test]
    fn a_timed_out_pass_run_is_filed_once(cx: &mut gpui::TestAppContext) {
        let seen = crate::trigger_stops_tests::Seen::default();
        crate::trigger_stops_tests::set_recording_sink(&seen, cx);
        crate::trigger_stops_tests::set_project_writes(cx, true);
        crate::trigger_stops_tests::set_run_reporting(cx, true);
        let remote = Arc::new(FakeRemote::default());
        claimed_firing(&remote, "nightly", 42);
        let runs = vec![super::run(42, "completed", Some("timed_out"))];
        trigger_pass(&remote, runs.clone(), cx);
        let filed = seen.lock().unwrap().clone();
        assert_eq!(filed.len(), 1, "{filed:?}");
        assert_eq!(filed[0].reason, "job time limit reached");
        assert_eq!(filed[0].extra.subject.as_deref(), Some("hosted-run:42"));
        assert_eq!(
            remote.body(&bongos_hosted::triggers::firing_key("nightly-42")),
            None
        );
        trigger_pass(&remote, runs, cx);
        assert_eq!(seen.lock().unwrap().len(), 1, "a second pass files nothing");
    }

    // A sink that errs keeps the firing record, and the next pass files the run and deletes it.
    #[gpui::test]
    fn a_failed_filing_keeps_the_firing_record_until_it_is_filed(cx: &mut gpui::TestAppContext) {
        let seen = crate::trigger_stops_tests::Seen::default();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        crate::trigger_stops_tests::set_switch_sink(&seen, &fail, cx);
        crate::trigger_stops_tests::set_project_writes(cx, true);
        crate::trigger_stops_tests::set_run_reporting(cx, true);
        let remote = Arc::new(FakeRemote::default());
        claimed_firing(&remote, "nightly", 42);
        let runs = vec![super::run(42, "completed", Some("timed_out"))];
        let key = bongos_hosted::triggers::firing_key("nightly-42");
        trigger_pass(&remote, runs.clone(), cx);
        assert!(seen.lock().unwrap().is_empty());
        assert!(remote.body(&key).is_some(), "kept for the next pass");
        trigger_pass(&remote, runs.clone(), cx);
        assert!(remote.body(&key).is_some(), "kept while the sink errs");
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        trigger_pass(&remote, runs, cx);
        assert_eq!(seen.lock().unwrap().len(), 1);
        assert_eq!(remote.body(&key), None, "deleted once filed");
    }

    // With run reporting off a sink error keeps nothing: the firing record is deleted as before.
    #[gpui::test]
    fn a_failed_filing_keeps_nothing_with_run_reporting_off(cx: &mut gpui::TestAppContext) {
        let seen = crate::trigger_stops_tests::Seen::default();
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        crate::trigger_stops_tests::set_switch_sink(&seen, &fail, cx);
        crate::trigger_stops_tests::set_project_writes(cx, true);
        crate::trigger_stops_tests::set_run_reporting(cx, false);
        let remote = Arc::new(FakeRemote::default());
        claimed_firing(&remote, "nightly", 42);
        let runs = vec![super::run(42, "completed", Some("failure"))];
        trigger_pass(&remote, runs, cx);
        assert!(seen.lock().unwrap().is_empty());
        assert_eq!(
            remote.body(&bongos_hosted::triggers::firing_key("nightly-42")),
            None,
            "nothing is kept"
        );
    }

    // A trigger run a task claim names is filed with its task when it timed out, and not when it
    // failed otherwise.
    #[gpui::test]
    fn a_claimed_trigger_run_is_filed_only_at_the_time_limit(cx: &mut gpui::TestAppContext) {
        let seen = crate::trigger_stops_tests::Seen::default();
        crate::trigger_stops_tests::set_recording_sink(&seen, cx);
        crate::trigger_stops_tests::set_project_writes(cx, true);
        crate::trigger_stops_tests::set_run_reporting(cx, true);
        let remote = Arc::new(FakeRemote::default());
        claimed_firing(&remote, "nightly", 43);
        claimed_task(&remote, 43);
        trigger_pass(
            &remote,
            vec![super::run(43, "completed", Some("failure"))],
            cx,
        );
        assert!(seen.lock().unwrap().is_empty(), "the give-back files it");

        claimed_firing(&remote, "nightly", 44);
        claimed_task(&remote, 44);
        trigger_pass(
            &remote,
            vec![super::run(44, "completed", Some("timed_out"))],
            cx,
        );
        let filed = seen.lock().unwrap().clone();
        assert_eq!(filed.len(), 1, "{filed:?}");
        assert_eq!(filed[0].task.as_deref(), Some("t1"));
        assert_eq!(filed[0].extra.subject.as_deref(), Some("hosted-run:44"));
    }
}
