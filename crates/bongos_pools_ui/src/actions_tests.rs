//! Tests of the actions of pools, queues, triggers and hooks: on by default and hidden from the
//! palette (and toasting) while `pools.enabled` is off, `pool: release` asking and then freeing the
//! next waiter, the queue view's grouping, and the texts of the show actions. The clock is the
//! test's; nothing sleeps.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use bongos_engine_host::{EngineAccess, EngineAccesses};
use bongos_pools_model::{Claim, ClaimBy, Failure, ItemState, PoolKind};
use bongos_project_repo::ProjectRepo;
use chrono::{DateTime, Utc};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::{LastAsk, LastChoices, LastPrompt, LastToast};
use crate::lanes_sections_tests::{
    LANES, QUEUES, TRIGGERS, at, facts, item, jobs_facts, now, texts,
};
use crate::queue_view::{QueueData, QueueLine, queue_lines};
use crate::{
    ActionsClock, OFF_MESSAGE, PoolsToast, RELEASE_CHOICES, action_types, hook, init_palette,
    pool as pool_actions, queue, trigger,
};
use bongos_pools::PoolsSettings;
use bongos_pools::store_test_support::host;
use bongos_pools::test_support::{START, World, ask, lease, need, pool, watch};
use bongos_pools::test_support::{project_with, use_pools_settings};
use bongos_pools::triggers::{FiringKind, FiringResult, HistoryEntry, TriggerRecord};
use bongos_pools::{
    HoldFacts, effective_lines, holds_of, hook_show_text, next_slots, pools_dump_text,
    release_question, trigger_show_text,
};

const NAMES: &[&str] = &[
    "pool::Release",
    "pool::Dump",
    "queue::Show",
    "queue::Requeue",
    "queue::Push",
    "queue::Close",
    "queue::OpenRun",
    "queue::Refresh",
    "queue::ToggleItem",
    "trigger::Show",
    "trigger::Fire",
    "hook::Show",
];

fn set_enabled(cx: &mut gpui::App, enabled: bool) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content.pools.get_or_insert_default().enabled = Some(enabled);
        });
    });
}

fn palette_hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = cx
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"));
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

fn use_default_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        PoolsSettings::register(cx);
    });
}

// The default settings turn pools on, and the actions are in the palette then.
#[gpui::test]
fn pools_are_on_by_default_and_the_actions_are_hidden_while_off(cx: &mut TestAppContext) {
    cx.update(|cx| command_palette_hooks::init(cx));
    use_default_settings(cx);
    cx.update(|cx| assert!(PoolsSettings::get_global(cx).enabled));
    cx.update(init_palette);

    assert_eq!(NAMES.len(), action_types().len(), "every action is listed");
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows by default");
    }
    cx.update(|cx| set_enabled(cx, false));
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }
    cx.update(|cx| set_enabled(cx, true));
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows again while on");
    }
}

async fn pools_window<'a>(
    cx: &'a mut TestAppContext,
    repo: &ProjectRepo,
    machine: &Path,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        editor::init(cx);
        app_state
    });
    use_pools_settings(cx, machine, repo);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn dispatch(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn choices(cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| cx.global::<LastChoices>().0.clone())
}

fn prompt(cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| cx.global::<LastPrompt>().0.clone())
}

fn last_toast(cx: &mut VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.try_global::<LastToast>().map(|toast| toast.0.clone()))
}

// Dispatched by name while off, each action only says pools are off.
#[gpui::test]
async fn the_actions_toast_that_pools_are_off_while_off(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let machine = TempDir::new().unwrap();
    let repo = project_with(root.path(), &[]).await;
    let (workspace, cx) = pools_window(cx, &repo, machine.path()).await;
    cx.update(|_, cx| set_enabled(cx, false));
    let id = NotificationId::unique::<PoolsToast>();
    for name in [
        "pool::Release",
        "queue::Show",
        "queue::Push",
        "trigger::Show",
        "hook::Show",
    ] {
        workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
        dispatch(name, cx);
        assert_eq!(last_toast(cx).as_deref(), Some(OFF_MESSAGE), "{name}");
    }
}

