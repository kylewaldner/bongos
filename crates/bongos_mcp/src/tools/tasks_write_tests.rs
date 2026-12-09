//! `create_task` and `update_task_stage` against a real `WorkStore` over a temporary directory.
//! The store reads and writes with `std::fs`, so these use `RealFs` with parking allowed; they wait
//! on store events and write results, never on timers.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use ::fs::RealFs;
use bongos_mcp_model::{Clock, LogEntry, Scope, SessionIdentity, SessionKind, TOOLS};
use bongos_work::{WorkDirs, WorkSettings, WorkStore, WorkStoreEvent};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{TaskFile, TodoState, layout, read_task};
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::tasks_write::{BatchHook, ONEOFF_ACTIVITY, PLAN_REF_KEY};
use super::{CallReply, ToolHost};
use crate::McpLog;

/// 2026-11-30T10:13:20Z, the injected time of every call.
pub(super) const NOW: i64 = 1_796_033_600_000;

pub(super) struct FixedClock(i64);

impl Clock for FixedClock {
    fn now_millis(&self) -> i64 {
        self.0
    }
}

const TODOS: &str = "\n[[todos]]\nname = \"implement\"\nrole = \"produces-branch\"\nstate = \"open\"\n\
                     \n[[todos]]\nname = \"review\"\nstate = \"open\"\n\
                     \n[[todos]]\nname = \"ship\"\nrole = \"ships\"\nstate = \"open\"\n";

pub(super) fn task_toml(id: &str, goal: &str, keys: &str, todos: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2026-11-08T10:00:00Z\n{keys}{todos}"
    )
}

pub(super) fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// The project `alpha` (id `proj-a`, top group `g-a`) with nothing under it; returns its dir.
fn empty_project(root: &Path) -> PathBuf {
    let dir = layout::project_dir(root, "alpha");
    write(
        &layout::project_file(&dir),
        "schema = 1\nid = \"proj-a\"\ntitle = \"Alpha\"\n",
    );
    write(&layout::task_file(&dir), &task_toml("g-a", "Alpha", "", ""));
    dir
}

/// `alpha` with the leaf `t-1` (backfill), the leaf `t-2` (review) after `t-1`, and the group
/// `t-5` (reports) holding `t-6`. Returns the directories of `t-1` and `t-2`.
pub(super) fn project(root: &Path) -> (PathBuf, PathBuf) {
    let top = empty_project(root);
    let t1 = layout::child_dir(&top, "backfill");
    write(
        &layout::task_file(&t1),
        &task_toml("t-1", "Backfill", "", TODOS),
    );
    let t2 = layout::child_dir(&top, "review");
    write(
        &layout::task_file(&t2),
        &task_toml(
            "t-2",
            "Review it",
            "after = [{ task = \"backfill\", unblock = \"merged\" }]\n",
            TODOS,
        ),
    );
    let t5 = layout::child_dir(&top, "reports");
    write(
        &layout::task_file(&t5),
        &task_toml("t-5", "Reports", "", ""),
    );
    let t6 = layout::child_dir(&t5, "monthly");
    write(
        &layout::task_file(&t6),
        &task_toml("t-6", "Monthly", "", TODOS),
    );
    (t1, t2)
}

fn identity(id: &str, kind: SessionKind, task: Option<&str>) -> SessionIdentity {
    SessionIdentity {
        id: id.into(),
        kind,
        project: Some("proj-a".into()),
        task: task.map(Into::into),
        label: format!("{id} chat"),
    }
}

pub(super) fn chat(id: &str, task: Option<&str>) -> SessionIdentity {
    identity(
        id,
        SessionKind::Chat {
            chat_id: format!("chat-{id}"),
        },
        task,
    )
}

pub(super) fn step(task: &str) -> SessionIdentity {
    identity(
        "s",
        SessionKind::Step {
            run: "r1".into(),
            node: "n1".into(),
            workflow: "w".into(),
            scope: Scope::Task,
        },
        Some(task),
    )
}

pub(super) struct Harness {
    _temp: TempDir,
    pub(super) root: PathBuf,
    pub(super) store: Entity<WorkStore>,
    pub(super) host: Entity<ToolHost>,
}

