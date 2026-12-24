//! The outline file beside a freeform canvas: real files in a temporary directory, the debounce
//! driven by the test executor's clock.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_diagram_model::{Diagram, Direction, Node, NodeType, render};
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, Visibility, layout, read_artifacts};
use fs::{FakeFs, RealFs};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{self as outline_file, DEBOUNCE, header};
use crate::DiagramSettings;
use crate::freeform::commit::commit;
use crate::store::DiagramStore;
use crate::store::artifacts::describe_with;
use crate::store::disk::{canvas_path, outline_path};
use crate::store::edit::DiagramEdit;
use crate::view::{DiagramView, ViewRow};

fn init(cx: &mut TestAppContext, freeform: bool) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        set_freeform(cx, freeform);
        set_work(cx, true);
    });
}

fn set_work(cx: &mut gpui::App, enabled: bool) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            content.work.get_or_insert_default().enabled = Some(enabled);
            content.project_repository.get_or_insert_default().enabled = Some(false);
        });
    });
}

fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n"
    )
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The work root under `temp`, by its canonical path as the work store reads it.
fn root(temp: &TempDir) -> PathBuf {
    std::fs::canonicalize(temp.path()).unwrap().join("work")
}

fn work_store(cx: &mut TestAppContext, root: &Path) -> Entity<WorkStore> {
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.to_path_buf());
    cx.new(|cx| WorkStore::new(fs, dirs, cx))
}

/// Waits for the first load of `work` (a write waits for it) by writing the canvas's description.
async fn loaded(work: &Entity<WorkStore>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        describe_with(
            work,
            WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
            "l1",
            "flow",
            2,
            cx,
        )
    })
    .await
    .unwrap();
}

fn visibility_of(task: &Path, key: &str) -> Option<Visibility> {
    read_artifacts(&layout::artifacts_file(task))
        .ok()?
        .artifacts
        .into_iter()
        .find(|entry| entry.path == key)
        .and_then(|entry| entry.visibility)
}

fn set_freeform(cx: &mut gpui::App, freeform: bool) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, |content| {
            let diagram = content.diagram.get_or_insert_default();
            diagram.enabled = Some(true);
            diagram.freeform = Some(freeform);
        });
    });
}

fn boxed(id: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node
}

/// A project under the work root `root` with the task `l1`, whose diagram `flow` has two boxes,
/// freeform or review. Returns the task's directory.
fn seed(root: &Path, freeform: bool) -> PathBuf {
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &task_toml("l1", "Backfill"));
    let mut diagram = if freeform {
        Diagram::new_freeform("Flow", Direction::Right)
    } else {
        Diagram::default()
    };
    diagram.nodes = vec![boxed("a", 0), boxed("b", 220)];
    let path = canvas_path(&task, "flow");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, render(&diagram)).unwrap();
    task
}

/// Seeds the task under `temp` and a work store over it, loaded.
async fn seeded(
    cx: &mut TestAppContext,
    temp: &TempDir,
    freeform: bool,
) -> (PathBuf, Entity<WorkStore>) {
    let root = root(temp);
    let task = seed(&root, freeform);
    let work = work_store(cx, &root);
    loaded(&work, cx).await;
    (task, work)
}

async fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    freeform: bool,
) -> (
    PathBuf,
    Entity<DiagramStore>,
    Entity<DiagramView>,
    &'a mut VisualTestContext,
) {
    let (task, work) = seeded(cx, temp, freeform).await;
    let (store, view, cx) = open_tab(cx, temp, &task, work);
    (task, store, view, cx)
}

/// Opens a tab on the diagram `flow` of the task in `task`, which writes through `work`.
fn open_tab<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    task: &Path,
    work: Entity<WorkStore>,
) -> (
    Entity<DiagramStore>,
    Entity<DiagramView>,
    &'a mut VisualTestContext,
) {
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    });
    let (view, cx) = cx.add_window_view({
        let (task, store) = (task.to_path_buf(), store.clone());
        move |_, cx| {
            let mut view = DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            );
            view.set_work_store(Some(work));
            view
        }
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
    (store, view, cx)
}

