//! The glue between the review strip and diagrams: the diagram of a pull request is recorded as
//! an artifact of the kind `diagram`, and a moved head marks it stale in the strip and marks the
//! boxes bound to hunks stale in the tab, without writing the file. Real files in a temporary
//! directory, a fake clock and a fake file system; nothing waits on the wall clock.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram_model::{BindingState, Diagram, HunkBinding, Node, NodeMeta, NodeType, render};
use bongos_review::objects::ObjectStore;
use bongos_review::{
    ArtifactProvenance, HeadMoved, PrSession, PrSessionEvent, ReviewStore, ViewStateStore,
};
use bongos_review_model::{FakeClock, PrKey, parse_pr_ref};
use bongos_review_ui::{ReviewArtifactKinds, ReviewView};
use fs::FakeFs;
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::SettingsStore;
use tempfile::TempDir;
use ui::IconName;

use super::*;
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::view::ViewRow;

const TASK: &str = "task-1";
const WORKFLOW: &str = "explain and diagram PR";
const HEAD: &str = "aaaaaaaa1111111111111111111111111111111a";
const MOVED: &str = "bbbbbbbb2222222222222222222222222222222b";

fn key() -> PrKey {
    parse_pr_ref("acme/shop#7").unwrap()
}

/// A diagram with one box bound to a hunk of the pull request, read at `HEAD`.
fn structure() -> Diagram {
    let mut node = Node::new("hunks", NodeType::Text, 0, 0, 160, 60);
    node.text = Some("# hunks".to_string());
    node.bongos = Some(NodeMeta {
        hunks: Some(HunkBinding {
            pr: serde_json::to_value(key()).unwrap(),
            head: HEAD.to_string(),
            hunks: None,
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    Diagram {
        nodes: vec![node],
        ..Diagram::default()
    }
}

struct Rig {
    temp: TempDir,
    task_dir: PathBuf,
    session: Entity<PrSession>,
    review: Entity<ReviewView>,
}

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
            });
        });
        register(cx);
    });
}

/// A Review tab of `acme/shop#7` of the task `TASK`, whose directory is a temporary one.
fn rig(cx: &mut TestAppContext) -> Rig {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let task_dir = root.join("task");
    std::fs::create_dir_all(&task_dir).unwrap();
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let store = {
        let (clock, root) = (clock.clone(), root.clone());
        cx.new(move |_| {
            ReviewStore::new(
                ObjectStore::new("git", root.join("mirror")),
                root.join("cache"),
                clock,
            )
        })
    };
    let session = cx
        .update(|cx| store.update(cx, |store, cx| store.session(TASK, key(), None, cx)))
        .unwrap();
    let state_store = ViewStateStore::new(root.join("state"));
    let review = cx.new(|cx| ReviewView::new(session.clone(), state_store, clock, cx));
    Rig {
        temp,
        task_dir,
        session,
        review,
    }
}

fn write_structure(rig: &Rig) -> Vec<u8> {
    let path = canvas_path(&rig.task_dir, REVIEW_SLUG);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&structure())).unwrap();
    std::fs::read(path).unwrap()
}

fn chips(rig: &Rig, cx: &mut TestAppContext) -> Vec<(String, String, bool)> {
    rig.review.read_with(cx, |view, _| {
        view.artifact_chips()
            .iter()
            .map(|chip| (chip.title.clone(), chip.kind.clone(), chip.stale))
            .collect()
    })
}

fn record_explanation(rig: &Rig, cx: &mut TestAppContext) {
    let pr = rig.review.read_with(cx, |view, cx| view.key(cx));
    rig.review.update(cx, |view, cx| {
        view.record_artifact(
            ArtifactProvenance {
                run: "run-1".into(),
                workflow: WORKFLOW.into(),
                pr,
                head: HEAD.into(),
                kind: "explanation".into(),
                file: "pr-explanation.md".into(),
                stale_head: None,
                superseded: false,
            },
            cx,
        )
    });
}

fn move_head(rig: &Rig, cx: &mut TestAppContext) {
    let moved = HeadMoved {
        old: HEAD.into(),
        new: MOVED.into(),
        changed_files: vec!["src/lib.rs".into()],
    };
    rig.session
        .update(cx, |_, cx| cx.emit(PrSessionEvent::HeadMoved(moved)));
    cx.run_until_parked();
}

fn open_tab<'a>(
    rig: &Rig,
    cx: &'a mut TestAppContext,
) -> (Entity<DiagramView>, &'a mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    let state = rig.temp.path().join("diagram-state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    });
    let task_dir = rig.task_dir.clone();
    let (view, vcx) = cx.add_window_view(move |_, cx| {
        DiagramView::new(
            ViewRow::new(TASK, REVIEW_SLUG),
            task_dir,
            store,
            gpui::WeakEntity::new_invalid(),
            cx,
        )
    });
    vcx.run_until_parked();
    (view, vcx)
}