pub(super) async fn harness(cx: &mut TestAppContext, seed: impl FnOnce(&Path)) -> Harness {
    let temp = TempDir::new().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    seed(&root);
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        WorkSettings::register(cx);
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.clone());
    let store = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    let (loaded, wait) = smol::channel::unbounded();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&store, move |_, event, _| {
            if matches!(event, WorkStoreEvent::Changed) {
                loaded.try_send(()).ok();
            }
        })
    });
    while store.read_with(cx, |store, _| store.snapshot().is_none()) {
        wait.recv().await.unwrap();
    }
    let host = cx.new(|_| ToolHost::new(store.clone(), Arc::new(FixedClock(NOW))));
    Harness {
        _temp: temp,
        root,
        store,
        host,
    }
}

fn start_call(
    cx: &mut TestAppContext,
    host: &Entity<ToolHost>,
    who: &SessionIdentity,
    tool: &str,
    arguments: Value,
) -> gpui::Task<CallReply> {
    let spec = TOOLS.iter().find(|spec| spec.name == tool).unwrap();
    host.update(cx, |host, cx| {
        host.call(who.clone(), json!(1), spec, arguments, cx)
    })
}

fn result_of(reply: &CallReply) -> Result<Value, String> {
    let line: Value = serde_json::from_str(&reply.line).unwrap();
    let result = &line["result"];
    if result["isError"] == true {
        Err(result["content"][0]["text"].as_str().unwrap().to_string())
    } else {
        Ok(result["structuredContent"].clone())
    }
}

pub(super) async fn call(
    cx: &mut TestAppContext,
    host: &Entity<ToolHost>,
    who: &SessionIdentity,
    tool: &str,
    arguments: Value,
) -> (Result<Value, String>, LogEntry) {
    let reply = start_call(cx, host, who, tool, arguments).await;
    (result_of(&reply), reply.entry)
}

pub(super) fn snapshot(cx: &mut TestAppContext, store: &Entity<WorkStore>) -> Arc<WorkTree> {
    store.read_with(cx, |store, _| store.snapshot().unwrap())
}

fn on_disk(dir: &Path) -> TaskFile {
    read_task(&layout::task_file(dir)).unwrap()
}