fn outline(task: &Path) -> String {
    std::fs::read_to_string(outline_path(task, "flow")).unwrap()
}

fn runs(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> usize {
    view.read_with(cx, |view, _| view.freeform.outline_file.runs())
}

fn add_box(view: &Entity<DiagramView>, id: &str, x: i64, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| {
        commit(
            view,
            "add box",
            vec![DiagramEdit::AddNode(boxed(id, x))],
            cx,
        )
        .unwrap();
    });
}

#[gpui::test]
async fn opening_writes_the_outline_with_its_header_and_the_boxes(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, _, _cx) = open(cx, &temp, true).await;

    let text = outline(&task);
    assert!(
        text.starts_with("generated from flow.canvas; edit the canvas, not this file\n"),
        "{text}"
    );
    assert_eq!(header("flow"), text.lines().next().unwrap());
    assert!(text.contains("# Outline: Flow") && text.contains("- a ") && text.contains("- b "));
    assert!(!text.contains("- c "));
}

#[gpui::test]
async fn an_edit_regenerates_the_outline_listing_the_new_box_after_the_debounce(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true).await;
    assert!(!outline(&task).contains("- c "));
    let before = runs(&view, cx);

    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    assert!(
        !outline(&task).contains("- c "),
        "the write waits for the debounce"
    );

    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();

    assert!(outline(&task).contains("- c "), "{}", outline(&task));
    assert_eq!(runs(&view, cx), before + 1);
    view.read_with(cx, |view, _| {
        assert_eq!(view.freeform.outline_file.failure(), None);
        assert!(!view.freeform.outline_file.busy());
    });
}

#[gpui::test]
async fn a_burst_of_edits_writes_the_outline_once(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true).await;
    let before = runs(&view, cx);

    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    add_box(&view, "d", 660, cx);
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();

    let text = outline(&task);
    assert!(text.contains("- c ") && text.contains("- d "));
    assert_eq!(runs(&view, cx), before + 1);
}

#[gpui::test]
async fn changes_during_a_regeneration_cause_exactly_one_more_and_the_last_write_is_the_newest(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true).await;
    let before = runs(&view, cx);

    // The first request starts a run; the two after it arrive while it is running.
    let (first, second, third) = view.update(cx, |view, cx| {
        (
            outline_file::ensure_current(view, cx),
            outline_file::ensure_current(view, cx),
            outline_file::ensure_current(view, cx),
        )
    });
    cx.run_until_parked();

    first.await.unwrap();
    second.await.unwrap();
    third.await.unwrap();
    // One run for the first, and exactly one more for the two that came during it.
    assert_eq!(runs(&view, cx), before + 2);

    // An edit while nothing runs is one more, and the file ends as the newest canvas.
    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();
    assert_eq!(runs(&view, cx), before + 3);
    let newest = view.read_with(cx, |view, _| {
        outline_file::text("flow", view.diagram().unwrap(), &[])
    });
    assert_eq!(outline(&task), newest);
    assert!(newest.contains("- c "));
}

#[gpui::test]
async fn a_failed_write_is_reported_to_the_send_and_retried_by_the_next_change(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let (task, work) = seeded(cx, &temp, true).await;
    // A directory where the file belongs: the atomic rename cannot replace it.
    let blocked = outline_path(&task, "flow");
    std::fs::create_dir_all(&blocked).unwrap();
    let (_, view, cx) = open_tab(cx, &temp, &task, work);
    view.read_with(cx, |view, _| {
        assert!(view.freeform.outline_file.failure().is_some());
    });

    let refusal = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    cx.run_until_parked();
    let reason = refusal.await.unwrap_err();
    assert!(reason.contains("could not write"), "{reason}");

    std::fs::remove_dir_all(&blocked).unwrap();
    add_box(&view, "c", 440, cx);
    cx.run_until_parked();
    cx.executor().advance_clock(DEBOUNCE * 2);
    cx.run_until_parked();

    assert!(outline(&task).contains("- c "));
    view.read_with(cx, |view, _| {
        assert_eq!(view.freeform.outline_file.failure(), None);
    });
    let ok = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    cx.run_until_parked();
    ok.await.unwrap();
}

