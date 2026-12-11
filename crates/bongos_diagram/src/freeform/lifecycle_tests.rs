//! New freeform, duplicate diagram and convert to review: the slug and the files on a temporary
//! directory, then the commands on a workspace driven by the test executor.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_diagram_model::format::Extra;
use bongos_diagram_model::{
    CodeBinding, Diagram, DiagramKind, Direction, Node, NodeMeta, NodeType, Published, parse,
    render,
};
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::Project;
use settings::{DiagramDirection, SettingsStore};
use tempfile::TempDir;
use workspace::notifications::NotificationId;
use workspace::{AppState, Workspace};

use super::{
    BIND_A_BOX_FIRST, convert_to_review, copy_diagram, create, duplicate, new_freeform, slugify,
    write_new_freeform,
};
use crate::DiagramSettings;
use crate::actions::DiagramToast;
use crate::store::disk::canvas_path;
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view::{CanvasMode, DiagramView, ViewRow};
use settings::Settings as _;

fn read(task: &Path, slug: &str) -> Diagram {
    let text = std::fs::read_to_string(canvas_path(task, slug)).unwrap();
    parse(slug, &text).unwrap()
}

fn slugs(task: &Path) -> Vec<String> {
    let mut found: Vec<String> = std::fs::read_dir(task.join("diagrams"))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    found.sort();
    found
}

#[test]
fn a_title_becomes_a_slug_of_lowercase_letters_digits_and_dashes() {
    assert_eq!(slugify("billing-ingest"), "billing-ingest");
    assert_eq!(slugify("  Billing Ingest!! v2 "), "billing-ingest-v2");
    assert_eq!(slugify("a__b--c"), "a-b-c");
    assert_eq!(slugify("Ünï"), "n");
    assert_eq!(slugify("???"), "freeform");
    assert_eq!(slugify(""), "freeform");
    assert!(slugify(&"x".repeat(200)).len() <= 60);
}

#[test]
fn a_new_freeform_is_an_empty_freeform_canvas_made_with_the_diagrams_directory() {
    let temp = TempDir::new().unwrap();
    let task = temp.path().join("task");
    assert!(!task.join("diagrams").exists());

    let slug =
        write_new_freeform(&task, "billing-ingest", DiagramDirection::Down, &mut |_| {}).unwrap();

    assert_eq!(slug, "billing-ingest");
    let diagram = read(&task, &slug);
    assert!(diagram.is_freeform());
    assert!(diagram.nodes.is_empty() && diagram.edges.is_empty());
    let meta = diagram.bongos.unwrap();
    assert_eq!(meta.title.as_deref(), Some("billing-ingest"));
    assert_eq!(meta.direction, Some(Direction::Down));
}

#[test]
fn a_second_new_freeform_with_the_same_title_takes_the_next_suffix_and_leaves_the_first() {
    let temp = TempDir::new().unwrap();
    let task = temp.path().join("task");
    write_new_freeform(
        &task,
        "billing-ingest",
        DiagramDirection::Right,
        &mut |_| {},
    )
    .unwrap();
    let first = std::fs::read(canvas_path(&task, "billing-ingest")).unwrap();

    let second = write_new_freeform(
        &task,
        "Billing Ingest",
        DiagramDirection::Right,
        &mut |_| {},
    )
    .unwrap();
    let third = write_new_freeform(
        &task,
        "billing-ingest",
        DiagramDirection::Right,
        &mut |_| {},
    )
    .unwrap();

    assert_eq!(
        (second.as_str(), third.as_str()),
        ("billing-ingest-2", "billing-ingest-3")
    );
    assert_eq!(
        std::fs::read(canvas_path(&task, "billing-ingest")).unwrap(),
        first
    );
}

