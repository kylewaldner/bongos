//! Tests of the `queue-push` built-in: a fake queue push sink that records its requests and
//! answers what the test set, and the app's side of the built-in driven by hand (no sleeps: every
//! wait is on a channel or on the try ending).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

use bongos_workflow_model::definition::parse;
use bongos_workflow_model::inputs::{Input, InputValue};
use bongos_workflow_model::record::FinishedNode;
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use gpui::{App, Task, TestAppContext};
use serde_json::{Value, json};

use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::builtin_queue_push::{PushJob, QueuePushNode, handle};
use crate::project_writes::{
    QueuePushSink, StepPush, StepPushReceipt, StepPushRefusal, clear_queue_push_sink,
    set_queue_push_sink,
};
use crate::runtime::{RunBinding, RunFacts, RunSetup};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000077";

/// Records each request and answers `answer`.
struct FakeSink {
    requests: Mutex<Vec<StepPush>>,
    answer: Mutex<Result<StepPushReceipt, StepPushRefusal>>,
}

impl QueuePushSink for FakeSink {
    fn push(
        &self,
        request: StepPush,
        _: &mut App,
    ) -> Task<Result<StepPushReceipt, StepPushRefusal>> {
        self.requests.lock().unwrap().push(request);
        Task::ready(self.answer.lock().unwrap().clone())
    }
}

struct World {
    node: QueuePushNode,
    jobs: Receiver<PushJob>,
    sink: Arc<FakeSink>,
}

impl World {
    fn new(cx: &mut TestAppContext) -> Self {
        let (sender, jobs) = std::sync::mpsc::channel::<PushJob>();
        let sender = Mutex::new(sender);
        let node = QueuePushNode::new(Arc::new(move |job| {
            sender.lock().unwrap().send(job).ok();
        }));
        let sink = Arc::new(FakeSink {
            requests: Mutex::default(),
            answer: Mutex::new(Ok(StepPushReceipt::Added {
                item: "work#1".to_string(),
            })),
        });
        let set = sink.clone();
        cx.update(|cx| set_queue_push_sink(set as Arc<dyn QueuePushSink>, cx));
        Self { node, jobs, sink }
    }

    fn answer(&self, answer: Result<StepPushReceipt, StepPushRefusal>) {
        *self.sink.answer.lock().unwrap() = answer;
    }

    fn binding() -> RunBinding {
        let dir = PathBuf::from("/nonexistent-run");
        RunBinding {
            workflow: "triage".to_string(),
            task_id: "b".to_string(),
            task_dir: dir.join("task"),
            run_dir: dir.clone(),
            attempt_dir: dir.join("attempts").join("1"),
            worktree: RunWorktree {
                run_dir: dir.clone(),
                path: dir.join("tree"),
                branch: "run-1".to_string(),
                git_dir: dir.join("tree/.git"),
            },
            checkout: TaskCheckout {
                slug: "b".to_string(),
                worktree: None,
                branch: None,
            },
            inputs: vec![Input {
                name: "title".to_string(),
                value: Some(InputValue::Text("fix the bell".to_string())),
                source: "task".to_string(),
                missing: false,
            }],
            setup: RunSetup::default(),
        }
    }