#[gpui::test]
async fn a_run_that_made_both_documents_shows_both_in_the_strip(cx: &mut TestAppContext) {
    let rig = rig(cx);
    std::fs::write(rig.task_dir.join("pr-explanation.md"), "# What it does\n").unwrap();
    write_structure(&rig);

    record_explanation(&rig, cx);
    let recorded =
        cx.update(|cx| record_diagram(&rig.review, &rig.task_dir, "run-1", WORKFLOW, cx));
    cx.run_until_parked();

    assert!(recorded);
    assert_eq!(
        chips(&rig, cx),
        [
            (
                "pr-explanation.md".to_string(),
                "explanation".to_string(),
                false
            ),
            (
                "pr-structure.canvas".to_string(),
                "diagram".to_string(),
                false
            ),
        ]
    );
    let icon = cx.update(|cx| ReviewArtifactKinds::icon("diagram", cx));
    assert_eq!(icon, IconName::ListTree);
    // A second event for the same run adds no chip.
    cx.update(|cx| record_diagram(&rig.review, &rig.task_dir, "run-1", WORKFLOW, cx));
    assert_eq!(chips(&rig, cx).len(), 2);
}

#[gpui::test]
async fn a_run_that_made_no_diagram_records_none(cx: &mut TestAppContext) {
    let rig = rig(cx);

    let recorded =
        cx.update(|cx| record_diagram(&rig.review, &rig.task_dir, "run-1", WORKFLOW, cx));

    assert!(!recorded);
    assert!(chips(&rig, cx).is_empty());
}

#[gpui::test]
async fn a_moved_head_marks_the_diagram_stale_and_its_hunk_boxes_without_replacing_the_file(
    cx: &mut TestAppContext,
) {
    let rig = rig(cx);
    let before = write_structure(&rig);
    cx.update(|cx| record_diagram(&rig.review, &rig.task_dir, "run-1", WORKFLOW, cx));
    let (tab, vcx) = open_tab(&rig, cx);
    vcx.update(|_, cx| follow_head(&tab, cx));
    vcx.run_until_parked();
    assert!(
        tab.read_with(vcx, |view, _| view.live_bindings().get("hunks").is_none()),
        "the head is not known yet"
    );
    assert!(
        rig.review
            .read_with(vcx, |view, _| view.stale_artifacts().is_empty())
    );

    move_head(&rig, vcx);
    vcx.executor().advance_clock(Duration::from_millis(500));
    vcx.run_until_parked();

    assert_eq!(
        rig.review.read_with(vcx, |view, _| view.stale_artifacts()),
        ["diagrams/pr-structure.canvas"]
    );
    assert_eq!(
        tab.read_with(vcx, |view, _| view.live_bindings().state("hunks")),
        Some(BindingState::Stale)
    );
    assert_eq!(
        std::fs::read(canvas_path(&rig.task_dir, REVIEW_SLUG)).unwrap(),
        before,
        "the file is not replaced"
    );
}

fn write_file(path: &std::path::Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A draft of the structure of the pull request with one box bound to lines of the code.
const DRAFT: &str = r#"{
  "schema": "bongos-diagram-draft/1",
  "title": "Checkout",
  "boxes": [
    { "id": "checkout", "title": "checkout", "code": { "path": "src/shop.rs", "start_line": 1, "end_line": 3 } }
  ],
  "edges": []
}"#;

