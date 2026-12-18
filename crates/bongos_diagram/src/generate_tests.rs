use std::sync::Arc;

use bongos_diagram_model::NodeMeta;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use serde_json::json;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::notifications::NotificationId;
use workspace::{AppState, Workspace};

use super::*;
use crate::DiagramSettings;
use crate::actions::DiagramToast;
use crate::view::{DiagramView, ViewRow};

struct Fixture {
    root: TempDir,
    task: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        std::fs::create_dir_all(root.path().join("src")).unwrap();
        let lines: Vec<String> = (1..=40).map(|n| format!("line {n}")).collect();
        std::fs::write(root.path().join("src/a.rs"), lines.join("\n")).unwrap();
        Self {
            root,
            task: TempDir::new().unwrap(),
        }
    }

    fn generation(&self) -> Generation {
        Generation {
            task_id: "t1".into(),
            task_dir: self.task.path().to_path_buf(),
            root: self.root.path().to_path_buf(),
            slug: "flow".into(),
            prompt: DEFAULT_PROMPT.into(),
            scope: "src/a.rs:1-40".into(),
        }
    }

    fn canvas(&self) -> PathBuf {
        disk::canvas_path(self.task.path(), "flow")
    }

    fn diagrams_dir(&self) -> PathBuf {
        disk::diagrams_dir(self.task.path())
    }
}

fn draft(boxes: &[(&str, &str, u32, u32)]) -> String {
    let boxes: Vec<_> = boxes
        .iter()
        .map(|(id, title, start, end)| {
            json!({"id": id, "title": title, "kind": "function",
                "code": {"path": "src/a.rs", "start_line": start, "end_line": end}})
        })
        .collect();
    let edges: Vec<_> = boxes
        .windows(2)
        .map(|pair| json!({"from": pair[0]["id"], "to": pair[1]["id"], "style": "async"}))
        .collect();
    json!({"schema": "bongos-diagram-draft/1", "title": "Flow", "boxes": boxes, "edges": edges})
        .to_string()
}

fn load(fixture: &Fixture) -> Diagram {
    disk::load(&fixture.canvas()).unwrap().unwrap()
}

fn meta_of<'a>(diagram: &'a Diagram, id: &str) -> Option<&'a NodeMeta> {
    diagram.nodes.iter().find(|n| n.id == id)?.bongos.as_ref()
}

#[test]
fn a_valid_draft_is_laid_out_written_and_remembers_its_origin() {
    let fixture = Fixture::new();
    let text = draft(&[("a", "A", 1, 5), ("b", "B", 10, 20)]);
    let diagram = complete(&fixture.generation(), "run-1", &text).unwrap();
    assert_eq!(diagram.nodes.len(), 2);
    let on_disk = load(&fixture);
    assert_eq!(on_disk, diagram);
    let (first, second) = (&on_disk.nodes[0], &on_disk.nodes[1]);
    assert_ne!((&first.x, &first.y), (&second.x, &second.y));
    assert_eq!(
        origin_of(&on_disk),
        Some((DEFAULT_PROMPT.to_string(), "src/a.rs:1-40".to_string()))
    );
    let generated = on_disk.bongos.unwrap().generated_from.unwrap();
    assert_eq!(generated.workflow.as_deref(), Some(WORKFLOW));
    assert_eq!(generated.run.as_deref(), Some("run-1"));
}

#[test]
fn an_unresolvable_binding_writes_nothing_and_says_why() {
    let fixture = Fixture::new();
    let text = draft(&[("a", "A", 1, 99)]);
    let reasons = complete(&fixture.generation(), "run-1", &text).unwrap_err();
    assert!(
        reasons.iter().any(|r| r.contains("past the end")),
        "{reasons:?}"
    );
    assert!(!fixture.diagrams_dir().exists());
    assert!(failure_text(&reasons).contains("past the end"));
}