// `pool: release` lists the holds, asks "Release <pool> held by <holder> for <time>? The holder
// keeps running." and frees the next waiter only after the person confirms; keeping the hold
// changes nothing.
#[gpui::test]
async fn pool_release_asks_and_then_frees_the_next_waiter(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo_root = TempDir::new().unwrap();
    let repo = project_with(repo_root.path(), &[]).await;
    let world = World::new();
    let a = world.project(
        cx,
        "p",
        host(1),
        vec![pool("db", PoolKind::Mutex, 1)],
        vec![],
    );
    let first = watch(cx, a.broker.acquire(ask("job-1", &[need("db")])));
    cx.run_until_parked();
    let held = lease(&first);
    let second = watch(cx, a.broker.acquire(ask("job-2", &[need("db")])));
    cx.run_until_parked();
    world.advance(cx, Duration::from_secs(90));

    let (_workspace, cx) = pools_window(cx, &repo, root.path()).await;
    let checks = bongos_pools::PoolsForChecks::new();
    checks.insert(a.broker.clone());
    let started = at("2023-11-14T22:13:20Z");
    assert_eq!(started.timestamp_millis(), START as i64);
    cx.update(|_, cx| {
        bongos_pools::host_commands::register(cx);
        bongos_pools::set_pools_for_checks_for_test(checks, cx);
        EngineAccesses::set("p", EngineAccess::Local(repo.clone()), cx);
        let later = started + chrono::Duration::seconds(90);
        cx.set_global(ActionsClock(Rc::new(move || later)));
    });

    dispatch("pool::Release", cx);
    let offered = choices(cx);
    assert_eq!(offered.len(), 1, "{offered:?}");
    assert!(
        offered[0].starts_with("db#") && offered[0].ends_with("held by holder job-1 for 1m"),
        "{offered:?}"
    );

    // Choosing the hold asks the question before anything is sent.
    dispatch("menu::Confirm", cx);
    assert_eq!(
        prompt(cx),
        "Release db held by holder job-1 for 1m? The holder keeps running."
    );
    assert_eq!(choices(cx), RELEASE_CHOICES);
    assert!(a.broker.tables().0.pools["db"].holds.len() == 1);
    assert!(second.borrow().is_none(), "the waiter still waits");

    // Keeping the hold sends nothing.
    cx.update(|window, cx| window.dispatch_action(Box::new(menu::SelectNext), cx));
    dispatch("menu::Confirm", cx);
    assert!(second.borrow().is_none(), "the waiter still waits");

    // Asking again and confirming the release frees the next waiter, in the same transaction.
    dispatch("pool::Release", cx);
    dispatch("menu::Confirm", cx);
    dispatch("menu::Confirm", cx);
    world.advance(cx, Duration::from_secs(2));
    let next = lease(&second);
    let (project, _) = a.broker.tables();
    assert_eq!(
        project.pools["db"]
            .holds
            .iter()
            .map(|hold| hold.holder.path.owner.0.as_str())
            .collect::<Vec<_>>(),
        ["job-2"]
    );
    assert!(last_toast(cx).unwrap().starts_with("released db#"));
    drop((held, next));
    world.advance(cx, Duration::from_secs(2));
}

#[test]
fn the_release_question_names_the_pool_the_holder_and_the_time() {
    let status = json!({ "pools": [{
        "name": "jobs",
        "holds": [
            { "id": "jobs#1", "holder": "release check", "since": 1_000_000u64 },
            { "id": "jobs#2", "holder": "lane build-1, job on Usage", "since": 1_400_000u64 },
        ],
    }, { "name": "gpu", "holds": [] }] });
    let holds = holds_of(&status, 1_000_000 + 5 * 3600 * 1000);
    assert_eq!(holds.len(), 2);
    assert_eq!(
        release_question(&holds[0]),
        "Release jobs held by release check for 5h? The holder keeps running."
    );
    assert_eq!(
        holds[1],
        HoldFacts {
            id: "jobs#2".to_string(),
            pool: "jobs".to_string(),
            holder: "lane build-1, job on Usage".to_string(),
            held: Duration::from_secs(5 * 3600 - 400),
        }
    );
    assert_eq!(
        holds[1].label(),
        "jobs#2  held by lane build-1, job on Usage for 4h 53m"
    );
}

// ---- the queue view ----

fn queue_item(seq: u64, state: ItemState, field: &str) -> bongos_pools_model::Item {
    let mut item = item("fixes", seq, state, "2026-03-01T08:30:00Z");
    item.fields.insert("test".to_string(), field.to_string());
    item
}

