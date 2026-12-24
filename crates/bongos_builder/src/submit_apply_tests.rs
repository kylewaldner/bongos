//! `propose_tasks` calls that apply on their own (or wait) through the builder's auto-apply queue,
//! over a temporary work tree read by the real store and watched by its real watcher (the harness
//! of the view's tests). The chats are given by [`crate::later::TestChats`].

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::Result;
use bongos_mcp_model::{
    ProposalStatus, ProposeTasksInput, ProposeTasksOutput, SessionIdentity, SessionKind,
};
use bongos_work::WorkStore;
use futures::channel::oneshot;
use gpui::{TestAppContext, VisualTestContext};
use serde_json::{Value, json};

use crate::later::{AGENT, FailAutoApply, Later, Status};
use crate::later_tests::{
    agent_history, attempts, has_goal, last_toast, reasons, set_chats, settled, status, toggle,
    wait_reason,
};
use crate::submit::{ProposalFs, StoreFs, submit_on};
use crate::view_tests::{harness, set_settings_in, snapshot, task_toml, wait_for_in, write};

fn chat(id: &str, task: &str) -> SessionIdentity {
    SessionIdentity {
        id: format!("session {id}"),
        kind: SessionKind::Chat {
            chat_id: id.to_string(),
        },
        project: None,
        task: Some(task.to_string()),
        label: format!("{id} label"),
    }
}

/// A proposal for the task `root` (`label`, `goal`) adding the leaf `child`.
fn adding(root: (&str, &str, &str), child: &str, why: &str) -> ProposeTasksInput {
    let (id, label, goal) = root;
    let value: Value = json!({
        "task": id,
        "why": why,
        "root": {
            "label": label,
            "goal": goal,
            "children": [{ "label": child, "goal": format!("Do {child}"), "result": "it in code" }],
        },
    });
    serde_json::from_value(value).unwrap()
}

fn billing(child: &str, why: &str) -> ProposeTasksInput {
    adding(("b", "billing", "Billing"), child, why)
}

/// `propose_tasks` for `identity` on the store's tree, over `fs`.
fn call_on<F: ProposalFs + 'static>(
    cx: &mut VisualTestContext,
    fs: impl FnOnce(StoreFs) -> F,
    identity: SessionIdentity,
    input: ProposeTasksInput,
) -> gpui::Task<Result<ProposeTasksOutput, String>> {
    cx.update(|_, cx| {
        let store = WorkStore::global(cx).unwrap();
        let tree = store.read(cx).snapshot().unwrap();
        let fs = fs(StoreFs(store.read(cx).fs()));
        submit_on(fs, &tree, identity, input, cx)
    })
}

fn call(
    cx: &mut VisualTestContext,
    identity: SessionIdentity,
    input: ProposeTasksInput,
) -> gpui::Task<Result<ProposeTasksOutput, String>> {
    call_on(cx, |fs| fs, identity, input)
}

/// The answer and the file of a call that waits for `reason`, shown on `task` as "needs you".
async fn waits(
    cx: &mut VisualTestContext,
    output: ProposeTasksOutput,
    task: &str,
    reason: &str,
) -> PathBuf {
    assert_eq!(output.status, ProposalStatus::Pending, "{output:?}");
    assert_eq!(output.reason.as_deref(), Some(reason));
    let path = PathBuf::from(&output.path);
    let shown = format!("proposal {} pending: {reason}", output.proposal);
    wait_reason(cx, task, &shown).await;
    settled(cx, &path).await;
    assert_eq!(reasons(cx, task), [shown]);
    assert_eq!(attempts(cx), 0);
    path
}

#[gpui::test]
async fn submit_inside_the_chats_subtree_applies_and_names_the_chat(cx: &mut TestAppContext) {
    let (_h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);

    let output = call(cx, chat("c1", "b"), billing("helper", "found more work"))
        .await
        .unwrap();
    assert_eq!(output.status, ProposalStatus::Applied, "{output:?}");
    assert_eq!(output.reason, None);
    assert_eq!(output.proposal, 1);
    assert!(has_goal(cx, "Do helper"));
    let history = agent_history(cx, "b");
    assert_eq!(history.len(), 1, "{history:?}");
    assert!(
        history[0].starts_with("agent applied proposal 1: ")
            && history[0].contains("(chat billing chat): found more work"),
        "{history:?}"
    );
    assert!(last_toast(cx).starts_with("agent applied proposal 1: "));
    let record = snapshot(cx)
        .task_by_id("b")
        .and_then(|task| task.file.clone())
        .and_then(|file| file.proposals.into_iter().find(|record| record.number == 1))
        .expect("a record of proposal 1");
    assert_eq!(record.by, AGENT);

    let path = PathBuf::from(&output.path);
    settled(cx, &path).await;
    assert_eq!(status(cx, &path), Some(Status::Settled));
    assert_eq!(attempts(cx), 1);
    assert!(reasons(cx, "b").is_empty(), "{:?}", reasons(cx, "b"));
    // The attestation is used up once the proposal applied.
    let left = cx.update(|_, cx| cx.global::<Later>().attested.contains_key(&path));
    assert!(!left);
}