#[test]
fn a_canvas_made_after_the_listing_is_kept_and_the_new_one_takes_the_next_suffix() {
    let temp = TempDir::new().unwrap();
    let task = temp.path().join("task");
    std::fs::create_dir_all(task.join("diagrams")).unwrap();
    let agent = b"{\"nodes\":[],\"edges\":[],\"by\":\"an agent\"}".to_vec();
    let mut injected = 0;

    let slug = write_new_freeform(
        &task,
        "billing-ingest",
        DiagramDirection::Right,
        &mut |chosen| {
            if injected == 0 {
                assert_eq!(chosen, "billing-ingest");
                std::fs::write(canvas_path(&task, chosen), &agent).unwrap();
            }
            injected += 1;
        },
    )
    .unwrap();

    assert_eq!(slug, "billing-ingest-2");
    assert_eq!(
        std::fs::read(canvas_path(&task, "billing-ingest")).unwrap(),
        agent
    );
    assert!(read(&task, "billing-ingest-2").is_freeform());
    assert_eq!(
        slugs(&task),
        ["billing-ingest-2.canvas", "billing-ingest.canvas"],
        "no temporary file is left"
    );
}

#[test]
fn a_write_that_fails_for_another_reason_returns_the_error_and_writes_nothing() {
    let temp = TempDir::new().unwrap();
    let task = temp.path().join("task");
    // `diagrams` is a file, so the directory cannot be made.
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(task.join("diagrams"), "in the way").unwrap();

    let error = write_new_freeform(&task, "sketch", DiagramDirection::Right, &mut |_| {});

    assert!(error.is_err());
    assert_eq!(
        std::fs::read_to_string(task.join("diagrams")).unwrap(),
        "in the way"
    );
}

/// A task with the diagram `flow`, its boxes `a` and `b` with the notes `notes/flow/a.md` and a
/// shared one, `notes/shared.md`.
fn seed_with_notes(root: &Path) -> PathBuf {
    let task = root.join("task");
    let mut diagram = Diagram::new_freeform("Flow", Direction::Right);
    for (id, note) in [("a", "notes/flow/a.md"), ("b", "notes/shared.md")] {
        let mut node = Node::new(id, NodeType::Text, 0, 0, 160, 60);
        node.bongos = Some(NodeMeta {
            note: Some(note.to_string()),
            ..NodeMeta::default()
        });
        diagram.nodes.push(node);
    }
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&diagram)).unwrap();
    std::fs::create_dir_all(task.join("notes/flow")).unwrap();
    std::fs::write(task.join("notes/flow/a.md"), "note of a").unwrap();
    std::fs::write(task.join("notes/shared.md"), "shared").unwrap();
    task
}

#[test]
fn a_duplicate_copies_the_canvas_and_the_notes_to_a_new_slug_and_leaves_the_source() {
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();

    let slug = copy_diagram(&task, "flow").unwrap();

    assert_eq!(slug, "flow-copy");
    let copy = read(&task, &slug);
    assert_eq!(copy.nodes.len(), 2);
    let notes: Vec<_> = copy
        .nodes
        .iter()
        .map(|node| node.bongos.as_ref().unwrap().note.clone().unwrap())
        .collect();
    assert_eq!(notes, ["notes/flow-copy/a.md", "notes/shared.md"]);
    assert_eq!(
        std::fs::read_to_string(task.join("notes/flow-copy/a.md")).unwrap(),
        "note of a"
    );
    assert_eq!(copy.bongos.unwrap().title.as_deref(), Some("Flow copy"));
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    assert_eq!(
        std::fs::read_to_string(task.join("notes/flow/a.md")).unwrap(),
        "note of a"
    );

    // Again: the next suffix, the first copy untouched.
    let again = copy_diagram(&task, "flow").unwrap();
    assert_eq!(again, "flow-copy-2");
    assert!(task.join("notes/flow-copy-2/a.md").is_file());
}

#[test]
fn a_duplicate_of_a_published_diagram_forgets_the_record_and_the_source_keeps_it() {
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    let path = canvas_path(&task, "flow");
    let mut diagram = read(&task, "flow");
    let published = Published {
        url: Some("https://claude.ai/public/artifacts/flow".to_string()),
        at: Some("2026-01-02T03:04:05Z".to_string()),
        task: Some("t1".to_string()),
        slug: Some("flow".to_string()),
        extra: Extra::new(),
    };
    diagram.bongos.as_mut().unwrap().published = Some(published.clone());
    std::fs::write(&path, render(&diagram)).unwrap();
    let before = std::fs::read(&path).unwrap();

    let slug = copy_diagram(&task, "flow").unwrap();

    let copy_text = std::fs::read_to_string(canvas_path(&task, &slug)).unwrap();
    assert!(!copy_text.contains("published"), "{copy_text}");
    let copy = parse(&slug, &copy_text).unwrap();
    assert_eq!(copy.bongos.as_ref().unwrap().published, None);
    assert_eq!(copy.nodes.len(), 2, "the rest of the canvas is copied");
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(
        read(&task, "flow").bongos.unwrap().published,
        Some(published)
    );
}