#[test]
fn a_failed_generation_leaves_the_old_diagram_unchanged() {
    let fixture = Fixture::new();
    complete(&fixture.generation(), "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    let before = std::fs::read(fixture.canvas()).unwrap();
    assert!(complete(&fixture.generation(), "run-2", &draft(&[("a", "A", 1, 99)])).is_err());
    assert!(complete(&fixture.generation(), "run-3", "{ nope").is_err());
    assert_eq!(std::fs::read(fixture.canvas()).unwrap(), before);
}

#[test]
fn a_malformed_draft_writes_nothing_and_says_why() {
    let fixture = Fixture::new();
    let reasons = complete(&fixture.generation(), "run-1", "{ not json").unwrap_err();
    assert!(
        reasons.iter().any(|r| r.contains("not valid")),
        "{reasons:?}"
    );
    assert!(!fixture.diagrams_dir().exists());
}

#[test]
fn regenerate_keeps_notes_of_matched_boxes_and_lists_the_rest() {
    let fixture = Fixture::new();
    let notes = fixture.task.path().join("notes");
    std::fs::create_dir_all(&notes).unwrap();
    for name in ["a.md", "b.md"] {
        std::fs::write(notes.join(name), "my note").unwrap();
    }
    complete(
        &fixture.generation(),
        "run-1",
        &draft(&[("a", "A", 1, 5), ("b", "B", 10, 20)]),
    )
    .unwrap();
    let mut old = load(&fixture);
    for node in &mut old.nodes {
        let note = format!("notes/{}.md", node.id);
        node.bongos.get_or_insert_with(Default::default).note = Some(note);
    }
    std::fs::write(fixture.canvas(), render(&old)).unwrap();

    let merged = complete(
        &fixture.generation(),
        "run-2",
        &draft(&[("a", "A", 1, 5), ("c", "C", 21, 30)]),
    )
    .unwrap();
    assert_eq!(
        meta_of(&merged, "a").and_then(|m| m.note.as_deref()),
        Some("notes/a.md")
    );
    assert_eq!(merged.nodes.len(), 2);
    let unattached = merged.bongos.as_ref().unwrap().extra.get("unattached");
    assert_eq!(unattached, Some(&json!(["notes/b.md"])));
    assert_eq!(load(&fixture), merged);
    for name in ["a.md", "b.md"] {
        assert!(notes.join(name).is_file());
    }
}

#[test]
fn the_second_generation_merges_into_the_newest_file() {
    let fixture = Fixture::new();
    complete(&fixture.generation(), "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    let mut edited = load(&fixture);
    edited.nodes[0]
        .bongos
        .get_or_insert_with(Default::default)
        .note = Some("notes/a.md".into());
    std::fs::write(fixture.canvas(), render(&edited)).unwrap();
    let merged = complete(&fixture.generation(), "run-2", &draft(&[("a", "A", 1, 5)])).unwrap();
    assert_eq!(
        meta_of(&merged, "a").and_then(|m| m.note.as_deref()),
        Some("notes/a.md")
    );
}

#[test]
fn c_u_asks_for_the_prompt_starting_from_the_default() {
    let plan = prompt_for(true);
    assert!(plan.ask);
    assert_eq!(plan.initial, "Diagram the async flow of the selection");
    assert!(!prompt_for(false).ask);
}

#[test]
fn scopes_and_slugs() {
    assert_eq!(selection_scope("src/a.rs", 0, 4, 3), "src/a.rs:1-5");
    assert_eq!(selection_scope("src/a.rs", 0, 5, 0), "src/a.rs:1-5");
    assert_eq!(slug_for("src/a.rs:1-5"), "diagram-src-a-rs-1-5");
}

#[test]
fn the_symbol_at_point_is_the_innermost_one_holding_the_row() {
    let symbols = vec![
        ("impl Shop".to_string(), 0, 30),
        ("fn checkout".to_string(), 4, 12),
        ("fn refund".to_string(), 14, 20),
    ];
    assert_eq!(
        symbol_at("src/a.rs", &symbols, 6).as_deref(),
        Some("src/a.rs:5-13 (fn checkout)")
    );
    assert_eq!(
        symbol_at("src/a.rs", &symbols, 13).as_deref(),
        Some("src/a.rs:1-31 (impl Shop)")
    );
    assert_eq!(symbol_at("src/a.rs", &symbols, 31), None);
    assert_eq!(symbol_at("src/a.rs", &[], 0), None);
    assert_eq!(
        slug_for("src/a.rs:5-13 (fn checkout)"),
        "diagram-src-a-rs-5-13-fn-checkout"
    );
}

#[test]
fn the_newest_draft_is_found() {
    let fixture = Fixture::new();
    for name in [
        "diagram-draft-flow.json",
        "diagram-draft-flow-2.json",
        "other.json",
    ] {
        std::fs::write(fixture.task.path().join(name), "{}").unwrap();
    }
    assert_eq!(
        find_draft(fixture.task.path(), "flow", None)
            .unwrap()
            .file_name()
            .unwrap(),
        "diagram-draft-flow-2.json"
    );
    assert!(find_draft(fixture.task.path(), "none", None).is_none());
}

#[test]
fn the_draft_the_run_delivered_wins_over_a_higher_numbered_one() {
    let fixture = Fixture::new();
    for name in ["diagram-draft-flow.json", "diagram-draft-flow-2.json"] {
        std::fs::write(fixture.task.path().join(name), "{}").unwrap();
    }
    let found = |delivered| {
        find_draft(fixture.task.path(), "flow", delivered)
            .unwrap()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned()
    };
    assert_eq!(
        found(Some("diagram-draft-flow.json")),
        "diagram-draft-flow.json"
    );
    // A delivered name that is not there, or not a draft of this slug, is no draft; only a run
    // that recorded no name falls back to the scan.
    for name in ["diagram-draft-flow-9.json", "../outcomes.json"] {
        assert!(find_draft(fixture.task.path(), "flow", Some(name)).is_none());
    }
    assert_eq!(found(None), "diagram-draft-flow-2.json");
}

#[test]
fn a_numbered_draft_of_an_existing_diagram_is_not_taken_for_this_slug() {
    let fixture = Fixture::new();
    let dir = fixture.task.path();
    std::fs::write(dir.join("diagram-draft-flow-2.json"), "{}").unwrap();
    std::fs::create_dir_all(fixture.diagrams_dir()).unwrap();
    std::fs::write(disk::canvas_path(dir, "flow-2"), "{}").unwrap();
    assert!(find_draft(dir, "flow", None).is_none());
    std::fs::write(dir.join("diagram-draft-flow-3.json"), "{}").unwrap();
    assert_eq!(
        find_draft(dir, "flow", None).unwrap(),
        dir.join("diagram-draft-flow-3.json")
    );
}

#[test]
fn another_slugs_draft_is_not_taken_for_this_one() {
    let fixture = Fixture::new();
    for name in ["diagram-draft-flow-bar.json", "diagram-draft-flow-.json"] {
        std::fs::write(fixture.task.path().join(name), "{}").unwrap();
    }
    assert!(find_draft(fixture.task.path(), "flow", None).is_none());
    assert!(
        find_draft(
            fixture.task.path(),
            "flow",
            Some("diagram-draft-flow-bar.json")
        )
        .is_none()
    );
}

#[test]
fn a_generation_never_merges_into_another_scopes_diagram() {
    let fixture = Fixture::new();
    let first = fixture.generation();
    complete(&first, "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    let before = std::fs::read(fixture.canvas()).unwrap();
    let other = Generation {
        scope: "src/a.rs:10-20".into(),
        ..fixture.generation()
    };
    assert!(complete(&other, "run-2", &draft(&[("b", "B", 1, 5)])).is_err());
    assert_eq!(std::fs::read(fixture.canvas()).unwrap(), before);
}

#[test]
fn a_slug_held_by_a_pending_generation_of_another_scope_is_taken() {
    let fixture = Fixture::new();
    let task = fixture.task.path();
    let pending = [("flow".to_string(), "src/a.rs:1-5".to_string())];
    assert_eq!(
        free_slug(task, "flow", "src/a.rs:10-20", &pending),
        "flow-2"
    );
    assert_eq!(free_slug(task, "flow", "src/a.rs:1-5", &pending), "flow");
}

#[test]
fn the_delivered_document_is_read_from_the_newest_attempt() {
    let run_dir = TempDir::new().unwrap();
    assert_eq!(delivered_document(run_dir.path()), None);
    for (attempt, lines) in [
        (1, json!(["Document { name: \"diagram-draft-flow.json\" }"])),
        (
            2,
            json!([
                "Pr { url: \"u\" }",
                "Document { name: \"diagram-draft-flow-2.json\" }"
            ]),
        ),
    ] {
        let dir = run_dir.path().join("attempts").join(attempt.to_string());
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("outcomes.json"), lines.to_string()).unwrap();
    }
    assert_eq!(
        delivered_document(run_dir.path()).as_deref(),
        Some("diagram-draft-flow-2.json")
    );
}

#[test]
fn long_scopes_get_distinct_slugs() {
    let first = slug_for("crates/bongos_diagram_model/src/merge.rs:10-20");
    let second = slug_for("crates/bongos_diagram_model/src/merge.rs:30-40");
    assert_ne!(first, second);
    for slug in [&first, &second] {
        assert!(slug.len() <= SLUG_TEXT_LIMIT + 9, "{slug}");
        assert!(
            slug.chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        );
    }
    assert_eq!(
        first,
        slug_for("crates/bongos_diagram_model/src/merge.rs:10-20")
    );
}

#[test]
fn a_new_generation_takes_a_free_slug_and_only_the_same_scope_merges() {
    let fixture = Fixture::new();
    let (first, second) = ("src/a.rs:1-5", "src/a.rs:10-20");
    let task = fixture.task.path();
    let write = |scope: &str, slug: &str| {
        let generation = Generation {
            slug: slug.into(),
            scope: scope.into(),
            ..fixture.generation()
        };
        complete(&generation, "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    };
    assert_eq!(free_slug(task, "flow", first, &[]), "flow");
    write(first, "flow");
    assert_eq!(
        free_slug(task, "flow", first, &[]),
        "flow",
        "the same scope regenerates"
    );
    assert_eq!(free_slug(task, "flow", second, &[]), "flow-2");
    write(second, "flow-2");
    assert_eq!(free_slug(task, "flow", second, &[]), "flow-2");
    assert_eq!(free_slug(task, "flow", "src/b.rs", &[]), "flow-3");
}

fn note_diagram(path: &Path, note: &str) {
    let mut diagram = disk::load(path).unwrap().unwrap();
    diagram.nodes[0]
        .bongos
        .get_or_insert_with(Default::default)
        .note = Some(note.into());
    std::fs::write(path, render(&diagram)).unwrap();
}

#[test]
fn a_file_changed_before_the_write_is_merged_again() {
    let fixture = Fixture::new();
    complete(&fixture.generation(), "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    let path = fixture.canvas();
    let mut reads = 0;
    let new = disk::load(&path).unwrap().unwrap();
    let merged = write_merged_watching(&path, &new, &mut |attempt| {
        reads += 1;
        if attempt == 0 {
            note_diagram(&path, "notes/late.md");
        }
    })
    .unwrap();
    assert_eq!(reads, 2, "one retry");
    assert_eq!(
        meta_of(&merged, "a").and_then(|m| m.note.as_deref()),
        Some("notes/late.md")
    );
    assert_eq!(load(&fixture), merged);
}

#[test]
fn a_file_that_keeps_changing_is_left_to_its_writer() {
    let fixture = Fixture::new();
    complete(&fixture.generation(), "run-1", &draft(&[("a", "A", 1, 5)])).unwrap();
    let path = fixture.canvas();
    let new = disk::load(&path).unwrap().unwrap();
    let mut reads = 0;
    let error = write_merged_watching(&path, &new, &mut |attempt| {
        reads += 1;
        note_diagram(&path, &format!("notes/{attempt}.md"));
    })
    .unwrap_err();
    assert!(error.contains("kept changing"), "{error}");
    assert_eq!(reads, WRITE_RETRIES + 1);
    let last = format!("notes/{}.md", WRITE_RETRIES);
    assert_eq!(
        meta_of(&load(&fixture), "a").and_then(|m| m.note.as_deref()),
        Some(last.as_str())
    );
}

struct Window {
    workspace: Entity<Workspace>,
    app_state: Arc<AppState>,
}

/// A workspace window with diagrams on and workflows `workflows_on`; the engine, when there is
/// one, is rooted in `roots`.
async fn window<'a>(
    cx: &'a mut TestAppContext,
    workflows_on: bool,
    roots: &Path,
) -> (Window, &'a mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        bongos_workflow::init(cx);
        cx.set_global(bongos_workflow::EngineRoots {
            data_dir: roots.join("data"),
            home: roots.join("home"),
        });
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
                content.workflows.get_or_insert_default().enabled = Some(workflows_on);
            });
        });
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (workspace, cx) = cx.add_window_view(|window, cx| {
        Workspace::new(None, project.clone(), app_state.clone(), window, cx)
    });
    (
        Window {
            workspace,
            app_state,
        },
        cx,
    )
}