#[gpui::test]
async fn submit_claiming_another_chat_waits_for_the_attested_caller(cx: &mut TestAppContext) {
    let (_h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    // Chat 7 works on `engine`; the caller is the chat on `schema`.
    set_chats(cx, &[("c7", "e", "chat 7"), ("c1", "s", "schema chat")]);

    let input = adding(("e", "engine", "Engine"), "tiers", "I am chat 7");
    let output = call(cx, chat("c1", "s"), input).await.unwrap();
    let text = std::fs::read_to_string(&output.path).unwrap();
    assert!(text.contains("why I am chat 7"), "{text}");
    waits(
        cx,
        output,
        "e",
        "engine is outside the subtree of chat schema chat",
    )
    .await;
    assert!(!has_goal(cx, "Do tiers"));
    assert!(agent_history(cx, "e").is_empty());
}

#[gpui::test]
async fn submit_with_the_project_switch_off_waits(cx: &mut TestAppContext) {
    let (_h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);
    toggle(cx, false).await;

    let output = call(cx, chat("c1", "b"), billing("helper", "more"))
        .await
        .unwrap();
    waits(cx, output, "b", "auto apply is off").await;
    assert!(!has_goal(cx, "Do helper"));
}

#[gpui::test]
async fn submit_on_a_root_with_an_open_plans_todo_waits(cx: &mut TestAppContext) {
    let (h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);
    write(
        &h.billing.join("task.toml"),
        &task_toml("b", "Billing", &[("plan", Some("plans"))], ""),
    );
    wait_for_in(cx, "the plan todo", |cx| {
        snapshot(cx)
            .task_by_id("b")
            .and_then(|task| task.file.clone())
            .is_some_and(|file| file.todos.len() == 1)
    })
    .await;

    let output = call(cx, chat("c1", "b"), billing("helper", "more"))
        .await
        .unwrap();
    waits(cx, output, "b", "it plans its root").await;
    assert!(!has_goal(cx, "Do helper"));
}

#[gpui::test]
async fn submit_by_a_workflow_step_waits(cx: &mut TestAppContext) {
    let (_h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);
    let output = call(cx, step(), billing("helper", "more")).await.unwrap();
    waits(cx, output, "b", STEP_REASON).await;
    assert!(!has_goal(cx, "Do helper"));
}

/// A step of the workflow `ship` on `b`.
fn step() -> SessionIdentity {
    SessionIdentity {
        id: "step".into(),
        kind: SessionKind::Step {
            run: "r1".into(),
            node: "n1".into(),
            workflow: "ship".into(),
            scope: Default::default(),
            own_subtree_edits: false,
        },
        project: None,
        task: Some("b".into()),
        label: "ship step".into(),
    }
}

const STEP_REASON: &str = "proposed by a step of the workflow ship";

#[gpui::test]
async fn submit_by_a_chat_not_on_a_task_waits(cx: &mut TestAppContext) {
    let (_h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);

    let output = call(cx, chat("c9", "b"), billing("helper", "more"))
        .await
        .unwrap();
    waits(cx, output, "b", "chat c9 is not on a task").await;
    assert!(!has_goal(cx, "Do helper"));
}

#[gpui::test]
async fn submit_whose_apply_fails_answers_pending_and_is_not_retried(cx: &mut TestAppContext) {
    let (_h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);
    cx.update(|_, cx| cx.set_global(FailAutoApply(Some("the tree changed".to_string()))));

    let output = call(cx, chat("c1", "b"), billing("helper", "more"))
        .await
        .unwrap();
    assert_eq!(output.status, ProposalStatus::Pending, "{output:?}");
    assert_eq!(output.reason.as_deref(), Some("the tree changed"));
    let path = PathBuf::from(&output.path);
    wait_reason(cx, "b", "proposal 1 pending: the tree changed").await;
    settled(cx, &path).await;
    assert_eq!(attempts(cx), 1);
    assert_eq!(
        status(cx, &path),
        Some(Status::Failed("the tree changed".to_string()))
    );

    // The failure is gone, but a tree change does not retry it.
    cx.update(|_, cx| cx.set_global(FailAutoApply(None)));
    toggle(cx, false).await;
    toggle(cx, true).await;
    settled(cx, &path).await;
    assert_eq!(attempts(cx), 1);
    assert_eq!(
        reasons(cx, "b"),
        ["proposal 1 pending: the tree changed".to_string()]
    );
    assert!(!has_goal(cx, "Do helper"));
}

/// Whether the file at `path` has content on disk.
fn landed(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|bytes| !bytes.is_empty())
}