#[gpui::test]
async fn a_review_tab_writes_no_outline(cx: &mut TestAppContext) {
    init(cx, false);
    let temp = TempDir::new().unwrap();
    let (task, _, view, cx) = open(cx, &temp, true).await;

    let none = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    cx.run_until_parked();
    none.await.unwrap();

    assert!(!outline_path(&task, "flow").exists());
    assert!(canvas_path(&task, "flow").exists());
}

/// Gives the canvas `flow` of the task in `task` an explicit human-only entry; the outline has none.
fn hide_canvas(task: &Path) {
    write(
        &layout::artifacts_file(task),
        "schema = 1\n\n[[artifact]]\npath = \"diagrams/flow.canvas\"\ndescription = \"\"\n\
         visibility = \"human-only\"\n",
    );
}

#[gpui::test]
async fn the_outline_of_a_human_only_canvas_is_hidden_before_it_is_written(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let root = root(&temp);
    let task = seed(&root, true);
    hide_canvas(&task);
    let work = work_store(cx, &root);
    loaded(&work, cx).await;
    assert_eq!(visibility_of(&task, "diagrams/flow.outline.md"), None);

    let (_, view, cx) = open_tab(cx, &temp, &task, work);
    let written = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    written.await.unwrap();

    assert!(outline(&task).contains("- a "));
    assert_eq!(
        visibility_of(&task, "diagrams/flow.outline.md"),
        Some(Visibility::HumanOnly)
    );
    assert_eq!(
        visibility_of(&task, "diagrams/flow.canvas"),
        Some(Visibility::HumanOnly)
    );
}

#[gpui::test]
async fn a_failed_hide_ends_the_run_unwritten_and_is_retried_when_the_work_store_changes(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let root = root(&temp);
    let task = seed(&root, true);
    hide_canvas(&task);
    let work = work_store(cx, &root);
    loaded(&work, cx).await;
    // The manifest cannot be written (a directory is in its place): the hide fails.
    let manifest = layout::artifacts_file(&task);
    std::fs::remove_file(&manifest).unwrap();
    std::fs::create_dir(&manifest).unwrap();

    let (_, view, cx) = open_tab(cx, &temp, &task, work.clone());
    let refusal = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    let reason = refusal.await.unwrap_err();
    assert!(reason.contains("could not hide the outline"), "{reason}");
    assert!(!outline_path(&task, "flow").exists());

    // The manifest is back and the work store changes: the run is tried again and writes.
    std::fs::remove_dir(&manifest).unwrap();
    hide_canvas(&task);
    work.update(cx, |_, cx| cx.notify());
    let written = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    written.await.unwrap();
    assert!(outline_path(&task, "flow").exists());
    assert!(outline(&task).contains("- a "));
    assert_eq!(
        visibility_of(&task, "diagrams/flow.outline.md"),
        Some(Visibility::HumanOnly)
    );
}