/// Runs the review workflow through the engine to success, with the diagram node turned on or off
/// and a canvas from an earlier run in the task's folder or not. Returns the strip's chips apart
/// from notes, and whether the task's folder has the canvas.
async fn run_review(
    cx: &mut TestAppContext,
    diagram_on: bool,
    earlier_canvas: bool,
) -> (Vec<(String, String)>, bool) {
    use bongos_work::{WorkDirs, WorkSettings, WorkStore};
    use bongos_work_model::layout;
    use bongos_workflow::scripted::ScriptedEngine;
    use bongos_workflow::shipped::{EXPLAIN_AND_DIAGRAM, TEMPLATES};
    use bongos_workflow::{RunStatus, StartRequest};
    use bongos_workflow_model::InputValue;
    use serde_json::json;

    let rig = rig(cx);
    cx.executor().allow_parking();
    let base = std::fs::canonicalize(rig.temp.path()).unwrap();
    let code = base.join("code");
    write_file(
        &code.join("src/shop.rs"),
        "fn checkout() {}\nfn pay() {}\nfn ship() {}\n",
    );
    let work = base.join("work");
    let project = layout::project_dir(&work, "shop");
    write_file(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Shop\"\nrepositories = [\"shop\"]\n",
    );
    write_file(
        &layout::task_file(&project),
        "schema = 1\nid = \"g1\"\ngoal = \"Shop\"\nkind = \"other\"\nstatus = \"open\"\ncreated = 2020-01-01T10:00:00Z\n",
    );
    let task_dir = layout::child_dir(&project, "review");
    if earlier_canvas {
        write_file(&canvas_path(&task_dir, REVIEW_SLUG), "{}");
    }
    write_file(
        &layout::task_file(&task_dir),
        &format!(
            "schema = 1\nid = \"{TASK}\"\ngoal = \"Review\"\nkind = \"other\"\nstatus = \"open\"\n\
             created = 2020-01-01T10:00:00Z\nbranch = \"task/review\"\nworktree = \"{}\"\n\n\
             [[todos]]\nname = \"review\"\nstate = \"open\"\nworkflow = \"{EXPLAIN_AND_DIAGRAM}\"\n",
            code.display()
        ),
    );
    cx.update(|cx| {
        bongos_review_ui::strip::init(cx);
        WorkSettings::register(cx);
        ReviewSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
                content.workflows.get_or_insert_default().enabled = Some(true);
                content.review.get_or_insert_default().workflows =
                    Some(vec![EXPLAIN_AND_DIAGRAM.to_string()]);
            });
        });
        let fs = std::sync::Arc::new(fs::RealFs::new(None, cx.background_executor().clone()));
        bongos_work::init(fs, WorkDirs::for_test(work.clone()), cx);
    });
    let store = cx.update(|cx| WorkStore::global(cx)).unwrap();
    let (loaded_tx, loaded) = futures::channel::oneshot::channel::<()>();
    let loaded_tx = std::cell::RefCell::new(Some(loaded_tx));
    let _hear = cx.update(|cx| {
        cx.subscribe(&store, move |store, _: &bongos_work::WorkStoreEvent, cx| {
            if store.read(cx).snapshot().is_some() {
                if let Some(tx) = loaded_tx.borrow_mut().take() {
                    tx.send(()).ok();
                }
            }
        })
    });
    if cx.update(|cx| store.read(cx).snapshot().is_none()) {
        loaded.await.unwrap();
    }
    // The tab learns the task's folder from the work store, so it is opened once that has loaded.
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let state_store = ViewStateStore::new(base.join("tab-state"));
    let session = rig.session.clone();
    let review = cx.new(|cx| ReviewView::new(session, state_store, clock, cx));
    let templates: Vec<_> = TEMPLATES
        .iter()
        .filter(|template| template.name == EXPLAIN_AND_DIAGRAM)
        .collect();
    let scripted = cx.update(|cx| {
        ScriptedEngine::install(
            &base.join("engine"),
            &templates,
            |runner| {
                runner
                    .script("gate_explain", json!({ "run": "yes" }))
                    .script("explain", json!({ "explanation": "pr-explanation.md" }))
                    .script(
                        "gate_diagram_after",
                        json!({ "run": if diagram_on { "yes" } else { "no" } }),
                    )
                    .script(
                        "diagram",
                        json!({ "diagram": "diagram-draft-pr-structure.json" }),
                    );
            },
            cx,
        )
    });
    let mut request = StartRequest::new(TASK);
    request.workflow = Some(EXPLAIN_AND_DIAGRAM.to_string());
    request.overrides.insert(
        "pr".to_string(),
        InputValue::Text("acme/shop#7".to_string()),
    );
    let run = cx
        .update(|cx| scripted.start(request, cx))
        .unwrap_or_else(|refusal| panic!("{}", refusal.message));
    // The files the agents would have written in the run's worktree.
    let worktree = scripted
        .engine
        .lifecycle()
        .worktree(&run)
        .unwrap()
        .path
        .clone();
    write_file(&worktree.join("pr-explanation.md"), "# What it does\n");
    write_file(&worktree.join("diagram-draft-pr-structure.json"), DRAFT);
    for _ in 0..100 {
        cx.update(|cx| scripted.step(cx));
        cx.run_until_parked();
        let status = scripted.engine.lifecycle().status(&run);
        match status {
            Some(RunStatus::Succeeded) => break,
            Some(RunStatus::WaitingOnYou) => cx.update(|cx| scripted.approve_merge(&run, cx)),
            _ => {}
        }
    }

    assert_eq!(
        scripted.engine.lifecycle().status(&run),
        Some(RunStatus::Succeeded)
    );
    let titles: Vec<_> = review.read_with(cx, |view, _| {
        view.artifact_chips()
            .iter()
            .map(|chip| (chip.title.clone(), chip.kind.clone()))
            .filter(|(_, kind)| kind != "notes")
            .collect()
    });
    (titles, canvas_path(&task_dir, REVIEW_SLUG).is_file())
}

#[gpui::test]
async fn a_review_run_through_the_engine_records_the_explanation_and_the_diagram(
    cx: &mut TestAppContext,
) {
    let (mut titles, canvas) = run_review(cx, true, false).await;
    assert!(canvas, "the draft became a canvas");
    // Which part records first depends on the order the observers were registered in.
    titles.sort();
    assert_eq!(
        titles,
        [
            ("pr-explanation.md".to_string(), "explanation".to_string()),
            ("pr-structure.canvas".to_string(), "diagram".to_string()),
        ]
    );
}

#[gpui::test]
async fn a_run_whose_diagram_node_did_not_run_records_no_diagram_over_an_earlier_canvas(
    cx: &mut TestAppContext,
) {
    let (titles, _) = run_review(cx, false, true).await;
    assert_eq!(
        titles,
        [("pr-explanation.md".to_string(), "explanation".to_string())]
    );
}