fn toast_shown(window: &Window, cx: &mut VisualTestContext) -> bool {
    window.workspace.read_with(cx, |workspace, _| {
        workspace
            .notification_ids()
            .contains(&NotificationId::unique::<DiagramToast>())
    })
}

fn diagram_tab(window: &Window, cx: &mut VisualTestContext) -> Option<ViewRow> {
    window.workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_item_as::<DiagramView>(cx)
            .map(|view| view.read(cx).row())
    })
}

/// Registers a job for "run-1" in `window` and delivers the end of that run in `state`.
fn end_run(window: &Window, fixture: &Fixture, state: RunStatus, cx: &mut VisualTestContext) {
    let workspace = window.workspace.downgrade();
    window.workspace.update_in(cx, |_, window, cx| {
        let job = Job {
            generation: fixture.generation(),
            window: window.window_handle(),
            workspace,
        };
        cx.default_global::<Pending>().0.insert("run-1".into(), job);
    });
    cx.cx.update(|cx| {
        on_event(
            &WorkflowEvent::Changed {
                run: "run-1".into(),
                task_id: "t1".into(),
                state,
            },
            cx,
        )
    });
    cx.run_until_parked();
    cx.cx
        .update(|cx| assert!(cx.global::<Pending>().0.is_empty(), "the job is spent"));
}