/// Every `task.toml` under `root`, with its bytes.
fn all_task_files(root: &Path) -> Vec<(PathBuf, String)> {
    fn walk(dir: &Path, out: &mut Vec<(PathBuf, String)>) {
        let Ok(read) = fs::read_dir(dir) else {
            return;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if path.file_name().is_some_and(|name| name == "task.toml") {
                out.push((path.clone(), fs::read_to_string(&path).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, &mut out);
    out.sort();
    out
}

fn states(file: &TaskFile) -> Vec<TodoState> {
    file.todos.iter().map(|todo| todo.state).collect()
}

#[gpui::test]
async fn create_task_in_an_empty_project_makes_a_one_off(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        empty_project(root);
    })
    .await;
    let who = chat("a", None);
    let (result, entry) = call(
        cx,
        &h.host,
        &who,
        "create_task",
        json!({ "title": "Write the spec", "plan_ref": "PLAN.md#step-2" }),
    )
    .await;
    let output = result.unwrap();
    let id = output["task"]["id"].as_str().unwrap().to_string();
    assert_eq!(output["task"]["title"], "Write the spec");
    assert_eq!(output["task"]["project"], "proj-a");
    assert!(!entry.flags.override_);

    let tree = snapshot(cx, &h.store);
    let task = tree.task_by_id(&id).unwrap();
    let file = task.file.as_ref().unwrap();
    assert_eq!(file.activity.as_deref(), Some(ONEOFF_ACTIVITY));
    assert_eq!(
        file.extra
            .get(PLAN_REF_KEY)
            .and_then(|value| value.as_str()),
        Some("PLAN.md#step-2")
    );
    // The one-off sits in the project's activity group, and the chat is its author.
    let group = tree.parent_of(&id).unwrap();
    assert_eq!(output["task"]["parent"], json!(group.id()));
    assert_eq!(
        tree.parent_of(group.id().unwrap()).unwrap().id(),
        Some("g-a")
    );
    let created = file.history.last().unwrap();
    assert_eq!(created.event, "created");
    // The author is the chat's name (the session's label).
    assert_eq!(created.by, "a chat");
    assert_eq!(created.at.to_string(), "2026-11-30T10:13:20Z");
    assert_eq!(on_disk(&task.dir), *file);
}

#[gpui::test]
async fn create_task_with_a_non_sibling_dependency_writes_nothing(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let before = all_task_files(&h.root);
    // A chat on the leaf t-1 creates beside it; t-6 sits under t-5, so it is no sibling.
    let who = chat("a", Some("t-1"));
    let (result, _) = call(
        cx,
        &h.host,
        &who,
        "create_task",
        json!({ "title": "Export", "depends_on": ["t-1", "t-6"] }),
    )
    .await;
    let error = result.unwrap_err();
    assert!(
        error.contains("`t-6` is not a sibling") && error.contains("nothing was created"),
        "{error}"
    );
    assert_eq!(all_task_files(&h.root), before);

    // Siblings are fine: the edge joins t-1 and the new task.
    let (result, _) = call(
        cx,
        &h.host,
        &who,
        "create_task",
        json!({ "title": "Export", "depends_on": ["t-1"] }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["task"]["parent"], "g-a");
    assert_eq!(output["task"]["dependencies"], json!(["t-1"]));
    assert_eq!(all_task_files(&h.root).len(), before.len() + 1);
}

#[gpui::test]
async fn blocked_task_to_review_is_refused_naming_the_dependency(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let before = all_task_files(&h.root);
    let who = chat("a", Some("t-2"));
    let (result, entry) = call(
        cx,
        &h.host,
        &who,
        "update_task_stage",
        json!({ "stage": "review" }),
    )
    .await;
    let error = result.unwrap_err();
    assert!(
        error.starts_with("`t-2` waits on `t-1`, which is ")
            && error.ends_with("; finish it or, from a chat, pass override_dependencies"),
        "{error}"
    );
    assert!(!entry.flags.override_);
    assert_eq!(entry.error.as_deref(), Some(error.as_str()));
    assert_eq!(all_task_files(&h.root), before);
}

#[gpui::test]
async fn override_from_a_chat_moves_the_task_and_is_recorded(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let who = chat("a", Some("t-2"));
    let (result, entry) = call(
        cx,
        &h.host,
        &who,
        "update_task_stage",
        json!({ "stage": "review", "override_dependencies": true }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["task"]["id"], "t-2");
    assert!(entry.flags.override_);
    assert_eq!(entry.tool.as_deref(), Some("update_task_stage"));
    assert_eq!(entry.session.kind, "chat");

    // The log keeps the mark.
    let logs = TempDir::new().unwrap();
    let (log, _events) = McpLog::open(logs.path(), Arc::new(FixedClock(NOW)));
    log.record(entry);
    assert!(log.entries()[0].flags.override_);

    let tree = snapshot(cx, &h.store);
    let file = tree.task_by_id("t-2").unwrap().file.clone().unwrap();
    assert_eq!(
        states(&file),
        [TodoState::Done, TodoState::Open, TodoState::Open]
    );
    let events: Vec<(&str, &str)> = file
        .history
        .iter()
        .map(|entry| (entry.event.as_str(), entry.by.as_str()))
        .collect();
    assert_eq!(
        events,
        [
            ("todo done", "a chat"),
            ("dependencies overridden by chat a chat", "a chat"),
        ]
    );
}

#[gpui::test]
async fn override_from_a_step_is_refused(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let before = all_task_files(&h.root);
    let (result, entry) = call(
        cx,
        &h.host,
        &step("t-2"),
        "update_task_stage",
        json!({ "stage": "review", "override_dependencies": true }),
    )
    .await;
    assert_eq!(result.unwrap_err(), "override is only for chats");
    assert!(!entry.flags.override_);
    assert_eq!(entry.session.kind, "step");
    assert_eq!(all_task_files(&h.root), before);
}

#[gpui::test]
async fn a_failure_mid_batch_leaves_every_todo_as_it_was(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let t1 = layout::child_dir(&layout::project_dir(&h.root, "alpha"), "backfill");
    let before = on_disk(&t1);
    // The second completion of the first batch fails once, as a disk hiccup would.
    let runs = Arc::new(AtomicUsize::new(0));
    let hook: BatchHook = {
        let runs = runs.clone();
        Arc::new(move |step| {
            if step == 1 && runs.fetch_add(1, Ordering::SeqCst) == 0 {
                Err("disk hiccup".to_string())
            } else {
                Ok(())
            }
        })
    };
    h.host.update(cx, |host, _| host.set_batch_hook(Some(hook)));
    let who = chat("a", Some("t-1"));
    let (result, _) = call(
        cx,
        &h.host,
        &who,
        "update_task_stage",
        json!({ "stage": "done" }),
    )
    .await;
    assert_eq!(result.unwrap_err(), "disk hiccup");
    assert_eq!(on_disk(&t1), before);
    assert_eq!(states(&before), [TodoState::Open; 3]);

    // Once the failure has passed, the same call completes all three in one change.
    let (result, _) = call(
        cx,
        &h.host,
        &who,
        "update_task_stage",
        json!({ "stage": "done" }),
    )
    .await;
    result.unwrap();
    let after = on_disk(&t1);
    assert_eq!(states(&after), [TodoState::Done; 3]);
    assert_eq!(after.history.len(), before.history.len() + 3);
    assert_eq!(h.store.read_with(cx, |store, _| store.stats().writes), 1);
}

#[gpui::test]
async fn two_sessions_creating_at_once_both_land(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        empty_project(root);
    })
    .await;
    let first = start_call(
        cx,
        &h.host,
        &chat("a", None),
        "create_task",
        json!({ "title": "First" }),
    );
    let second = start_call(
        cx,
        &h.host,
        &chat("b", None),
        "create_task",
        json!({ "title": "Second" }),
    );
    let (first, second) = smol::future::zip(first, second).await;
    let first = result_of(&first).unwrap();
    let second = result_of(&second).unwrap();
    let ids = [
        first["task"]["id"].as_str().unwrap().to_string(),
        second["task"]["id"].as_str().unwrap().to_string(),
    ];
    assert_ne!(ids[0], ids[1]);
    // Both are one-offs in the same activity group, each by its own chat.
    assert_eq!(first["task"]["parent"], second["task"]["parent"]);
    let tree = snapshot(cx, &h.store);
    for (id, by) in ids.iter().zip(["a chat", "b chat"]) {
        let task = tree.task_by_id(id).unwrap();
        assert_eq!(task.file.as_ref().unwrap().history[0].by, by);
        assert_eq!(on_disk(&task.dir), *task.file.as_ref().unwrap());
    }
}

#[gpui::test]
async fn update_task_stage_racing_a_hand_edit_keeps_both(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let t1 = layout::child_dir(&layout::project_dir(&h.root, "alpha"), "backfill");
    // The first run of the batch finds the task edited by hand after the snapshot was taken.
    let runs = Arc::new(AtomicUsize::new(0));
    let hook: BatchHook = {
        let runs = runs.clone();
        let path = layout::task_file(&t1);
        Arc::new(move |step| {
            if step == 0 && runs.fetch_add(1, Ordering::SeqCst) == 0 {
                fs::write(&path, task_toml("t-1", "Backfill by hand", "", TODOS))
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })
    };
    h.host.update(cx, |host, _| host.set_batch_hook(Some(hook)));
    let (result, _) = call(
        cx,
        &h.host,
        &chat("a", Some("t-1")),
        "update_task_stage",
        json!({ "stage": "review" }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["task"]["title"], "Backfill by hand");
    assert_eq!(runs.load(Ordering::SeqCst), 2, "the batch ran again");
    let file = on_disk(&t1);
    assert_eq!(file.goal, "Backfill by hand", "the hand edit is kept");
    assert_eq!(
        states(&file),
        [TodoState::Done, TodoState::Open, TodoState::Open]
    );
    let stats = h.store.read_with(cx, |store, _| store.stats());
    assert_eq!((stats.retries, stats.writes), (1, 1));
}

#[gpui::test]
async fn a_step_cannot_write_outside_its_scope(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let before = all_task_files(&h.root);
    // The step runs on t-1; t-6 sits under another group.
    let who = step("t-1");
    let (result, entry) = call(
        cx,
        &h.host,
        &who,
        "update_task_stage",
        json!({ "task": "t-6", "stage": "done" }),
    )
    .await;
    let error = result.unwrap_err();
    assert_eq!(entry.error.as_deref(), Some(error.as_str()));
    assert_eq!(all_task_files(&h.root), before);

    let (result, _) = call(
        cx,
        &h.host,
        &who,
        "create_task",
        json!({ "title": "Elsewhere", "parent": "t-5" }),
    )
    .await;
    result.unwrap_err();
    assert_eq!(all_task_files(&h.root), before);
}

#[gpui::test]
async fn create_task_from_a_chat_on_a_group_goes_under_it(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (result, _) = call(
        cx,
        &h.host,
        &chat("a", Some("t-5")),
        "create_task",
        json!({ "title": "Quarterly" }),
    )
    .await;
    let output = result.unwrap();
    assert_eq!(output["task"]["parent"], "t-5");
    let id = output["task"]["id"].as_str().unwrap();
    let tree = snapshot(cx, &h.store);
    assert_eq!(tree.parent_of(id).unwrap().id(), Some("t-5"));
}

#[gpui::test]
async fn create_task_with_start_creates_the_task_first(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        empty_project(root);
    })
    .await;
    let before = all_task_files(&h.root).len();
    let (result, _) = call(
        cx,
        &h.host,
        &chat("a", None),
        "create_task",
        json!({ "title": "Started", "start": true }),
    )
    .await;
    // The test project has no repository, so the worktree step may be refused; the task is
    // written either way, and a refusal says so.
    match result {
        Ok(output) => {
            assert_eq!(output["task"]["title"], "Started");
            assert!(output.get("after_start").is_some());
        }
        Err(message) => assert!(
            message.contains("was created, but its worktree was not"),
            "{message}"
        ),
    }
    // The task's file and its activity group's.
    assert_eq!(all_task_files(&h.root).len(), before + 2);
}

#[gpui::test]
async fn session_kinds_are_recorded_as_the_right_authors(cx: &mut TestAppContext) {
    use bongos_work_model::author::AuthorKind;
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let manual = identity("m", SessionKind::Manual, Some("t-1"));
    let authors = h.host.read_with(cx, |host, _| {
        [
            host.write_context(&chat("a", Some("t-1"))),
            host.write_context(&step("t-1")),
            host.write_context(&manual),
        ]
    });
    let [chat_ctx, step_ctx, manual_ctx] = authors;
    assert_eq!(chat_ctx.author.kind(), AuthorKind::Agent);
    assert_eq!(chat_ctx.author.chat.as_deref(), Some("chat-a"));
    assert_eq!(chat_ctx.by, "a chat");
    assert_eq!(step_ctx.author.kind(), AuthorKind::Workflow);
    assert_eq!(step_ctx.author.run.as_deref(), Some("r1"));
    assert_eq!(step_ctx.author.step.as_deref(), Some("n1"));
    assert_eq!(step_ctx.by, "w");
    assert_eq!(manual_ctx.author.kind(), AuthorKind::Agent);
    assert_eq!(manual_ctx.by, "manual");

    // A step's write lands in the history under the workflow's name.
    let (result, _) = call(
        cx,
        &h.host,
        &step("t-1"),
        "update_task_stage",
        json!({ "stage": "review" }),
    )
    .await;
    result.unwrap();
    let tree = snapshot(cx, &h.store);
    let file = tree.task_by_id("t-1").unwrap().file.clone().unwrap();
    assert_eq!(file.history.last().unwrap().by, "w");
}

#[gpui::test]
async fn an_override_with_no_blocking_dependency_adds_no_history_line(cx: &mut TestAppContext) {
    let h = harness(cx, |root| {
        project(root);
    })
    .await;
    let (result, _) = call(
        cx,
        &h.host,
        &chat("a", Some("t-1")),
        "update_task_stage",
        json!({ "stage": "review", "override_dependencies": true }),
    )
    .await;
    result.unwrap();
    let tree = snapshot(cx, &h.store);
    let file = tree.task_by_id("t-1").unwrap().file.clone().unwrap();
    assert!(
        file.history
            .iter()
            .all(|entry| !entry.event.starts_with("dependencies overridden")),
    );

    // A refused override leaves the log flag off.
    let (result, entry) = call(
        cx,
        &h.host,
        &chat("a", Some("t-5")),
        "update_task_stage",
        json!({ "stage": "done", "override_dependencies": true }),
    )
    .await;
    result.unwrap_err();
    assert!(!entry.flags.override_);
}
