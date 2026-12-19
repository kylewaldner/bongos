use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use bongos_hosted::checkouts::Repository;
use bongos_hosted::dispatch::PassWrite;
use bongos_hosted::triggers::{DueTrigger, TipClaim, TriggerAction, TriggerEffects, TriggerSweep};
use bongos_hosted::triggers::{FiringRecord, firing_key};
use bongos_project_repo_model::authority::RetryPolicy;
use chrono::{DateTime, Utc};

use crate::hosted_pass::{PassEffects, PassSweep, TipAsk, declared_repository_in, push_remote_for};
use crate::remote_queues::RemoteQueueStore;
use crate::remote_test_support::{Clock, FakeRemote, InstantWaiter, engine};
use crate::remote_triggers::{RemoteTriggerMarks, TriggerMark, trigger_key};
use crate::trigger_push::PushRemote;
use crate::triggers_tests::{base, entry, file, hours, minutes, nightly, utc_zone};

/// Answers the tips it was given, one per ask, and counts the asks.
struct FakeTips {
    answers: VecDeque<Result<Option<String>, String>>,
    asked: Arc<std::sync::atomic::AtomicU32>,
}

impl TipAsk for FakeTips {
    fn tip(&mut self, _remote: &PushRemote, _branch: &str) -> Result<Option<String>, String> {
        self.asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.answers.pop_front().unwrap_or(Ok(None))
    }
}

struct Bench {
    remote: Arc<FakeRemote>,
    marks: Arc<RemoteTriggerMarks>,
    effects: PassEffects,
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
            },
            marks,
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
            }),
            tolerance_minutes: 30,
            zone: utc_zone(),
        };
        (sweep, asked)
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
            "{ push = { queue = \"inbox\", fields = { text = \"literal:look at it\" } } }",
            "",
        )
    );
    let mut sweep = bench.sweep(&triggers, Vec::new());
    let due = sweep.due(seconds(base() + hours(3) + minutes(1))).unwrap();
    let TriggerAction::QueuePush { queue, fields } = &due[0].action else {
        panic!("{:?}", due[0].action);
    };
    assert_eq!(queue, "inbox");
    bench.effects.push_queue("feed", queue, fields).unwrap();
    let view = smol::block_on(bench.effects.queues.view("inbox")).unwrap();
    assert_eq!(view.items.len(), 1);
    assert_eq!(view.items[0].item.fields["text"], "look at it");
    assert_eq!(view.items[0].item.pushed.by, "trigger feed");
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