fn write_draft(fixture: &Fixture, text: &str) {
    std::fs::write(fixture.task.path().join("diagram-draft-flow.json"), text).unwrap();
}

#[gpui::test]
async fn a_succeeded_run_writes_the_diagram_and_opens_its_tab(cx: &mut TestAppContext) {
    let (fixture, roots) = (Fixture::new(), TempDir::new().unwrap());
    let (window, cx) = window(cx, false, roots.path()).await;
    write_draft(&fixture, &draft(&[("a", "A", 1, 5), ("b", "B", 10, 20)]));
    end_run(&window, &fixture, RunStatus::Succeeded, cx);
    assert_eq!(load(&fixture).nodes.len(), 2);
    assert_eq!(diagram_tab(&window, cx), Some(ViewRow::new("t1", "flow")));
    assert!(!toast_shown(&window, cx));
    let _ = &window.app_state;
}

#[gpui::test]
async fn a_failed_or_cancelled_run_shows_a_toast_and_writes_nothing(cx: &mut TestAppContext) {
    let (fixture, roots) = (Fixture::new(), TempDir::new().unwrap());
    let (window, cx) = window(cx, false, roots.path()).await;
    write_draft(&fixture, &draft(&[("a", "A", 1, 5)]));
    for state in [RunStatus::Failed, RunStatus::Cancelled] {
        end_run(&window, &fixture, state, cx);
        assert!(toast_shown(&window, cx));
        assert!(!fixture.diagrams_dir().exists());
        assert_eq!(diagram_tab(&window, cx), None);
        window
            .workspace
            .update(cx, |workspace, cx| workspace.clear_all_notifications(cx));
    }
}

