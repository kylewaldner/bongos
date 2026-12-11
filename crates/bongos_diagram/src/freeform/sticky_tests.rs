//! Sticky notes of a freeform diagram: the note tool on a box and on empty canvas, a writer racing
//! for the number, anchoring by drop, deleting, and a failed note write. Real files in a temporary
//! directory, a real work store where a box note needs one, a fake clock and the test executor.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_diagram_model::layout::Point as World;
use bongos_diagram_model::{Diagram, Direction, Node, NodeRole, NodeType, parse, render};
use bongos_notes_model::rows::{PrefixChoice, Scope, ScopeListing, rows};
use bongos_notes_model::scan;
use bongos_review_model::{Clock, FakeClock};
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, Visibility, layout, read_artifacts};
use fs::{FakeFs, RealFs};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, Modifiers, MouseButton,
    TestAppContext, VisualTestContext,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::{card_text, first_lines, set_commit, set_seams, take_adding, take_created};
use crate::DiagramSettings;
use crate::actions::{DeleteSelection, NoteTool, SelectTool};
use crate::freeform::select;
use crate::notes::UNATTACHED_HEADING;
use crate::paint::ViewportTransform;
use crate::store::DiagramStore;
use crate::store::artifacts::{describe_with, toggle_human_only};
use crate::store::disk::canvas_path;
use crate::store::edit::EditError;
use crate::view::{DiagramView, ViewRow};

/// 2000-02-29.
const DAY_ONE: u64 = 951_782_400;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.freeform = Some(true);
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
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

fn boxed(id: &str, title: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# {title}"));
    node
}

/// A project under `root` with the task `l1`, whose freeform diagram `flow` has the boxes `queue`
/// and `worker`. Returns the task's directory.
fn seed(root: &Path) -> PathBuf {
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &task_toml("l1", "Backfill"));
    let mut diagram = Diagram::new_freeform("Flow", Direction::Right);
    diagram.nodes = vec![boxed("queue", "Queue", 0), boxed("worker", "Worker", 220)];
    write(&canvas_path(&task, "flow"), &render(&diagram));
    task
}

/// A work store over `root`, loaded: a box note is written through it.
async fn work_store(cx: &mut TestAppContext, root: &Path) -> Entity<WorkStore> {
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.to_path_buf());
    let work = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    cx.update(|cx| {
        describe_with(
            &work,
            WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
            "l1",
            "flow",
            2,
            cx,
        )
    })
    .await
    .unwrap();
    work
}

/// Opens the freeform tab on `flow` of the task in `task`, at zoom 1 with the origin of the
/// diagram 100 pixels in, writing box notes through `work` when given.
fn open_tab<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    task: &Path,
    work: Option<Entity<WorkStore>>,
) -> (Entity<DiagramView>, &'a mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    let state = temp.path().join("state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state);
        store
    });
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::at_unix_seconds(DAY_ONE));
    let (view, cx) = cx.add_window_view({
        let task = task.to_path_buf();
        move |_, cx| {
            let mut view = DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            );
            view.set_clock(clock);
            view.set_work_store(work);
            view
        }
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle(cx), cx)
    });
    cx.run_until_parked();
    view.update(cx, |view, cx| {
        view.set_transform(ViewportTransform::new(World::new(-100.0, -100.0), 1.0), cx)
    });
    cx.update(|window, cx| window.draw(cx).clear());
    (view, cx)
}

/// The tab with a work store, which sticky notes are written through.
async fn open<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
) -> (PathBuf, Entity<DiagramView>, &'a mut VisualTestContext) {
    init(cx);
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    let (view, cx) = open_tab(cx, temp, &task, Some(work));
    (task, view, cx)
}

fn at(
    view: &Entity<DiagramView>,
    x: f64,
    y: f64,
    cx: &mut VisualTestContext,
) -> gpui::Point<gpui::Pixels> {
    view.read_with(cx, |view, _| {
        view.viewport.get().origin + view.transform().to_screen(World::new(x, y))
    })
}