fn queue_data() -> QueueData {
    let mut open = queue_item(1, ItemState::Open, "cargo test");
    open.attempts = 1;
    open.failures = vec![Failure {
        attempt: 1,
        run: "0190run-one-aaaa".to_string(),
        reason: "tests failed\nsecond line".to_string(),
        at: "2026-03-01T09:00:00Z".to_string(),
    }];
    let mut claimed = queue_item(2, ItemState::Claimed, "cargo clippy");
    claimed.attempts = 2;
    claimed.claim = Some(Claim {
        by: ClaimBy::Lane("build-2".to_string()),
        run: "0190run-two-bbbb".to_string(),
        since: "2026-03-01T09:55:00Z".to_string(),
    });
    claimed.failures = vec![
        Failure {
            attempt: 1,
            run: "0190run-old-cccc".to_string(),
            reason: "timed out".to_string(),
            at: "2026-03-01T09:00:00Z".to_string(),
        },
        Failure {
            attempt: 2,
            run: "0190run-old-dddd".to_string(),
            reason: "no verdict".to_string(),
            at: "2026-03-01T09:30:00Z".to_string(),
        },
    ];
    QueueData {
        queue: "fixes".to_string(),
        items: vec![
            queue_item(4, ItemState::Done, "cargo fmt"),
            claimed,
            open,
            queue_item(3, ItemState::Open, "cargo doc"),
        ],
        max_attempts: 3,
        reasons: Default::default(),
        retry_rounds: None,
    }
}