#[gpui::test]
async fn a_bad_draft_toasts_and_leaves_the_old_diagram_and_tabs_alone(cx: &mut TestAppContext) {
    let (fixture, roots) = (Fixture::new(), TempDir::new().unwrap());
    let (window, cx) = window(cx, false, roots.path()).await;
    for text in ["{ not json".to_string(), draft(&[("a", "A", 1, 99)])] {
        write_draft(&fixture, &text);
        end_run(&window, &fixture, RunStatus::Succeeded, cx);
        assert!(toast_shown(&window, cx), "{text}");
        assert!(!fixture.diagrams_dir().exists());
        assert_eq!(diagram_tab(&window, cx), None);
        window
            .workspace
            .update(cx, |workspace, cx| workspace.clear_all_notifications(cx));
    }
    complete(&fixture.generation(), "run-0", &draft(&[("a", "A", 1, 5)])).unwrap();
    let before = std::fs::read(fixture.canvas()).unwrap();
    write_draft(&fixture, &draft(&[("a", "A", 1, 99)]));
    end_run(&window, &fixture, RunStatus::Succeeded, cx);
    assert!(toast_shown(&window, cx));
    assert_eq!(std::fs::read(fixture.canvas()).unwrap(), before);
    assert_eq!(diagram_tab(&window, cx), None);
}