/// A click at the diagram point (`x`, `y`) with the active tool.
fn click(view: &Entity<DiagramView>, x: f64, y: f64, cx: &mut VisualTestContext) {
    let position = at(view, x, y, cx);
    cx.simulate_mouse_down(position, MouseButton::Left, Modifiers::none());
    cx.simulate_mouse_up(position, MouseButton::Left, Modifiers::none());
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

/// A drag from (`from`) to (`to`) with Alt held, so nothing snaps.
fn drag(view: &Entity<DiagramView>, from: (f64, f64), to: (f64, f64), cx: &mut VisualTestContext) {
    let alt = Modifiers {
        alt: true,
        ..Modifiers::none()
    };
    let (start, end) = (at(view, from.0, from.1, cx), at(view, to.0, to.1, cx));
    cx.simulate_mouse_down(start, MouseButton::Left, alt);
    cx.simulate_mouse_move(end, MouseButton::Left, alt);
    cx.simulate_mouse_up(end, MouseButton::Left, alt);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

/// A click of the note tool on empty canvas, waiting for the sticky note and its node.
async fn sticky_at(view: &Entity<DiagramView>, x: f64, y: f64, cx: &mut VisualTestContext) {
    click(view, x, y, cx);
    let created = view.update(cx, |view, _| take_created(view)).unwrap();
    created.await;
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

/// The visibility the manifest of the task in `task` gives `key`, if it lists it.
fn visibility_of(task: &Path, key: &str) -> Option<Visibility> {
    read_artifacts(&layout::artifacts_file(task))
        .ok()?
        .artifacts
        .into_iter()
        .find(|entry| entry.path == key)
        .and_then(|entry| entry.visibility)
}

/// A click of the note tool on a box, waiting for its note and the canvas write behind it.
async fn note_on_box(view: &Entity<DiagramView>, x: f64, y: f64, cx: &mut VisualTestContext) {
    click(view, x, y, cx);
    let adding = view.update(cx, |view, _| take_adding(view)).unwrap();
    adding.await;
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

fn on_disk(task: &Path) -> Diagram {
    parse(
        "flow",
        &std::fs::read_to_string(canvas_path(task, "flow")).unwrap(),
    )
    .unwrap()
}

fn node_on_disk(task: &Path, id: &str) -> Option<Node> {
    on_disk(task).nodes.into_iter().find(|node| node.id == id)
}

fn parent_of(node: &Node) -> Option<String> {
    node.bongos.as_ref().and_then(|meta| meta.parent.clone())
}

fn notes_of(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.notes()
            .of_box(id)
            .iter()
            .map(|row| row.path.clone())
            .collect()
    })
}

fn unattached(view: &Entity<DiagramView>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |view, _| {
        view.notes()
            .unattached
            .iter()
            .map(|row| row.path.clone())
            .collect()
    })
}

fn card(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) -> Option<String> {
    view.read_with(cx, |view, _| card_text(view, id))
}

fn delete(view: &Entity<DiagramView>, id: &str, cx: &mut VisualTestContext) {
    view.update(cx, |view, cx| select::select(view, id, cx));
    cx.dispatch_action(DeleteSelection);
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear());
}

fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn sticky_card_lines_skip_the_header_and_blank_lines() {
    let text = "# Queue\ndiagram: diagrams/flow.canvas \u{b7} box: queue\n\n## 2000-02-29\nretries \
                pile up\none\ntwo\nthree\n";
    assert_eq!(first_lines(text), "Queue\n2000-02-29\nretries pile up\none");
    assert_eq!(first_lines(""), "");
}

#[gpui::test]
async fn sticky_n_on_the_queue_box_makes_its_box_note_and_a_card_shows_its_text(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    let (view, cx) = open_tab(cx, &temp, &task, Some(work));

    cx.dispatch_action(NoteTool);
    note_on_box(&view, 20.0, 20.0, cx).await;

    let key = "notes/flow/queue.md";
    assert_eq!(
        std::fs::read_to_string(task.join(key)).unwrap(),
        "# Queue\ndiagram: diagrams/flow.canvas \u{b7} box: queue\n"
    );
    let queue = node_on_disk(&task, "queue").unwrap();
    assert_eq!(
        queue.bongos.as_ref().and_then(|meta| meta.note.as_deref()),
        Some(key)
    );
    assert_eq!(notes_of(&view, "queue", cx), [key]);
    assert_eq!(card(&view, "queue", cx).as_deref(), Some("Queue"));
    let beside = view.read_with(cx, |view, _| super::cards(view));
    assert!(
        beside[0].rect.x > 160.0 && !beside[0].on_sticky,
        "{beside:?}"
    );

    // Deleting the box keeps its note, listed under "Unattached".
    delete(&view, "queue", cx);
    assert!(node_on_disk(&task, "queue").is_none());
    assert!(task.join(key).is_file());
    assert_eq!(unattached(&view, cx), [key]);
    assert_eq!(card(&view, "queue", cx), None);
}