#[test]
fn a_stray_note_at_the_new_slug_is_kept_and_the_copy_takes_the_next_suffix() {
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    std::fs::create_dir_all(task.join("notes/flow-copy")).unwrap();
    std::fs::write(task.join("notes/flow-copy/a.md"), "stray").unwrap();

    let slug = copy_diagram(&task, "flow").unwrap();

    assert_eq!(slug, "flow-copy-2");
    assert_eq!(
        std::fs::read_to_string(task.join("notes/flow-copy/a.md")).unwrap(),
        "stray"
    );
    assert!(!canvas_path(&task, "flow-copy").exists());
}

#[test]
fn two_boxes_sharing_a_note_of_the_diagram_get_one_copy_and_the_first_free_slug() {
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    let path = canvas_path(&task, "flow");
    let mut diagram = read(&task, "flow");
    let mut twin = Node::new("c", NodeType::Text, 0, 0, 160, 60);
    twin.bongos = Some(NodeMeta {
        note: Some("notes/flow/a.md".to_string()),
        ..NodeMeta::default()
    });
    diagram.nodes.push(twin);
    std::fs::write(&path, render(&diagram)).unwrap();

    let slug = copy_diagram(&task, "flow").unwrap();

    assert_eq!(slug, "flow-copy");
    let notes: Vec<_> = read(&task, &slug)
        .nodes
        .iter()
        .map(|node| node.bongos.as_ref().unwrap().note.clone().unwrap())
        .collect();
    assert_eq!(
        notes,
        [
            "notes/flow-copy/a.md",
            "notes/shared.md",
            "notes/flow-copy/a.md"
        ]
    );
    assert!(!task.join("notes/flow-copy-2").exists());
}

fn bound_box() -> Node {
    let mut node = Node::new("bound", NodeType::Text, 0, 0, 160, 60);
    node.bongos = Some(NodeMeta {
        code: Some(CodeBinding {
            path: "src/lib.rs".to_string(),
            start_line: 1,
            end_line: 3,
            symbol: None,
            snippet: None,
            state: None,
            proposal: None,
            extra: Extra::new(),
        }),
        ..NodeMeta::default()
    });
    node
}

fn init(cx: &mut TestAppContext, freeform: bool) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.freeform = Some(freeform);
            });
        });
        assert_eq!(DiagramSettings::get_global(cx).freeform, freeform);
        app_state
    })
}

async fn workspace<'a>(
    cx: &'a mut TestAppContext,
    app_state: &Arc<AppState>,
) -> (Entity<Workspace>, &'a mut VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let app_state = app_state.clone();
    cx.add_window_view(|window, cx| Workspace::new(None, project.clone(), app_state, window, cx))
}

fn store(cx: &mut TestAppContext, app_state: &Arc<AppState>, root: &Path) -> Entity<DiagramStore> {
    let state_dir = root.join("state");
    cx.update(|cx| {
        let store = DiagramStore::install(app_state.fs.clone(), cx);
        store.update(cx, |store, _| store.set_state_dir(state_dir));
        store
    })
}

fn tabs(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<(ViewRow, CanvasMode)> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .items_of_type::<DiagramView>(cx)
            .map(|view| (view.read(cx).row(), view.read(cx).mode()))
            .collect()
    })
}

fn toasted(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, _| {
        workspace
            .notification_ids()
            .contains(&NotificationId::unique::<DiagramToast>())
    })
}

