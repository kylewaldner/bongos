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
            })
            .unwrap()
    };

    // A listing cut short judges nothing and records nothing.
    assert!(
        sweep
            .due_in(&SweepInput { now: 1, runs: None })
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

// While self-healing is on the pass also reads the fix queue (`[self_healing] queue`), for the
// health step's releases, links on or off; off, it reads no queue it did not read before.
#[test]
fn the_pass_reads_the_fix_queue_only_while_self_healing_is_on() {
    use bongos_hosted_model::SelfHealing;
    use bongos_lanes::github_host::PassQueueNames;
    let table = bongos_lanes_model::parse(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n\
         pulls = { queue = \"fixes\", workflow = \"fix\" }\n",
    )
    .unwrap();
    let hosted = ["build".to_string()];
    let names = |links: bool, healing: &SelfHealing| PassQueueNames {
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