#[gpui::test]
async fn a_human_only_canvas_of_a_task_with_errors_refuses_the_outline(cx: &mut TestAppContext) {
    init(cx, true);
    let temp = TempDir::new().unwrap();
    let root = root(&temp);
    let task = seed(&root, true);
    // An unreadable manifest makes the canvas human-only and gives the task an error badge, so no
    // entry can hide the outline.
    write(&layout::artifacts_file(&task), "schema = 1\n[[artifact\n");
    let work = work_store(cx, &root);
    // The describe waits for the first load, then is refused by the same errors.
    let described = cx.update(|cx| {
        describe_with(
            &work,
            WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
            "l1",
            "flow",
            2,
            cx,
        )
    });
    assert!(described.await.is_err());

    let check = cx.update(|cx| {
        outline_file::check_visibility(
            Some(work.clone()),
            "l1",
            "flow",
            "diagrams/flow.outline.md",
            cx,
        )
    });
    let outline_file::VisibilityCheck::Refuse(reason, watched) = check else {
        panic!("the outline is not refused");
    };
    assert!(
        reason.contains("it could not be hidden from agents"),
        "{reason}"
    );
    assert!(watched.is_some(), "the work store is watched to try again");
    assert!(!outline_path(&task, "flow").exists());
}

#[gpui::test]
async fn no_outline_is_written_until_the_work_store_is_loaded(cx: &mut TestAppContext) {
    init(cx, true);
    cx.update(|cx| set_work(cx, false));
    let temp = TempDir::new().unwrap();
    let root = root(&temp);
    let task = seed(&root, true);
    hide_canvas(&task);
    // Disabled, the store never loads: whether the canvas is human-only cannot be told.
    let work = work_store(cx, &root);
    let (_, view, cx) = open_tab(cx, &temp, &task, work.clone());

    assert!(!outline_path(&task, "flow").exists());
    view.read_with(cx, |view, _| {
        let failure = view.freeform.outline_file.failure().unwrap_or_default();
        assert!(
            failure.contains("the work store is not loaded"),
            "{failure}"
        );
    });
    let refusal = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    cx.run_until_parked();
    let reason = refusal.await.unwrap_err();
    assert!(reason.contains("the work store is not loaded"), "{reason}");
    assert!(!outline_path(&task, "flow").exists());

    // Once it loads, the outline is hidden and written.
    cx.update(|_, cx| set_work(cx, true));
    loaded(&work, cx).await;
    let written = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    written.await.unwrap();

    assert!(outline(&task).contains("- a "));
    assert_eq!(
        visibility_of(&task, "diagrams/flow.outline.md"),
        Some(Visibility::HumanOnly)
    );
    view.read_with(cx, |view, _| {
        assert_eq!(view.freeform.outline_file.failure(), None);
    });
}

#[gpui::test]
async fn the_outline_is_retried_when_a_work_store_appears_after_a_refusal_with_none(
    cx: &mut TestAppContext,
) {
    init(cx, true);
    cx.update(|cx| set_work(cx, true));
    let temp = TempDir::new().unwrap();
    let root = root(&temp);
    let task = seed(&root, true);
    hide_canvas(&task);
    // No work store, given or global: the outline is refused with nothing to watch.
    let fs = FakeFs::new(cx.executor());
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(temp.path().join("state"));
        store
    });
    let (view, cx) = cx.add_window_view({
        let (task, store) = (task.clone(), store.clone());
        move |_, cx| {
            DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        }
    });
    cx.run_until_parked();
    assert!(!outline_path(&task, "flow").exists());
    view.read_with(cx, |view, _| {
        let failure = view.freeform.outline_file.failure().unwrap_or_default();
        assert!(
            failure.contains("the work store is not available"),
            "{failure}"
        );
    });
    let before = runs(&view, cx);

    // A work store appears and the view is given it: the run is tried again.
    cx.executor().allow_parking();
    let dirs = WorkDirs::for_test(root.clone());
    let work = cx.update(|_, cx| {
        let fs = Arc::new(RealFs::new(None, cx.background_executor().clone()));
        let work = cx.new(|cx| WorkStore::new(fs, dirs, cx));
        view.update(cx, |view, _| view.set_work_store(Some(work.clone())));
        work
    });
    loaded(&work, cx).await;
    cx.run_until_parked();
    assert!(runs(&view, cx) > before);
    let written = view.update(cx, |view, cx| outline_file::ensure_current(view, cx));
    written.await.unwrap();
    assert!(outline_path(&task, "flow").exists());
    assert_eq!(
        visibility_of(&task, "diagrams/flow.outline.md"),
        Some(Visibility::HumanOnly)
    );
}