fn open_view(
    workspace: &Entity<Workspace>,
    store: &Entity<DiagramStore>,
    task: &Path,
    slug: &str,
    cx: &mut VisualTestContext,
) -> Entity<DiagramView> {
    let view = cx.update(|_, cx| {
        DiagramView::from_row(
            &ViewRow::new("l1", slug),
            Some(task.to_path_buf()),
            store.clone(),
            gpui::WeakEntity::new_invalid(),
            cx,
        )
        .unwrap()
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    cx.run_until_parked();
    view
}

#[gpui::test]
async fn new_freeform_writes_the_canvas_under_the_task_and_opens_it_and_a_second_takes_the_next_slug(
    cx: &mut TestAppContext,
) {
    let app_state = init(cx, false);
    let temp = TempDir::new().unwrap();
    let task = temp.path().join("task");
    store(cx, &app_state, temp.path());
    let (workspace, cx) = workspace(cx, &app_state).await;

    for _ in 0..2 {
        workspace.update_in(cx, |_, window, cx| {
            create(
                "l1".to_string(),
                task.clone(),
                "billing-ingest".to_string(),
                window,
                cx,
            )
        });
        cx.run_until_parked();
    }

    assert!(read(&task, "billing-ingest").is_freeform());
    assert!(read(&task, "billing-ingest-2").is_freeform());
    let mut opened = tabs(&workspace, cx);
    opened.sort_by(|a, b| a.0.slug.cmp(&b.0.slug));
    // With `diagram.freeform` off a freeform file opens in review mode.
    assert_eq!(
        opened,
        [
            (ViewRow::new("l1", "billing-ingest"), CanvasMode::Review),
            (ViewRow::new("l1", "billing-ingest-2"), CanvasMode::Review),
        ]
    );
    assert!(!toasted(&workspace, cx));
}

#[gpui::test]
async fn new_freeform_without_a_current_task_toasts_and_writes_nothing(cx: &mut TestAppContext) {
    let app_state = init(cx, true);
    let (workspace, cx) = workspace(cx, &app_state).await;
    assert!(!toasted(&workspace, cx));

    workspace.update_in(cx, |workspace, window, cx| {
        new_freeform(workspace, window, cx)
    });
    cx.run_until_parked();

    assert!(toasted(&workspace, cx));
    assert!(tabs(&workspace, cx).is_empty());
}

#[gpui::test]
async fn new_freeform_whose_write_fails_toasts_and_opens_nothing(cx: &mut TestAppContext) {
    let app_state = init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = temp.path().join("task");
    std::fs::create_dir_all(&task).unwrap();
    std::fs::write(task.join("diagrams"), "in the way").unwrap();
    store(cx, &app_state, temp.path());
    let (workspace, cx) = workspace(cx, &app_state).await;

    workspace.update_in(cx, |_, window, cx| {
        create("l1".to_string(), task.clone(), "x".to_string(), window, cx)
    });
    cx.run_until_parked();

    assert!(toasted(&workspace, cx));
    assert!(tabs(&workspace, cx).is_empty());
}

#[gpui::test]
async fn duplicate_diagram_copies_the_open_diagram_and_opens_the_copy(cx: &mut TestAppContext) {
    let app_state = init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    let store = store(cx, &app_state, temp.path());
    let (workspace, cx) = workspace(cx, &app_state).await;
    open_view(&workspace, &store, &task, "flow", cx);

    workspace.update_in(cx, |workspace, window, cx| duplicate(workspace, window, cx));
    cx.run_until_parked();

    assert_eq!(read(&task, "flow-copy").nodes.len(), 2);
    assert!(task.join("notes/flow-copy/a.md").is_file());
    let slugs: Vec<String> = tabs(&workspace, cx)
        .into_iter()
        .map(|(row, _)| row.slug)
        .collect();
    assert!(slugs.contains(&"flow".to_string()) && slugs.contains(&"flow-copy".to_string()));
}

#[gpui::test]
async fn convert_to_review_refuses_without_a_bound_box(cx: &mut TestAppContext) {
    let app_state = init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    let store = store(cx, &app_state, temp.path());
    let (workspace, cx) = workspace(cx, &app_state).await;
    let view = open_view(&workspace, &store, &task, "flow", cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.mode()),
        CanvasMode::Freeform
    );
    assert!(!toasted(&workspace, cx));

    let refusal = view.update(cx, |view, cx| super::convert(view, cx));
    workspace.update(cx, |workspace, cx| convert_to_review(workspace, cx));
    cx.run_until_parked();

    assert_eq!(refusal, Err(BIND_A_BOX_FIRST.to_string()));
    assert!(toasted(&workspace, cx));
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    assert_eq!(
        view.read_with(cx, |view, _| view.mode()),
        CanvasMode::Freeform
    );
}

#[gpui::test]
async fn convert_to_review_with_a_bound_box_sets_review_and_the_tab_reopens_in_review_mode(
    cx: &mut TestAppContext,
) {
    let app_state = init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    let mut diagram = read(&task, "flow");
    diagram.nodes.push(bound_box());
    std::fs::write(canvas_path(&task, "flow"), render(&diagram)).unwrap();
    let store = store(cx, &app_state, temp.path());
    store.update(cx, |store, _| {
        store.set_active(Some(ActiveDiagram {
            task_id: "l1".to_string(),
            task_dir: task.clone(),
            slug: "flow".to_string(),
        }))
    });
    let (workspace, cx) = workspace(cx, &app_state).await;
    let view = open_view(&workspace, &store, &task, "flow", cx);
    assert_eq!(
        view.read_with(cx, |view, _| view.mode()),
        CanvasMode::Freeform
    );

    workspace.update(cx, |workspace, cx| convert_to_review(workspace, cx));
    cx.run_until_parked();

    let written = read(&task, "flow");
    assert_eq!(written.bongos.unwrap().kind, Some(DiagramKind::Review));
    assert_eq!(written.nodes.len(), 3, "the unbound boxes stay");
    assert_eq!(
        view.read_with(cx, |view, _| view.mode()),
        CanvasMode::Review
    );
    assert!(!toasted(&workspace, cx));
}

#[gpui::test]
async fn an_agent_binding_counts_as_bound_for_convert_to_review(cx: &mut TestAppContext) {
    let app_state = init(cx, true);
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    let mut diagram = read(&task, "flow");
    let mut node = bound_box();
    node.bongos.as_mut().unwrap().bound_by = Some("agent".to_string());
    diagram.nodes.push(node);
    std::fs::write(canvas_path(&task, "flow"), render(&diagram)).unwrap();
    let store = store(cx, &app_state, temp.path());
    let (workspace, cx) = workspace(cx, &app_state).await;
    let view = open_view(&workspace, &store, &task, "flow", cx);

    let converted = view.update(cx, |view, cx| super::convert(view, cx));
    cx.run_until_parked();

    assert_eq!(converted, Ok(()));
    assert_eq!(
        read(&task, "flow").bongos.unwrap().kind,
        Some(DiagramKind::Review)
    );
}

#[test]
fn a_duplicate_is_told_its_slug_before_any_file_of_the_copy_is_written() {
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());
    // The first slug is taken by a stray note, so the copy asks again for the next one.
    std::fs::create_dir_all(task.join("notes/flow-copy")).unwrap();
    std::fs::write(task.join("notes/flow-copy/a.md"), "stray").unwrap();
    let mut asked = Vec::new();

    let slug = super::copy_diagram_hiding(&task, "flow", &mut |new_slug| {
        assert!(
            !task.join(format!("notes/{new_slug}/a.md")).exists() || new_slug == "flow-copy",
            "{new_slug} has a note before it is hidden"
        );
        assert!(!canvas_path(&task, new_slug).exists());
        asked.push(new_slug.to_string());
        Ok(())
    })
    .unwrap();

    assert_eq!(asked, ["flow-copy", "flow-copy-2"]);
    assert_eq!(slug, "flow-copy-2");
}

#[test]
fn a_duplicate_whose_hiding_fails_writes_nothing() {
    let temp = TempDir::new().unwrap();
    let task = seed_with_notes(temp.path());

    let error = super::copy_diagram_hiding(&task, "flow", &mut |_| {
        Err(std::io::Error::other("not hidden"))
    });

    assert!(error.is_err());
    assert!(!task.join("notes/flow-copy").exists());
    assert!(!canvas_path(&task, "flow-copy").exists());
}