#[gpui::test]
async fn a_run_with_no_draft_toasts(cx: &mut TestAppContext) {
    let (fixture, roots) = (Fixture::new(), TempDir::new().unwrap());
    let (window, cx) = window(cx, false, roots.path()).await;
    end_run(&window, &fixture, RunStatus::Succeeded, cx);
    assert!(toast_shown(&window, cx));
    assert_eq!(diagram_tab(&window, cx), None);
}

#[gpui::test]
async fn c_u_opens_the_prompt_and_waits_while_a_plain_generate_starts_at_once(
    cx: &mut TestAppContext,
) {
    let (fixture, roots) = (Fixture::new(), TempDir::new().unwrap());
    let (window, cx) = window(cx, false, roots.path()).await;
    let modal_open = |window: &Window, cx: &mut VisualTestContext| {
        window.workspace.read_with(cx, |workspace, cx| {
            workspace.modal_layer().read(cx).has_active_modal()
        })
    };
    let launch_with = |ask: bool, window: &Window, cx: &mut VisualTestContext| {
        let g = fixture.generation();
        window.workspace.update_in(cx, |workspace, window, cx| {
            launch(
                workspace,
                g.task_id,
                g.task_dir,
                g.root,
                g.scope,
                prompt_for(ask),
                window,
                cx,
            )
        });
        cx.run_until_parked();
    };
    launch_with(true, &window, cx);
    assert!(modal_open(&window, cx), "C-u asks for the request");
    assert!(!toast_shown(&window, cx), "nothing started yet");
    launch_with(false, &window, cx);
    assert!(
        toast_shown(&window, cx),
        "a plain generate goes straight to the start"
    );
}

#[gpui::test]
async fn a_refused_start_shows_the_message_and_its_fix_in_the_toast(cx: &mut TestAppContext) {
    let (fixture, roots) = (Fixture::new(), TempDir::new().unwrap());
    let (window, cx) = window(cx, true, roots.path()).await;
    let workspace = window.workspace.downgrade();
    let generation = fixture.generation();
    let text = window.workspace.update_in(cx, |_, window, cx| {
        start_run(generation, window.window_handle(), workspace, cx)
    });
    // No task tree is loaded in the test, which the engine refuses with a fix.
    assert_eq!(
        text,
        "The task tree is not loaded yet. Try again in a moment."
    );
    cx.update(|_, cx| {
        assert!(cx.try_global::<Pending>().is_none_or(|p| p.0.is_empty()));
    });
}

#[test]
fn a_refused_start_shows_its_fix() {
    assert_eq!(
        refusal_text("The agent is not installed.", "Install it."),
        "The agent is not installed. Install it."
    );
    assert_eq!(refusal_text("Nope.", ""), "Nope.");
}

#[test]
fn the_workflow_is_shipped_as_files_and_listed_as_a_template() {
    assert!(
        bongos_workflow::shipped::TEMPLATES
            .iter()
            .any(|template| template.name == WORKFLOW)
    );
    let manifest = include_str!("../../bongos_workflow/shipped/diagram-code/workflow.toml");
    assert!(manifest.contains("name = \"diagram code\""));
    assert!(manifest.contains("allowed_tools = [\"Read\", \"Glob\", \"Grep\", \"Write\"]"));
    assert!(!manifest.contains("kind = \"program\""));
}

#[cfg(unix)]
#[test]
fn a_file_under_a_root_named_through_a_link_is_in_scope() {
    let dir = TempDir::new().unwrap();
    let real = dir.path().join("real");
    std::fs::create_dir_all(real.join("src")).unwrap();
    std::fs::write(real.join("src/a.rs"), "fn a() {}\n").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let real = real.canonicalize().unwrap();
    assert_eq!(
        path_under(&real.join("src/a.rs"), &link).as_deref(),
        Some("src/a.rs")
    );
    assert_eq!(
        path_under(&link.join("src/a.rs"), &link).as_deref(),
        Some("src/a.rs")
    );
    assert_eq!(path_under(&dir.path().join("other.rs"), &link), None);
}
