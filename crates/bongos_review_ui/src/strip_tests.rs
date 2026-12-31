//! Tests of the artifacts strip: the chips a succeeded run adds, the findings imported once per
//! run, the lock of a human-only artifact, the stale marks of a head that moved, and regenerating
//! an artifact through the scripted workflow engine. A fake clock, a fake file system for the
//! notes and a temporary directory per test; nothing waits on the wall clock.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use ::fs::{FakeFs, Fs as _};
use bongos_review_model::notes::{NoteState, NotesDoc};
use bongos_review_model::{FakeClock, PrKey, parse_pr_ref};
use bongos_work_model::TodoState;
use bongos_workflow::{RunStatus, WorkflowEvent};
use gpui::{AppContext as _, Entity, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use ui::IconName;

use crate::start_dialog_tests::{TASK as LEAF, world};
use crate::strip::{
    ReviewArtifactKinds, build_chips, describe, describe_in, findings_to_notes, kind_of_output,
};
use crate::view::ReviewView;
use bongos_review::objects::ObjectStore;
use bongos_review::state::{ArtifactProvenance, ViewStateStore};
use bongos_review::store::{HeadMoved, PrData, PrSession, PrSessionEvent, ReviewStore};
use bongos_review::store_fixture::{TASK, pull_request};

const HEAD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const MOVED: &str = "bbbb2222cccc3333dddd4444eeee5555ffff6666";
const NOTES_PATH: &str = "/notes/notes.md";

const FINDINGS_TEXT: &str = "# Review findings

## Tax is rounded per line
file: a.rs:2, new, aaaa1111
id: n1 · by: agent · state: draft

tax is rounded per line

## Rounding mode is not covered
file: pr
id: n2 · by: agent · state: draft

no test covers half-even

## A note someone else wrote
file: pr
id: n3 · by: kyle · state: draft

this one is not the agent's
";

fn key() -> PrKey {
    parse_pr_ref("acme/widgets#2").unwrap()
}

fn data() -> PrData {
    PrData {
        pr: pull_request(HEAD, "main"),
        threads: Vec::new(),
        stack: Vec::new(),
        files: Vec::new(),
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}

struct Rig {
    view: Entity<ReviewView>,
    session: Entity<PrSession>,
    fs: Arc<FakeFs>,
    task_dir: PathBuf,
    state_store: ViewStateStore,
    _dir: TempDir,
}

/// A Review tab of `acme/widgets#2` of the task `task`, its notes over a fake file system and its
/// task directory a temporary one.
async fn rig(task: &str, cx: &mut TestAppContext) -> Rig {
    cx.executor().allow_parking();
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let task_dir = dir.path().join("task");
    fs::create_dir_all(&task_dir).unwrap();
    let fake = FakeFs::new(cx.executor());
    fake.create_dir(Path::new("/notes")).await.unwrap();
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let store = {
        let clock = clock.clone();
        let root = dir.path().to_path_buf();
        cx.new(move |_| {
            ReviewStore::new(
                ObjectStore::new("git", root.join("mirror")),
                root.join("cache"),
                clock,
            )
        })
    };
    let session: Entity<PrSession> = cx
        .update(|cx| store.update(cx, |store, cx| store.session(task, key(), None, cx)))
        .unwrap();
    session.update(cx, |session, cx| session.set_data_for_test(data(), cx));
    let state_store = ViewStateStore::new(dir.path().join("state"));
    let view = cx.new(|cx| {
        ReviewView::with_notes_file(
            session.clone(),
            state_store.clone(),
            clock,
            Some(NOTES_PATH.into()),
            cx,
        )
    });
    let fs_for_view = fake.clone();
    let dir_for_view = task_dir.clone();
    view.update(cx, move |view, cx| {
        view.task_dir = Some(dir_for_view);
        view.open_notes(fs_for_view, cx);
        view.refresh_strip(cx);
    });
    cx.run_until_parked();
    Rig {
        view,
        session,
        fs: fake,
        task_dir,
        state_store,
        _dir: dir,
    }
}

fn saved_state(rig: &Rig, cx: &mut TestAppContext) -> bongos_review::state::ViewState {
    let settings = cx.update(|cx| bongos_review::ReviewSettings::get_global(cx).clone());
    rig.state_store.load(TASK, &settings)
}

fn succeeded(run: &str, task: &str) -> WorkflowEvent {
    WorkflowEvent::Changed {
        run: run.to_string(),
        task_id: task.to_string(),
        state: RunStatus::Succeeded,
    }
}

fn titles(rig: &Rig, cx: &mut TestAppContext) -> Vec<String> {
    rig.view.read_with(cx, |view, _| {
        view.artifact_chips()
            .iter()
            .map(|chip| chip.title.clone())
            .collect()
    })
}

async fn notes_on_disk(rig: &Rig) -> NotesDoc {
    NotesDoc::parse(&rig.fs.load(Path::new(NOTES_PATH)).await.unwrap_or_default())
}

fn provenance(file: &str, kind: &str, workflow: &str) -> ArtifactProvenance {
    ArtifactProvenance {
        run: "run-1".into(),
        workflow: workflow.into(),
        pr: key(),
        head: HEAD.into(),
        kind: kind.into(),
        file: file.into(),
        stale_head: None,
        superseded: false,
    }
}

#[gpui::test]
async fn runs_that_ended_before_the_tab_opened_are_caught_up_once(cx: &mut TestAppContext) {
    let rig = rig(TASK, cx).await;
    fs::write(rig.task_dir.join("pr-explanation.md"), "# What this does\n").unwrap();
    fs::write(rig.task_dir.join("review-findings.md"), FINDINGS_TEXT).unwrap();
    assert_eq!(
        titles(&rig, cx),
        ["notes.md"],
        "nothing before the catch-up"
    );

    let ended = vec![("run-1".to_string(), "full PR review".to_string())];
    for _ in 0..2 {
        let ended = ended.clone();
        rig.view
            .update(cx, |view, cx| view.catch_up_with(ended, cx));
        cx.run_until_parked();
    }

    assert_eq!(
        titles(&rig, cx),
        ["pr-explanation.md", "review-findings.md", "notes.md"]
    );
    assert_eq!(notes_on_disk(&rig).await.notes().len(), 2, "imported once");
    assert_eq!(saved_state(&rig, cx).handled_runs, ["run-1"]);
    // Without an engine nothing is caught up and nothing breaks.
    rig.view.update(cx, |view, cx| view.catch_up_runs(cx));
    cx.run_until_parked();
    assert_eq!(titles(&rig, cx).len(), 3);
}

#[gpui::test]
async fn the_catch_up_ignores_runs_of_workflows_that_are_not_review_workflows(
    cx: &mut TestAppContext,
) {
    let rig = rig(TASK, cx).await;
    fs::write(rig.task_dir.join("pr-explanation.md"), "# What this does\n").unwrap();

    let ended = vec![("run-1".to_string(), "implement PR".to_string())];
    rig.view
        .update(cx, |view, cx| view.catch_up_with(ended, cx));
    cx.run_until_parked();

    assert_eq!(titles(&rig, cx), ["notes.md"]);
    assert!(saved_state(&rig, cx).handled_runs.is_empty());
}

#[gpui::test]
async fn a_succeeded_run_adds_the_explanation_to_the_strip_and_imports_the_findings_once(
    cx: &mut TestAppContext,
) {
    let rig = rig(TASK, cx).await;
    fs::write(rig.task_dir.join("pr-explanation.md"), "# What this does\n").unwrap();
    fs::write(rig.task_dir.join("review-findings.md"), FINDINGS_TEXT).unwrap();
    assert_eq!(titles(&rig, cx), ["notes.md"], "nothing before the run");

    let event = succeeded("run-1", TASK);
    rig.view.update(cx, |view, cx| {
        view.on_workflow_event(&event, "full PR review", cx)
    });
    cx.run_until_parked();

    assert_eq!(
        titles(&rig, cx),
        ["pr-explanation.md", "review-findings.md", "notes.md"]
    );
    let doc = notes_on_disk(&rig).await;
    assert_eq!(doc.notes().len(), 2, "the note of another author stays out");
    for note in doc.notes() {
        assert_eq!(note.by(), Some("agent"));
        assert_eq!(note.state(), Some(&NoteState::Draft));
    }
    assert_eq!(doc.notes()[0].heading(), "Tax is rounded per line");
    assert_eq!(doc.notes()[1].heading(), "Rounding mode is not covered");

    // The same event again, and an event of another state, change nothing.
    rig.view.update(cx, |view, cx| {
        view.on_workflow_event(&event, "full PR review", cx)
    });
    cx.run_until_parked();
    let failed = WorkflowEvent::Changed {
        run: "run-2".into(),
        task_id: TASK.into(),
        state: RunStatus::Failed,
    };
    rig.view.update(cx, |view, cx| {
        view.on_workflow_event(&failed, "full PR review", cx)
    });
    cx.run_until_parked();
    assert_eq!(notes_on_disk(&rig).await.notes().len(), 2);
    assert_eq!(titles(&rig, cx).len(), 3);

    let saved = saved_state(&rig, cx);
    assert_eq!(saved.handled_runs, ["run-1"]);
    let explanation = saved
        .artifacts
        .iter()
        .find(|provenance| provenance.file == "pr-explanation.md")
        .unwrap();
    assert_eq!(explanation.kind, "explanation");
    assert_eq!(explanation.head, HEAD);
    assert_eq!(explanation.pr, key());
    assert_eq!(explanation.workflow, "full PR review");
}

#[gpui::test]
async fn an_event_of_another_task_records_nothing(cx: &mut TestAppContext) {
    let rig = rig(TASK, cx).await;
    fs::write(rig.task_dir.join("pr-explanation.md"), "text\n").unwrap();

    rig.view.update(cx, |view, cx| {
        view.on_workflow_event(&succeeded("run-1", "other-task"), "explain PR", cx)
    });
    cx.run_until_parked();

    assert_eq!(titles(&rig, cx), ["notes.md"]);
}

#[gpui::test]
async fn a_human_only_artifact_shows_a_lock(cx: &mut TestAppContext) {
    let rig = rig(TASK, cx).await;
    fs::write(rig.task_dir.join("pr-explanation.md"), "text\n").unwrap();
    fs::write(rig.task_dir.join("review-findings.md"), "text\n").unwrap();
    fs::write(
        rig.task_dir.join("artifacts.toml"),
        "schema = 1\n\n[[artifact]]\npath = \"pr-explanation.md\"\nvisibility = \"human-only\"\n\n\
         [[artifact]]\npath = \"review-findings.md\"\nvisibility = \"shared\"\n",
    )
    .unwrap();

    rig.view.update(cx, |view, cx| {
        view.on_workflow_event(&succeeded("run-1", TASK), "full PR review", cx)
    });
    cx.run_until_parked();

    let locks: Vec<(String, bool)> = rig.view.read_with(cx, |view, _| {
        view.artifact_chips()
            .iter()
            .map(|chip| (chip.title.clone(), chip.locked))
            .collect()
    });
    assert_eq!(
        locks,
        [
            ("pr-explanation.md".to_string(), true),
            ("review-findings.md".to_string(), false),
            ("notes.md".to_string(), false),
        ]
    );
}

#[gpui::test]
async fn a_moved_head_marks_the_explanation_stale_and_suffixes_its_description(
    cx: &mut TestAppContext,
) {
    let rig = rig(TASK, cx).await;
    fs::write(rig.task_dir.join("pr-explanation.md"), "text\n").unwrap();
    rig.view.update(cx, |view, cx| {
        view.on_workflow_event(&succeeded("run-1", TASK), "explain PR", cx)
    });
    cx.run_until_parked();
    let fresh = rig
        .view
        .read_with(cx, |view, _| view.artifact_chips()[0].clone());
    assert!(!fresh.stale);
    assert!(!fresh.description.contains("stale"));

    let moved = HeadMoved {
        old: HEAD.into(),
        new: MOVED.into(),
        changed_files: vec!["a.rs".into()],
    };
    rig.session.update(cx, |_, cx| {
        cx.emit(PrSessionEvent::HeadMoved(moved.clone()))
    });
    cx.run_until_parked();
    rig.session
        .update(cx, |_, cx| cx.emit(PrSessionEvent::HeadMoved(moved)));
    cx.run_until_parked();

    let chips = rig
        .view
        .read_with(cx, |view, _| view.artifact_chips().to_vec());
    assert!(chips[0].stale);
    assert!(
        chips[0]
            .description
            .ends_with(&format!("{} (stale: head moved to bbbb222)", &HEAD[..7])),
        "{}",
        chips[0].description
    );
    assert_eq!(
        chips[0].description.matches("stale").count(),
        1,
        "a second move to the same head adds nothing"
    );
    assert!(!chips[1].stale, "the notes are not an artifact of a head");
    assert_eq!(
        rig.view.read_with(cx, |view, _| view.stale_artifacts()),
        ["pr-explanation.md"]
    );
    let saved = saved_state(&rig, cx);
    assert_eq!(saved.artifacts[0].stale_head.as_deref(), Some(MOVED));
}

#[gpui::test]
async fn a_recorded_diagram_gets_its_chip_and_goes_stale_when_the_head_moves(
    cx: &mut TestAppContext,
) {
    let rig = rig(TASK, cx).await;
    cx.update(|cx| ReviewArtifactKinds::register("diagram", IconName::ListTree, cx));
    let file = "diagrams/pr-structure.canvas";
    rig.view.update(cx, |view, cx| {
        view.record_artifact(provenance(file, kind_of_output(file).unwrap(), "x"), cx)
    });
    cx.run_until_parked();

    let chip = rig
        .view
        .read_with(cx, |view, _| view.artifact_chips()[0].clone());
    assert_eq!(chip.title, "pr-structure.canvas");
    assert_eq!(chip.kind, "diagram");
    assert_eq!(chip.icon, IconName::ListTree);
    assert!(!chip.stale);

    let moved = HeadMoved {
        old: HEAD.into(),
        new: MOVED.into(),
        changed_files: vec!["a.rs".into()],
    };
    rig.session
        .update(cx, |_, cx| cx.emit(PrSessionEvent::HeadMoved(moved)));
    cx.run_until_parked();

    assert_eq!(
        rig.view.read_with(cx, |view, _| view.stale_artifacts()),
        [file]
    );
}

#[gpui::test]
async fn regenerate_starts_the_same_workflow_and_leaves_the_old_file(cx: &mut TestAppContext) {
    let world = world(true, cx);
    let rig = rig(LEAF, cx).await;
    fs::write(rig.task_dir.join("pr-explanation.md"), "the old one\n").unwrap();
    rig.view.update(cx, |view, cx| {
        view.record_artifact(
            provenance("pr-explanation.md", "explanation", "PR risk findings"),
            cx,
        )
    });
    world.writes.set_todo("prepare", TodoState::Done);
    let cx = cx.add_empty_window();

    let started = cx
        .update(|window, cx| {
            crate::strip::regenerate(
                &rig.view,
                Some(world.engine.clone()),
                world.writes.clone(),
                window,
                cx,
            )
        })
        .await;

    assert!(started.is_ok(), "{started:?}");
    let active = cx.update(|_, _| world.engine.active_run(LEAF).map(|run| run.workflow));
    assert_eq!(active.as_deref(), Some("PR risk findings"));
    assert_eq!(
        world.writes.todos()[0].1,
        TodoState::Open,
        "prepare reopened"
    );
    assert_eq!(
        fs::read_to_string(rig.task_dir.join("pr-explanation.md")).unwrap(),
        "the old one\n",
        "the old file stays"
    );
    let chips = rig
        .view
        .read_with(cx, |view, _| view.artifact_chips().to_vec());
    assert!(chips[0].stale, "the old artifact is marked stale");
    assert!(chips[0].description.contains("(stale: regenerated)"));
}

#[gpui::test]
async fn regenerate_with_nothing_to_regenerate_says_so(cx: &mut TestAppContext) {
    let world = world(true, cx);
    let rig = rig(LEAF, cx).await;
    let cx = cx.add_empty_window();

    let started = cx
        .update(|window, cx| {
            crate::strip::regenerate(
                &rig.view,
                Some(world.engine.clone()),
                world.writes.clone(),
                window,
                cx,
            )
        })
        .await;

    assert_eq!(
        started.unwrap_err(),
        "There is no artifact to regenerate yet"
    );
    assert_eq!(cx.update(|_, _| world.engine.active_run(LEAF)), None);
}

#[gpui::test]
async fn the_strip_toggles_and_the_choice_is_saved(cx: &mut TestAppContext) {
    let rig = rig(TASK, cx).await;
    assert!(
        rig.view
            .read_with(cx, |view, cx| view.artifacts_strip_shown(cx))
    );

    rig.view
        .update(cx, |view, cx| view.toggle_artifacts_strip(cx));
    assert!(
        !rig.view
            .read_with(cx, |view, cx| view.artifacts_strip_shown(cx))
    );
    assert!(!saved_state(&rig, cx).show_artifacts_strip);

    rig.view.update(cx, |view, cx| view.show_artifacts(cx));
    assert!(
        rig.view
            .read_with(cx, |view, cx| view.artifacts_strip_shown(cx))
    );
}

#[gpui::test]
async fn registered_kinds_get_their_icon_and_their_chips_go_stale_with_the_rest(
    cx: &mut TestAppContext,
) {
    let rig = rig(TASK, cx).await;
    cx.update(|cx| {
        assert_eq!(ReviewArtifactKinds::icon("diagram", cx), IconName::File);
        ReviewArtifactKinds::register("diagram", IconName::Diff, cx);
        assert_eq!(ReviewArtifactKinds::icon("diagram", cx), IconName::Diff);
        assert_eq!(ReviewArtifactKinds::icon("findings", cx), IconName::Warning);
    });
    fs::write(rig.task_dir.join("flow.svg"), "<svg/>").unwrap();
    rig.view.update(cx, |view, cx| {
        view.record_artifact(provenance("flow.svg", "diagram", "diagram"), cx)
    });

    rig.session.update(cx, |_, cx| {
        cx.emit(PrSessionEvent::HeadMoved(HeadMoved {
            old: HEAD.into(),
            new: MOVED.into(),
            changed_files: Vec::new(),
        }))
    });
    cx.run_until_parked();

    let chips = rig
        .view
        .read_with(cx, |view, _| view.artifact_chips().to_vec());
    assert_eq!(chips[0].icon, IconName::Diff);
    assert!(chips[0].stale);
}

#[test]
fn outputs_are_told_by_their_names_and_findings_by_their_author() {
    assert_eq!(kind_of_output("pr-explanation.md"), Some("explanation"));
    assert_eq!(kind_of_output("pr-explanation-2.md"), Some("explanation"));
    assert_eq!(kind_of_output("review-findings.md"), Some("findings"));
    assert_eq!(kind_of_output("pr-explanation-x.md"), None);
    assert_eq!(kind_of_output("notes.md"), None);
    assert_eq!(kind_of_output("pr-explanation.txt"), None);
    assert_eq!(
        kind_of_output("diagrams/pr-structure.canvas"),
        Some("diagram")
    );
    assert_eq!(kind_of_output("pr-structure.canvas"), Some("diagram"));
    assert_eq!(kind_of_output("diagrams/.canvas"), None);
    assert_eq!(kind_of_output("diagrams/pr-structure.json"), None);

    let notes = findings_to_notes(FINDINGS_TEXT);
    assert_eq!(notes.len(), 2);
    assert!(
        notes
            .iter()
            .all(|note| note.state == Some(NoteState::Draft))
    );
    assert!(notes.iter().all(|note| note.author == "agent"));
}

#[test]
fn a_chip_has_the_kind_icon_stale_state_and_lock() {
    let mut state = bongos_review::state::ViewState::default();
    let mut old = provenance("pr-explanation.md", "explanation", "explain PR");
    old.stale_head = Some(MOVED.into());
    state.artifacts = vec![
        old.clone(),
        provenance("review-findings.md", "findings", "x"),
    ];
    let mut other = provenance("other.md", "findings", "x");
    other.pr = parse_pr_ref("acme/widgets#9").unwrap();
    state.artifacts.push(other);

    let chips = build_chips(
        &state,
        &key(),
        true,
        &|file| (file == "review-findings.md").then_some(bongos_work_model::Visibility::HumanOnly),
        &|kind| {
            if kind == "findings" {
                IconName::Warning
            } else {
                IconName::FileTextOutlined
            }
        },
    );

    assert_eq!(chips.len(), 3, "a chip of another pull request is left out");
    assert!(chips[0].stale && !chips[0].locked);
    assert_eq!(chips[0].icon, IconName::FileTextOutlined);
    assert_eq!(chips[0].description, describe(&old));
    assert!(chips[1].locked && !chips[1].stale);
    assert_eq!(chips[2].title, "notes.md");
}

#[test]
fn descriptions_are_set_in_the_manifest_and_only_when_they_change() {
    let mut manifest = bongos_work_model::ArtifactsFile::default();
    let entries = vec![("pr-explanation.md".to_string(), "first".to_string())];

    assert!(describe_in(&mut manifest, &entries));
    assert!(!describe_in(&mut manifest, &entries));
    assert!(describe_in(
        &mut manifest,
        &[("pr-explanation.md".to_string(), "second".to_string())]
    ));
    assert_eq!(manifest.artifacts.len(), 1);
    assert_eq!(manifest.artifacts[0].description, "second");
    assert_eq!(manifest.artifacts[0].visibility, None);
}