#[gpui::test]
async fn submit_two_calls_on_one_root_apply_in_number_order(cx: &mut TestAppContext) {
    let (h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);

    // Call 1 holds its place on the root with its content landed but not queued.
    let (open, gate) = oneshot::channel();
    let first = call_on(
        cx,
        |fs| Gated::after(fs, gate),
        chat("c1", "b"),
        billing("alpha", "one"),
    );
    let one = h.file(1);
    wait_for_in(cx, "the content of proposal 1", |_| landed(&one)).await;

    // Call 2 reaches its queue point first; it waits behind number 1.
    let second = call(cx, chat("c1", "b"), billing("beta", "two"));
    let two = h.file(2);
    wait_for_in(cx, "proposal 2 queued", |cx| {
        status(cx, &two) == Some(Status::Applying) || attempts(cx) > 0
    })
    .await;
    assert_eq!(attempts(cx), 0, "proposal 2 ran before proposal 1");
    assert!(!has_goal(cx, "Do beta"));

    open.send(()).unwrap();
    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    for output in [&first, &second] {
        assert_eq!(output.status, ProposalStatus::Applied, "{output:?}");
    }
    assert_eq!((first.proposal, second.proposal), (1, 2));
    assert!(has_goal(cx, "Do alpha") && has_goal(cx, "Do beta"));
    let history = agent_history(cx, "b");
    assert_eq!(history.len(), 2, "{history:?}");
    assert!(
        history[0].starts_with("agent applied proposal 1: "),
        "{history:?}"
    );
    assert!(
        history[1].starts_with("agent applied proposal 2: "),
        "{history:?}"
    );
    assert_eq!(attempts(cx), 2);
}

/// The store's file system, whose rename waits for the test to let the call go on: before the
/// content lands (`before`) or right after (`after`).
struct Gated {
    fs: StoreFs,
    before: Mutex<Option<oneshot::Receiver<()>>>,
    after: Mutex<Option<oneshot::Receiver<()>>>,
}

impl Gated {
    /// Waits before the rename, with the claim still empty.
    fn before(fs: StoreFs, gate: oneshot::Receiver<()>) -> Self {
        Self {
            fs,
            before: Mutex::new(Some(gate)),
            after: Mutex::new(None),
        }
    }

    /// Waits after the rename, with the content landed but not queued.
    fn after(fs: StoreFs, gate: oneshot::Receiver<()>) -> Self {
        Self {
            fs,
            before: Mutex::new(None),
            after: Mutex::new(Some(gate)),
        }
    }
}

async fn pass(gate: &Mutex<Option<oneshot::Receiver<()>>>) {
    let gate = gate.lock().unwrap().take();
    if let Some(gate) = gate {
        gate.await.ok();
    }
}

impl ProposalFs for Gated {
    async fn create_dir(&self, path: &Path) -> Result<()> {
        self.fs.create_dir(path).await
    }

    async fn create_new(&self, path: &Path) -> Result<()> {
        self.fs.create_new(path).await
    }

    async fn exists(&self, path: &Path) -> bool {
        self.fs.exists(path).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        self.fs.canonicalize(path).await
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        self.fs.write(path, bytes).await
    }

    async fn rename_over(&self, from: &Path, to: &Path) -> Result<()> {
        pass(&self.before).await;
        self.fs.rename_over(from, to).await?;
        pass(&self.after).await;
        Ok(())
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        self.fs.remove(path).await
    }
}