#[gpui::test]
async fn sticky_a_click_on_empty_canvas_makes_sticky_1_and_its_node_which_read_notes_attaches(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open(cx, &temp).await;
    assert!(!task.join("notes").exists());

    cx.dispatch_action(NoteTool);
    sticky_at(&view, 400.0, 300.0, cx).await;

    let key = "notes/flow/sticky-1.md";
    assert_eq!(
        std::fs::read_to_string(task.join(key)).unwrap(),
        "# Sticky 1\ndiagram: diagrams/flow.canvas \u{b7} box: sticky-1\n"
    );
    let node = node_on_disk(&task, "sticky-1").unwrap();
    assert_eq!(node.node_type, NodeType::File);
    assert_eq!(node.file.as_deref(), Some(key));
    assert_eq!(
        node.bongos.as_ref().and_then(|meta| meta.role.clone()),
        Some(NodeRole::Sticky)
    );
    assert_eq!(
        (node.x(), node.y()),
        (300.0, 240.0),
        "centered on the click"
    );
    assert_eq!(parent_of(&node), None, "anchored to nothing");
    assert_eq!(notes_of(&view, "sticky-1", cx), [key]);
    assert!(unattached(&view, cx).is_empty());
    assert_eq!(card(&view, "sticky-1", cx).as_deref(), Some("Sticky 1"));
    assert_eq!(
        view.read_with(cx, |view, _| view.selected().map(str::to_string)),
        Some("sticky-1".to_string())
    );
}

#[gpui::test]
async fn sticky_a_sticky_2_written_after_the_listing_is_kept_and_the_new_one_is_sticky_3(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open(cx, &temp).await;
    write(&task.join("notes/flow/sticky-1.md"), "# One\n");
    let agent = "# The agent's note\nwritten while the person clicked\n";
    let racing = task.join("notes/flow/sticky-2.md");
    view.update(cx, |view, _| {
        set_seams(
            view,
            move || {
                if !racing.exists() {
                    std::fs::write(&racing, agent)?;
                }
                Ok(())
            },
            |path, bytes| crate::write_new::write_new(path, bytes),
        )
    });

    cx.dispatch_action(NoteTool);
    sticky_at(&view, 400.0, 300.0, cx).await;

    assert_eq!(
        std::fs::read(task.join("notes/flow/sticky-2.md")).unwrap(),
        agent.as_bytes(),
        "the agent's note is byte-identical"
    );
    assert!(task.join("notes/flow/sticky-3.md").is_file());
    assert_eq!(
        names_in(&task.join("notes/flow")),
        ["sticky-1.md", "sticky-2.md", "sticky-3.md"]
    );
    assert!(node_on_disk(&task, "sticky-3").is_some());
    assert!(node_on_disk(&task, "sticky-2").is_none());
    assert_eq!(notes_of(&view, "sticky-3", cx), ["notes/flow/sticky-3.md"]);
    assert_eq!(
        unattached(&view, cx),
        ["notes/flow/sticky-1.md", "notes/flow/sticky-2.md"]
    );
}

#[gpui::test]
async fn sticky_dropping_it_on_a_box_anchors_it(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open(cx, &temp).await;
    cx.dispatch_action(NoteTool);
    sticky_at(&view, 400.0, 300.0, cx).await;
    cx.dispatch_action(SelectTool);

    // Its center lands on `queue` (0, 0, 160 by 60).
    drag(&view, (400.0, 300.0), (80.0, 30.0), cx);
    let node = node_on_disk(&task, "sticky-1").unwrap();
    assert_eq!(parent_of(&node), Some("queue".to_string()));

    // Dropped on empty canvas, it lets go.
    drag(&view, (80.0, 30.0), (400.0, 400.0), cx);
    let node = node_on_disk(&task, "sticky-1").unwrap();
    assert_eq!(parent_of(&node), None);
}

#[gpui::test]
async fn sticky_deleting_the_node_leaves_the_file_listed_under_unattached(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open(cx, &temp).await;
    cx.dispatch_action(NoteTool);
    sticky_at(&view, 400.0, 300.0, cx).await;
    let key = "notes/flow/sticky-1.md";
    let text = std::fs::read(task.join(key)).unwrap();

    delete(&view, "sticky-1", cx);
    assert!(node_on_disk(&task, "sticky-1").is_none());
    assert_eq!(std::fs::read(task.join(key)).unwrap(), text);
    assert_eq!(unattached(&view, cx), [key]);
    assert_eq!(UNATTACHED_HEADING, "Unattached");
}