// Items are grouped by state, in push order inside a group, each with its attempts, age, claim and
// last failure; only an expanded item lists every attempt's failure.
#[test]
fn the_queue_view_groups_items_by_state_and_expands_every_failure() {
    let data = queue_data();
    let lines = queue_lines(&data, now(), &BTreeSet::new());
    let texts: Vec<String> = lines
        .iter()
        .map(|line| match line {
            QueueLine::Header(text) => text.clone(),
            QueueLine::Item { text, .. } => text.clone(),
            QueueLine::Detail(text) => text.clone(),
        })
        .collect();
    assert_eq!(
        texts,
        [
            "open (2)",
            "#1  cargo test  attempts 1 of 3  age 1h 30m  last failure: tests failed",
            "#3  cargo doc  attempts 0 of 3  age 1h 30m",
            "claimed (1)",
            "#2  cargo clippy  attempts 2 of 3  age 1h 30m  claim lane build-2, run 0190run-, since 5m  last failure: no verdict",
            "done (1)",
            "#4  cargo fmt  attempts 0 of 3  age 1h 30m",
        ]
    );
    let QueueLine::Item { run, .. } = &lines[4] else {
        panic!("{:?}", lines[4])
    };
    assert_eq!(run.as_deref(), Some("0190run-two-bbbb"), "`o` opens it");

    let expanded = BTreeSet::from([2]);
    let lines = queue_lines(&data, now(), &expanded);
    let details: Vec<&str> = lines
        .iter()
        .filter_map(|line| match line {
            QueueLine::Detail(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(details.len(), 2, "{details:?}");
    assert!(details[0].contains("attempt 1") && details[0].contains("timed out"));
    assert!(details[1].contains("attempt 2") && details[1].contains("no verdict"));
}

// ---- the show actions' texts ----

fn entry(at: &str, kind: FiringKind, result: Option<FiringResult>) -> HistoryEntry {
    HistoryEntry {
        at: at.to_string(),
        firing: kind,
        slot: None,
        key: None,
        by: (kind == FiringKind::Manual).then(|| "kim".to_string()),
        run: None,
        result,
        note: None,
    }
}

#[test]
fn trigger_show_lists_each_trigger_with_its_next_slot_layer_last_firing_and_ten_firings() {
    let mut facts = facts();
    facts.texts = texts("", None, "", TRIGGERS);
    let history: Vec<HistoryEntry> = (0..12)
        .map(|index| {
            entry(
                &format!("2026-02-{:02}T03:00:00Z", index + 10),
                FiringKind::Scheduled,
                Some(FiringResult::Started {
                    run: format!("0190run{index:02}aaaaaaaa"),
                }),
            )
        })
        .chain([entry(
            "2026-03-01T03:00:00Z",
            FiringKind::Manual,
            Some(FiringResult::Skipped {
                why: "release already running".to_string(),
            }),
        )])
        .collect();
    facts.records.insert(
        "nightly".to_string(),
        TriggerRecord {
            last_fired: Some("2026-03-01T03:00:00Z".to_string()),
            last_result: Some(FiringResult::Skipped {
                why: "release already running".to_string(),
            }),
            history,
            ..TriggerRecord::default()
        },
    );
    let next = BTreeMap::from([(
        "nightly".to_string(),
        Some("2026-03-02T03:00:00Z".to_string()),
    )]);
    let text = trigger_show_text(&facts, Some(&next));
    assert!(
        text.contains("nightly\n  on: timer\n  action: run workflow release\n"),
        "{text}"
    );
    assert!(text.contains("  next 03:00 (definition)\n"), "{text}");
    assert!(
        text.contains("  last 7h ago, skipped: release already running\n"),
        "{text}"
    );
    assert!(
        text.contains("  last 10 firings, oldest first:\n"),
        "{text}"
    );
    let listed = text
        .lines()
        .filter(|line| line.starts_with("    2026-"))
        .count();
    assert_eq!(listed, 10, "{text}");
    assert!(
        !text.contains("2026-02-10T"),
        "the oldest are left out: {text}"
    );
    assert!(text.contains("2026-03-01T03:00:00Z  manual by kim: skipped: release already running"));
    assert!(text.contains("on-fixes\n  on: queue fixes\n"), "{text}");
    assert!(
        text.contains("  next: when it happens\n  never fired\n  no firings yet\n"),
        "{text}"
    );

    // With no writer's answer the next slot is worked out from the facts.
    assert!(trigger_show_text(&facts, None).contains("next 03:00 (definition)"));
    assert_eq!(
        next_slots(
            &json!({ "triggers": [{ "name": "a", "next_slot": null }, { "name": "b", "next_slot": "x" }] })
        ),
        BTreeMap::from([
            ("a".to_string(), None),
            ("b".to_string(), Some("x".to_string()))
        ])
    );
    let empty = trigger_show_text(&crate::lanes_sections_tests::facts(), None);
    assert_eq!(empty, "No trigger is declared.\n");
}

#[test]
fn hook_show_lists_each_lane_kinds_hooks_with_the_last_run_and_the_output_tail() {
    let mut facts = facts();
    facts.texts = texts("", Some(LANES), "", "");
    let records = BTreeMap::from([
        (
            "build-1/before_job".to_string(),
            bongos_pools::hooks::HookRecord {
                started: "2026-03-01T09:59:50Z".to_string(),
                ended: "2026-03-01T09:59:55Z".to_string(),
                exit: Some(3),
                timed_out: false,
                output_tail: "one\ntwo\nboom".to_string(),
            },
        ),
        (
            "docs-1/before_job".to_string(),
            bongos_pools::hooks::HookRecord {
                started: "2026-03-01T09:00:00Z".to_string(),
                ended: "2026-03-01T09:00:01Z".to_string(),
                exit: Some(0),
                timed_out: false,
                output_tail: String::new(),
            },
        ),
    ]);
    let text = hook_show_text(&facts, &records);
    assert_eq!(
        text,
        "lane kind build\n  before_job  lanes/hooks/pre\n    build-1: ran 5s ago, exit 3, took 5s\n      | one\n      | two\n      | boom\n  during_job  lanes/hooks/tick  every 15m\n    never ran\n\n"
    );
    assert_eq!(
        hook_show_text(&crate::lanes_sections_tests::facts(), &BTreeMap::new()),
        "No lane kind declares a hook.\n"
    );
}

#[test]
fn pool_dump_and_the_settings_lines_read_the_same_facts() {
    let facts = jobs_facts();
    let text = pools_dump_text(&facts);
    assert!(
        text.starts_with("pools as of 2026-03-01T10:00:00+00:00\n"),
        "{text}"
    );
    assert!(
        text.contains("jobs  rw  project  size n/a  2 held, 2 waiting\n"),
        "{text}"
    );
    assert_eq!(
        crate::actions::dump_path(Path::new("/logs")),
        Path::new("/logs/pools.txt")
    );

    let mut facts = crate::lanes_sections_tests::facts();
    facts.texts = texts(
        "schema = 1\n[[pool]]\nname = \"jobs\"\nkind = \"slots\"\nsize = 2\nmax_hold = \"4h\"\n[[pool]]\nname = \"db\"\nkind = \"mutex\"\n",
        None,
        QUEUES,
        TRIGGERS,
    );
    let lines = effective_lines("p", &facts, 3);
    assert_eq!(lines.project, "p");
    assert!(
        lines
            .pools
            .contains(&"jobs: max hold 4h (definition)".to_string()),
        "{lines:?}"
    );
    assert!(
        lines.pools.contains(&"db: no max hold".to_string()),
        "{lines:?}"
    );
    assert_eq!(
        lines.queues,
        [
            "fixes: 3 attempts (user setting queues.max_attempts)",
            "empty: 3 attempts (user setting queues.max_attempts)"
        ]
    );
    assert_eq!(lines.triggers.len(), 2);
    assert!(lines.triggers[0].contains("(definition)"), "{lines:?}");
    let _: DateTime<Utc> = now();
}

// Each of the four namespaces is dispatched by the name the keymap uses.
#[gpui::test]
fn every_action_is_registered_under_its_namespace(cx: &mut TestAppContext) {
    for name in NAMES {
        cx.update(|cx| assert!(cx.build_action(name, None).is_ok(), "{name}"));
    }
    let _ = (
        pool_actions::Release,
        queue::Show,
        trigger::Fire,
        hook::Show,
    );
}

fn set_links(cx: &mut gpui::App, on: bool) {
    bongos_pools::QueuesSettings::register(cx);
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content.queues.get_or_insert_default().links = Some(on);
        });
    });
}