    /// The state after node `scan` finished with `{ "ref": "src/bell.rs" }`.
    fn state() -> RunState {
        let mut state = RunState::default();
        state.finished.push(FinishedNode {
            key: NodeKey::new("scan", 1),
            try_number: 1,
            result: Some(json!({ "ref": "src/bell.rs" })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            tokens: None,
            stop: Default::default(),
            had_start: true,
        });
        state
    }

    /// Starts a try of node `push` whose `with` is `with` (TOML inline-table body).
    fn start(&self, with: &str, unattended: bool) -> Result<(), Failure> {
        let text = format!(
            r#"
schema = 1
name = "t"
start = "push"

[nodes.push]
kind = "program"
use = "queue-push"
with = {{ {with} }}
output = {{ item = {{ type = "text" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
        );
        let definition = parse(&text).unwrap();
        let state = Self::state();
        let key = NodeKey::new("push", 1);
        let binding = Self::binding();
        self.node.start(BuiltinStart {
            run: RUN,
            definition: &definition,
            state: &state,
            key: &key,
            try_number: 1,
            binding: Some(&binding),
            facts: RunFacts {
                unattended,
                ..RunFacts::default()
            },
            permit: Default::default(),
            mode: Default::default(),
            unattended_approvals: false,
        })
    }

    /// Runs the app's side of the next job, then returns the try's end.
    fn push(&self, cx: &mut TestAppContext) -> Result<Value, Failure> {
        let job = self.jobs.recv().expect("the try submitted a job");
        cx.update(|cx| handle(job, cx).detach());
        cx.run_until_parked();
        self.node.wait_finished(1).remove(0).outcome
    }

    fn only_request(&self) -> StepPush {
        let requests = self.sink.requests.lock().unwrap();
        assert_eq!(requests.len(), 1);
        requests[0].clone()
    }
}

#[gpui::test]
async fn the_fields_are_rendered_from_the_inputs_and_the_results_of_earlier_nodes(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx);
    world
        .start(
            r#"queue = "work", fields = { title = "{{inputs.title}}", file = "{{nodes.scan.ref}}", fixed = "as is" }"#,
            false,
        )
        .unwrap();
    let result = world.push(cx).expect("pushes");
    assert_eq!(result["item"], "work#1");
    let request = world.only_request();
    assert_eq!(request.queue, "work");
    assert_eq!(
        request.fields,
        BTreeMap::from([
            ("file".to_string(), "src/bell.rs".to_string()),
            ("fixed".to_string(), "as is".to_string()),
            ("title".to_string(), "fix the bell".to_string()),
        ])
    );
    assert!(request.before.is_empty() && request.after.is_empty());
    assert!(!request.unattended);
    assert_eq!(request.by, format!("workflow triage run {RUN} step push"));

    // An invalid `with` never reaches the sink.
    for with in [
        r#"fields = { a = "b" }"#,
        r#"queue = "work", fields = "text""#,
        r#"queue = "work", fields = { a = 1 }"#,
        r#"queue = "work", before = "work#1""#,
        r#"queue = "work", after = [1]"#,
    ] {
        let failure = world.start(with, false).expect_err(with);
        assert_eq!(
            failure.reason,
            FailureReason::ProgramResultInvalid,
            "{with}"
        );
    }
    assert_eq!(world.sink.requests.lock().unwrap().len(), 1);
}

#[gpui::test]
async fn the_links_are_passed_expanded_and_the_unattended_flag_is_the_runs(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx);
    world
        .start(
            r#"queue = "work", before = ["work#7", "work#{{inputs.title}}"], after = ["review#2"]"#,
            true,
        )
        .unwrap();
    world.push(cx).expect("pushes");
    let request = world.only_request();
    assert_eq!(request.before, ["work#7", "work#fix the bell"]);
    assert_eq!(request.after, ["review#2"]);
    assert!(request.unattended);
    assert!(request.fields.is_empty());
}

#[gpui::test]
async fn the_areas_and_paths_are_passed_as_given(cx: &mut TestAppContext) {
    let world = World::new(cx);
    world
        .start(
            r#"queue = "work", areas = ["editor", "{{inputs.title}}"], paths = ["src/bell.rs"]"#,
            false,
        )
        .unwrap();
    world.push(cx).expect("pushes");
    let request = world.only_request();
    assert_eq!(request.areas, ["editor", "fix the bell"]);
    assert_eq!(request.paths, ["src/bell.rs"]);

    for with in [
        r#"queue = "work", areas = "editor""#,
        r#"queue = "work", paths = [1]"#,
    ] {
        let failure = world.start(with, false).expect_err(with);
        assert_eq!(failure.reason, FailureReason::ProgramResultInvalid);
    }
    assert_eq!(world.sink.requests.lock().unwrap().len(), 1);
}

#[gpui::test]
async fn a_folded_receipt_is_a_duplicate_and_an_added_one_is_not(cx: &mut TestAppContext) {
    let world = World::new(cx);
    world.answer(Ok(StepPushReceipt::Folded {
        item: "work#3".to_string(),
    }));
    world.start(r#"queue = "work""#, false).unwrap();
    let folded = world.push(cx).expect("pushes");
    assert_eq!(folded["item"], "work#3");
    assert_eq!(folded["duplicate"], true);

    world.answer(Ok(StepPushReceipt::Added {
        item: "work#4".to_string(),
    }));
    world.start(r#"queue = "work""#, false).unwrap();
    let added = world.push(cx).expect("pushes");
    assert_eq!(added["item"], "work#4");
    assert_eq!(added["duplicate"], false);
}

#[gpui::test]
async fn a_refusal_fails_the_try_with_the_queue_and_the_reason(cx: &mut TestAppContext) {
    let world = World::new(cx);
    world.answer(Err(StepPushRefusal::Refused {
        reason: "the queue is closed".to_string(),
    }));
    world.start(r#"queue = "work""#, false).unwrap();
    let failure = world.push(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::QueuePushRefused);
    assert!(failure.detail.contains("work"), "{failure:?}");
    assert!(
        failure.detail.contains("the queue is closed"),
        "{failure:?}"
    );

    // With no sink the push is off.
    cx.update(|cx| clear_queue_push_sink(cx));
    world.start(r#"queue = "work""#, false).unwrap();
    let off = world.push(cx).expect_err("off");
    assert_eq!(off.reason, FailureReason::QueuePushRefused);
    assert!(off.detail.contains("work"), "{off:?}");
    assert!(off.detail.contains("project writes are off"), "{off:?}");
}

/// A hosted job's filter: `<secret>` for `TOKEN`, `<repository 1>` for a private repository.
struct HostedFilter;

const TOKEN: &str = "tok-91c2-queue-secret";
const PRIVATE: &str = "acme/private-plans";

impl crate::project_writes::HostedWriteFilter for HostedFilter {
    fn document_content(&self, content: String) -> String {
        content.replace(TOKEN, "<secret>")
    }

    fn text(&self, text: &str) -> String {
        text.replace(TOKEN, "<secret>")
            .replace(PRIVATE, "<repository 1>")
    }
}

fn set_hosted(cx: &mut TestAppContext) {
    cx.update(|cx| crate::project_writes::set_write_filter(Arc::new(HostedFilter), cx));
}

fn set_project_writes(on: bool, cx: &mut TestAppContext) {
    use gpui::BorrowAppContext as _;
    use settings::SettingsStore;
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            <crate::WorkflowsSettings as settings::Settings>::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().project_writes = Some(on);
            });
        });
    });
}

// On a hosted job a refusal names the queue's fields by name only: no field's value, no secret
// and no private repository reaches the try's failure, which the run's evidence is built from.
#[gpui::test]
async fn a_hosted_refusal_names_the_fields_but_never_their_values(cx: &mut TestAppContext) {
    let world = World::new(cx);
    set_hosted(cx);
    world.answer(Err(StepPushRefusal::Refused {
        reason: format!(
            "field `title` holds a secret: fix the bell with {TOKEN}; field `file` value \
             src/bell.rs is not in {PRIVATE}"
        ),
    }));
    world
        .start(
            &format!(
                r#"queue = "work", fields = {{ title = "fix the bell with {TOKEN}", file = "{{{{nodes.scan.ref}}}}" }}"#
            ),
            false,
        )
        .unwrap();
    let failure = world.push(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::QueuePushRefused);
    for value in ["fix the bell", "src/bell.rs", TOKEN, PRIVATE] {
        assert!(!failure.detail.contains(value), "{value}: {failure:?}");
    }
    assert!(failure.detail.contains("<field title>"), "{failure:?}");
    assert!(failure.detail.contains("<field file>"), "{failure:?}");
    assert!(failure.detail.starts_with("work: "), "{failure:?}");
    // The sink still got the values as written.
    assert_eq!(world.only_request().fields["file"], "src/bell.rs");
}

// On a hosted job a refusal names a link by its place only: a link naming a missing task never
// reaches the try's failure.
#[gpui::test]
async fn a_hosted_refusal_names_a_link_by_its_place_only(cx: &mut TestAppContext) {
    let world = World::new(cx);
    set_hosted(cx);
    world.answer(Err(StepPushRefusal::Refused {
        reason: "`fix-the-secret-bell` names no task or item".to_string(),
    }));
    world
        .start(
            r#"queue = "work", before = ["work#2"], after = ["fix-the-secret-bell"]"#,
            false,
        )
        .unwrap();
    let failure = world.push(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::QueuePushRefused);
    assert!(
        !failure.detail.contains("fix-the-secret-bell"),
        "{failure:?}"
    );
    assert_eq!(failure.detail, "work: a link was refused");
    // The sink still got the links as written.
    assert_eq!(world.only_request().after, vec!["fix-the-secret-bell"]);
}

// A link that resolves to a real task can make the sink's refusal (a cycle, or both before and
// after) name the task by its graph name; on a hosted job that name never reaches the failure.
#[gpui::test]
async fn a_hosted_refusal_never_names_a_task_a_link_resolved_to(cx: &mut TestAppContext) {
    let world = World::new(cx);
    set_hosted(cx);
    world.answer(Err(StepPushRefusal::Refused {
        reason: "this would make a cycle: work#3 -> zebra-quartz-task -> work#3; fix cannot come \
                 both before and after zebra-quartz-task"
            .to_string(),
    }));
    world
        .start(
            r#"queue = "work", before = ["task-9"], after = ["task-9"]"#,
            false,
        )
        .unwrap();
    let failure = world.push(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::QueuePushRefused);
    assert!(!failure.detail.contains("zebra-quartz-task"), "{failure:?}");
    assert!(!failure.detail.contains("task-9"), "{failure:?}");
}

// A hosted job with project writes on but no queue sink has its pools off: the refusal names
// `pools.enabled`, not a generic "project writes are off".
#[gpui::test]
async fn a_hosted_push_with_the_pools_off_is_refused_naming_pools_enabled(cx: &mut TestAppContext) {
    let world = World::new(cx);
    set_project_writes(true, cx);
    set_hosted(cx);
    cx.update(|cx| clear_queue_push_sink(cx));
    world.start(r#"queue = "work""#, false).unwrap();
    let failure = world.push(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::QueuePushRefused);
    assert!(failure.detail.contains("pools.enabled"), "{failure:?}");
    assert!(
        !failure.detail.contains("project writes are off"),
        "{failure:?}"
    );

    // With project writes off the push is off, as on the desktop.
    set_project_writes(false, cx);
    world.start(r#"queue = "work""#, false).unwrap();
    let off = world.push(cx).expect_err("off");
    assert!(off.detail.contains("project writes are off"), "{off:?}");
}

// On the desktop (no filter) a push with no sink stays "project writes are off" and a refusal
// keeps its values as the sink gave them.
#[gpui::test]
async fn a_desktop_push_keeps_its_refusal_text(cx: &mut TestAppContext) {
    let world = World::new(cx);
    set_project_writes(true, cx);
    world.answer(Err(StepPushRefusal::Refused {
        reason: "field `title` value fix the bell is too long".to_string(),
    }));
    world
        .start(
            r#"queue = "work", fields = { title = "fix the bell" }"#,
            false,
        )
        .unwrap();
    let refused = world.push(cx).expect_err("refused");
    assert_eq!(
        refused.detail,
        "work: field `title` value fix the bell is too long"
    );

    cx.update(|cx| clear_queue_push_sink(cx));
    world.start(r#"queue = "work""#, false).unwrap();
    let off = world.push(cx).expect_err("off");
    assert!(off.detail.contains("project writes are off"), "{off:?}");
    assert!(!off.detail.contains("pools.enabled"), "{off:?}");
}