#[gpui::test]
async fn submit_a_scan_between_the_rename_and_the_queue_does_not_queue_it_twice(
    cx: &mut TestAppContext,
) {
    let (h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);
    let (open, gate) = oneshot::channel();
    let call = call_on(
        cx,
        |fs| Gated::after(fs, gate),
        chat("c1", "b"),
        billing("helper", "more"),
    );

    // The content landed and the watcher's scan took it in before the call queues it.
    let path = h.file(1);
    wait_for_in(cx, "the scan of the saved proposal", |cx| {
        cx.update(|_, cx| {
            let later = cx.global::<Later>();
            later.is_idle()
                && later
                    .entries
                    .get(&path)
                    .is_some_and(|entry| !entry.bytes.is_empty())
        })
    })
    .await;
    assert_eq!(status(cx, &path), Some(Status::Pending));
    assert_eq!(attempts(cx), 0);

    open.send(()).unwrap();
    let output = call.await.unwrap();
    assert_eq!(output.status, ProposalStatus::Applied, "{output:?}");
    settled(cx, &path).await;
    assert_eq!(attempts(cx), 1);
    assert_eq!(agent_history(cx, "b").len(), 1);
    let helpers = snapshot(cx)
        .tasks()
        .into_iter()
        .filter(|task| task.goal() == "Do helper")
        .count();
    assert_eq!(helpers, 1);
}

#[gpui::test]
async fn submit_a_scan_of_the_empty_claim_keeps_the_wait_reason(cx: &mut TestAppContext) {
    let (h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);
    let (open, gate) = oneshot::channel();
    let call = call_on(
        cx,
        |fs| Gated::before(fs, gate),
        step(),
        billing("helper", "more"),
    );

    // The watcher's scan lists the claimed number while it is still empty.
    let path = h.file(1);
    wait_for_in(cx, "the scan of the empty claim", |cx| {
        cx.update(|_, cx| {
            let later = cx.global::<Later>();
            later.is_idle()
                && later
                    .entries
                    .get(&path)
                    .is_some_and(|entry| entry.bytes.is_empty())
        })
    })
    .await;

    open.send(()).unwrap();
    let output = call.await.unwrap();
    waits(cx, output, "b", STEP_REASON).await;
    assert_eq!(
        status(cx, &path),
        Some(Status::Failed(STEP_REASON.to_string()))
    );
    assert!(!has_goal(cx, "Do helper"));
}

#[gpui::test]
async fn submit_cancelled_after_the_claim_gives_its_place_back(cx: &mut TestAppContext) {
    let (h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);
    let (_open, gate) = oneshot::channel();
    let cancelled = call_on(
        cx,
        |fs| Gated::before(fs, gate),
        chat("c1", "b"),
        billing("alpha", "one"),
    );
    let one = h.file(1);
    wait_for_in(cx, "the claim of proposal 1", |cx| {
        cx.update(|_, cx| cx.global::<Later>().attested.contains_key(&one))
    })
    .await;

    drop(cancelled);
    cx.run_until_parked();
    let (attested, judged) = cx.update(|_, cx| {
        let later = cx.global::<Later>();
        (
            later.attested.contains_key(&one),
            later.judged.contains_key(&one),
        )
    });
    assert!(!attested && !judged, "attested {attested}, judged {judged}");
    assert!(std::fs::read(&one).unwrap().is_empty());

    // The reservation is gone too: a later call on the root applies.
    let output = call(cx, chat("c1", "b"), billing("beta", "two"))
        .await
        .unwrap();
    assert_eq!(output.status, ProposalStatus::Applied, "{output:?}");
    assert_eq!(output.proposal, 2);
    assert!(has_goal(cx, "Do beta") && !has_goal(cx, "Do alpha"));
    assert_eq!(attempts(cx), 1);
}

#[gpui::test]
async fn submit_queued_when_the_builder_turns_off_hears_why(cx: &mut TestAppContext) {
    let (h, _workspace, cx) = harness(cx, true, Some("b"), &[]).await;
    set_chats(cx, &[("c1", "b", "billing chat")]);

    // Call 1 holds number 1, so call 2 stays queued behind it.
    let (open, gate) = oneshot::channel();
    let first = call_on(
        cx,
        |fs| Gated::after(fs, gate),
        chat("c1", "b"),
        billing("alpha", "one"),
    );
    let one = h.file(1);
    wait_for_in(cx, "the content of proposal 1", |_| landed(&one)).await;
    let second = call(cx, chat("c1", "b"), billing("beta", "two"));
    let two = h.file(2);
    wait_for_in(cx, "proposal 2 queued", |cx| {
        status(cx, &two) == Some(Status::Applying)
    })
    .await;
    assert_eq!(attempts(cx), 0);

    set_settings_in(cx, false);
    let second = second.await.unwrap();
    assert_eq!(second.status, ProposalStatus::Pending, "{second:?}");
    assert_eq!(second.reason.as_deref(), Some("the task builder is off"));

    open.send(()).unwrap();
    let first = first.await.unwrap();
    assert_eq!(first.status, ProposalStatus::Pending, "{first:?}");
    assert!(!has_goal(cx, "Do alpha") && !has_goal(cx, "Do beta"));
}