/// Pushes onto `fixes` with one declared field, answering each line asked with the next of
/// `answers`; returns the questions asked and the payload the writer received.
async fn push_answering(
    links: bool,
    answers: &[&str],
    cx: &mut TestAppContext,
) -> (Vec<String>, serde_json::Value) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let machine = TempDir::new().unwrap();
    let repo = project_with(root.path(), &[]).await;
    let (workspace, cx) = pools_window(cx, &repo, machine.path()).await;
    let seen = Rc::new(std::cell::RefCell::new(Vec::<serde_json::Value>::new()));
    let log = seen.clone();
    cx.update(|_, cx| {
        set_links(cx, links);
        bongos_engine_host::HostCommands::register(
            bongos_pools::host_commands::QUEUE_NAMESPACE,
            Rc::new(move |payload, _, _: &mut gpui::App| {
                log.borrow_mut().push(payload);
                gpui::Task::ready(Ok(json!({ "message": "pushed" })))
            }),
            cx,
        );
        EngineAccesses::set("p", EngineAccess::Local(repo.clone()), cx);
    });
    let access = cx.update(|_, cx| EngineAccesses::get("p", cx).unwrap());
    let fields = vec![bongos_pools_model::ItemField {
        name: "goal".to_string(),
        ty: bongos_pools_model::FieldType::Text,
        optional: false,
    }];
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::ask_fields(
            access,
            "fixes".to_string(),
            fields,
            BTreeMap::new(),
            workspace,
            window,
            cx,
        );
    });
    let mut asked = Vec::new();
    for answer in answers {
        let then = cx.update(|_, cx| cx.global_mut::<LastAsk>().1.take());
        let Some(then) = then else { break };
        asked.push(cx.update(|_, cx| cx.global::<LastAsk>().0.clone()));
        let answer = answer.to_string();
        workspace.update_in(cx, |workspace, window, cx| {
            then(answer, workspace, window, cx)
        });
    }
    cx.run_until_parked();
    let leftover = cx.update(|_, cx| cx.global_mut::<LastAsk>().1.take().is_some());
    assert!(!leftover, "a question was left unanswered");
    let payloads = seen.borrow().clone();
    assert_eq!(payloads.len(), 1, "{payloads:?}");
    (asked, payloads[0].clone())
}

// While `queues.links` is on, the declared fields are followed by the optional before and after
// questions, and the answers reach the push as lists.
#[gpui::test]
async fn pushing_with_links_on_asks_before_and_after_after_the_fields(cx: &mut TestAppContext) {
    let (asked, payload) =
        push_answering(true, &["fix it", " #3, task-a ,, ", "fixes#7"], cx).await;
    assert_eq!(
        asked,
        [
            "Push to fixes: goal",
            "Push to fixes: before (optional, comma-separated)",
            "Push to fixes: after (optional, comma-separated)",
        ]
    );
    assert_eq!(payload["fields"], json!({ "goal": "fix it" }));
    assert_eq!(payload["before"], json!(["#3", "task-a"]));
    assert_eq!(payload["after"], json!(["fixes#7"]));
}

// While `queues.links` is off only the declared fields are asked and the push has no links.
#[gpui::test]
async fn pushing_with_links_off_asks_only_the_fields(cx: &mut TestAppContext) {
    let (asked, payload) = push_answering(false, &["fix it"], cx).await;
    assert_eq!(asked, ["Push to fixes: goal"]);
    assert_eq!(payload["fields"], json!({ "goal": "fix it" }));
    assert!(payload.get("before").is_none() && payload.get("after").is_none());
}

// An empty answer sends no list under its key.
#[gpui::test]
async fn an_empty_links_answer_sends_no_list(cx: &mut TestAppContext) {
    let (_, payload) = push_answering(true, &["fix it", "", "fixes#7"], cx).await;
    assert!(payload.get("before").is_none(), "{payload}");
    assert_eq!(payload["after"], json!(["fixes#7"]));
}

#[gpui::test]
async fn an_empty_after_answer_sends_no_after_list(cx: &mut TestAppContext) {
    let (_, payload) = push_answering(true, &["fix it", "#3", " , "], cx).await;
    assert_eq!(payload["before"], json!(["#3"]));
    assert!(payload.get("after").is_none(), "{payload}");
}