#[test]
fn a_human_only_note_is_left_out_of_the_outline() {
    use crate::notes::{BoxNotes, DiagramNotes, NoteRow};
    use std::collections::HashSet;

    let temp = TempDir::new().unwrap();
    let task = temp.path();
    write(&task.join("notes/flow/open.md"), "shared words");
    write(&task.join("notes/flow/secret.md"), "secret words");
    let row = |name: &str| NoteRow {
        path: format!("notes/flow/{name}.md"),
        title: name.to_string(),
        links: Vec::new(),
    };
    let notes = DiagramNotes {
        boxes: vec![BoxNotes {
            box_id: "a".to_string(),
            title: "A".to_string(),
            notes: vec![row("open"), row("secret")],
        }],
        unattached: Vec::new(),
    };
    let hidden = HashSet::from(["notes/flow/secret.md".to_string()]);

    let listed = super::outline_notes(task, &notes, &hidden);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].text, "shared words");
}

#[gpui::test]
async fn hidden_notes_lists_the_notes_the_manifest_makes_human_only(cx: &mut TestAppContext) {
    use crate::notes::{BoxNotes, DiagramNotes, NoteRow};

    init(cx, true);
    let temp = TempDir::new().unwrap();
    let root = root(&temp);
    let task = seed(&root, true);
    write(
        &layout::artifacts_file(&task),
        "schema = 1\n\n[[artifact]]\npath = \"notes/flow/secret.md\"\ndescription = \"\"\n\
         visibility = \"human-only\"\n",
    );
    let work = work_store(cx, &root);
    loaded(&work, cx).await;
    let row = |name: &str| NoteRow {
        path: format!("notes/flow/{name}.md"),
        title: name.to_string(),
        links: Vec::new(),
    };
    let notes = DiagramNotes {
        boxes: vec![BoxNotes {
            box_id: "a".to_string(),
            title: "A".to_string(),
            notes: vec![row("open"), row("secret")],
        }],
        unattached: Vec::new(),
    };

    let hidden = cx.update(|cx| super::hidden_notes(Some(&work), "l1", &notes, cx));
    assert_eq!(
        hidden.into_iter().collect::<Vec<_>>(),
        vec!["notes/flow/secret.md".to_string()]
    );
    // Whether a note is human-only cannot be told without the work store: all are left out.
    let unknown = cx.update(|cx| super::hidden_notes(None, "l1", &notes, cx));
    assert_eq!(unknown.len(), 2);
}

#[gpui::test]
async fn an_export_of_a_human_only_diagram_is_hidden_before_it_is_written(cx: &mut TestAppContext) {
    use crate::freeform::export::{ExportFormat, export_to};

    init(cx, true);
    let temp = TempDir::new().unwrap();
    let root = root(&temp);
    let task = seed(&root, true);
    hide_canvas(&task);
    let work = work_store(cx, &root);
    loaded(&work, cx).await;
    assert_eq!(visibility_of(&task, "exports/flow.svg"), None);

    let (_, view, cx) = open_tab(cx, &temp, &task, work);
    let path = task.join("exports").join("flow.svg");
    let written = cx.update(|_, cx| {
        export_to(
            &view,
            ExportFormat::Svg,
            "<svg/>".to_string(),
            1,
            path.clone(),
            cx,
        )
    });
    written.await.unwrap();

    assert_eq!(std::fs::read_to_string(&path).unwrap(), "<svg/>");
    assert_eq!(
        visibility_of(&task, "exports/flow.svg"),
        Some(Visibility::HumanOnly)
    );
}

#[test]
fn the_default_export_keys_belong_to_the_diagram() {
    use crate::store::artifacts::export_key;
    assert_eq!(export_key("flow", "svg"), "exports/flow.svg");
    assert_eq!(export_key("flow", "png"), "exports/flow.png");
}