#[gpui::test]
async fn sticky_a_failed_note_write_adds_nothing_and_leaves_no_file(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open(cx, &temp).await;
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    view.update(cx, |view, _| {
        set_seams(
            view,
            || Ok(()),
            |path, bytes| {
                crate::write_new::write_new_with(path, bytes, |_, _| {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::StorageFull,
                        "disk full",
                    ))
                })
            },
        )
    });

    cx.dispatch_action(NoteTool);
    sticky_at(&view, 400.0, 300.0, cx).await;

    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    assert!(names_in(&task.join("notes/flow")).is_empty());
    let error = view.read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(
        error
            .as_deref()
            .is_some_and(|error| error.contains("Could not save the sticky note")),
        "{error:?}"
    );
    assert_eq!(
        view.read_with(cx, |view, _| view.shown().unwrap().nodes.len()),
        2
    );
}

#[gpui::test]
async fn sticky_notes_list_shows_the_box_note_and_the_sticky_note(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    let (view, cx) = open_tab(cx, &temp, &task, Some(work));

    cx.dispatch_action(NoteTool);
    note_on_box(&view, 20.0, 20.0, cx).await;
    sticky_at(&view, 400.0, 300.0, cx).await;

    let listed = rows(
        &[ScopeListing {
            scope: Scope::Task,
            archived: false,
            listing: scan(&task),
        }],
        PrefixChoice::All,
        "",
        std::time::UNIX_EPOCH + std::time::Duration::from_secs(DAY_ONE),
        0,
    );
    let mut paths: Vec<&str> = listed.iter().map(|row| row.path.as_str()).collect();
    paths.sort();
    assert_eq!(paths, ["notes/flow/queue.md", "notes/flow/sticky-1.md"]);
}

#[gpui::test]
async fn sticky_without_a_work_store_writes_nothing_and_says_why(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let task = seed(&temp.path().join("work"));
    let (view, cx) = open_tab(cx, &temp, &task, None);
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();

    cx.dispatch_action(NoteTool);
    click(&view, 400.0, 300.0, cx);

    assert!(!task.join("notes").exists());
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    assert!(view.read_with(cx, |view, _| view.freeform.sticky.created.is_none()));
    let error = view.read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(
        error.as_deref().is_some_and(|error| error.starts_with(
            "Could not save the sticky note: could not check whether the diagram is human-only"
        )),
        "{error:?}"
    );
}

#[gpui::test]
async fn sticky_on_a_human_only_diagram_is_human_only_before_its_file_appears(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    let hidden = cx
        .update(|cx| {
            toggle_human_only(
                &work,
                WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
                "l1",
                "flow",
                Vec::new(),
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(hidden, Visibility::HumanOnly);
    let (view, cx) = open_tab(cx, &temp, &task, Some(work));
    let key = "notes/flow/sticky-1.md";
    assert_eq!(visibility_of(&task, key), None);

    // What the manifest said, and whether the file was there, when the file was written.
    let seen = Arc::new(Mutex::new(Vec::new()));
    view.update(cx, |view, _| {
        let (seen, task) = (seen.clone(), task.clone());
        set_seams(
            view,
            || Ok(()),
            move |path, bytes| {
                seen.lock()
                    .unwrap()
                    .push((visibility_of(&task, key), path.exists()));
                crate::write_new::write_new(path, bytes)
            },
        )
    });

    cx.dispatch_action(NoteTool);
    sticky_at(&view, 400.0, 300.0, cx).await;

    assert_eq!(
        *seen.lock().unwrap(),
        [(Some(Visibility::HumanOnly), false)],
        "the entry is written first, then the file"
    );
    assert!(task.join(key).is_file());
    assert_eq!(visibility_of(&task, key), Some(Visibility::HumanOnly));
    assert!(node_on_disk(&task, "sticky-1").is_some());
    assert_eq!(
        view.read_with(cx, |view, _| view.error().map(str::to_string)),
        None
    );
}

#[gpui::test]
async fn sticky_a_failed_canvas_write_leaves_the_note_unattached_and_says_so(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (task, view, cx) = open(cx, &temp).await;
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    view.update(cx, |view, _| {
        set_commit(view, |_, _, _| Err(EditError::Saving))
    });

    cx.dispatch_action(NoteTool);
    sticky_at(&view, 400.0, 300.0, cx).await;

    let key = "notes/flow/sticky-1.md";
    assert!(task.join(key).is_file());
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    assert_eq!(unattached(&view, cx), [key]);
    let error = view.read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(
        error.as_deref().is_some_and(|error| error.starts_with(
            "The sticky note notes/flow/sticky-1.md is saved but could not be put on the canvas"
        )),
        "{error:?}"
    );
}
