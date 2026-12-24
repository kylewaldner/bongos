//! The note commands of the diagram tab: adding a note to a box and appending to it, the badges and
//! the side list, `[[box-id]]` links, human-only diagrams, a crash between the note and the canvas
//! write, and writes that fail. Real files in a temporary directory, a real work store where the
//! manifest matters, and a fake clock.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram_model::{
    CodeBinding, Diagram, DiagramMeta, Node, NodeMeta, NodeType, parse, render,
};
use bongos_notes_model::rows::{PrefixChoice, Scope, ScopeListing, rows};
use bongos_notes_model::scan;
use bongos_review_model::{Clock, FakeClock};
use bongos_work::{ProjectSource, ProjectSources, WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::store::{Project, Task as WorkTask};
use bongos_work_model::{
    Kind, PersonAtKeyboard, TaskFile, Visibility, layout, read_artifacts, session_context,
};
use fs::{FakeFs, RealFs};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Modifiers, TestAppContext, VisualTestContext,
};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::DiagramSettings;
use crate::actions::{AddNote, ShowNotes};
use crate::store::DiagramStore;
use crate::store::artifacts::{describe_with, toggle_human_only};
use crate::store::disk::canvas_path;
use crate::view::{DiagramView, ViewRow};

/// 2000-02-29, the day of the first heading.
const DAY_ONE: u64 = 951_782_400;
const DAY_SECONDS: u64 = 86_400;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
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

fn boxed(id: &str, title: &str) -> Node {
    let mut node = Node::new(id, NodeType::Text, 0, 0, 160, 60);
    node.text = Some(format!("# {title}"));
    node
}

/// The diagram `flow`: `validate` bound to code, `save` and `lonely` (which never gets a note).
fn flow() -> Diagram {
    let mut validate = boxed("validate", "Validate input");
    validate.bongos = Some(NodeMeta {
        code: Some(CodeBinding {
            path: "src/validate.rs".to_string(),
            start_line: 10,
            end_line: 20,
            symbol: None,
            snippet: None,
            state: None,
            proposal: None,
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    let mut save = boxed("save", "Save");
    save.x = 300.into();
    let mut lonely = boxed("lonely", "Lonely");
    lonely.y = 200.into();
    Diagram {
        nodes: vec![validate, save, lonely],
        bongos: Some(DiagramMeta {
            title: Some("Flow".to_string()),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    }
}

/// A project with the task `l1` whose diagram is `flow()`; returns the task's directory.
fn seed(root: &Path) -> PathBuf {
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &task_toml("l1", "Backfill"));
    write(&canvas_path(&task, "flow"), &render(&flow()));
    task
}

fn work_store(cx: &mut TestAppContext, root: &Path) -> Entity<WorkStore> {
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.to_path_buf());
    cx.new(|cx| WorkStore::new(fs, dirs, cx))
}

fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

fn on_disk(task: &Path) -> Diagram {
    parse(
        "flow",
        &std::fs::read_to_string(canvas_path(task, "flow")).unwrap(),
    )
    .unwrap()
}

fn note_of(diagram: &Diagram, id: &str) -> Option<String> {
    diagram
        .nodes
        .iter()
        .find(|node| node.id == id)?
        .bongos
        .as_ref()?
        .note
        .clone()
}

fn read(task: &Path, key: &str) -> String {
    std::fs::read_to_string(task.join(key)).unwrap()
}

fn new_store(cx: &mut TestAppContext, state_dir: &Path) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    let state_dir = state_dir.to_path_buf();
    cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state_dir);
        store
    })
}

fn shared_paths(task: &Path) -> Vec<String> {
    session_context(task)
        .unwrap()
        .artifacts
        .iter()
        .map(|artifact| {
            artifact
                .path
                .strip_prefix(task)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect()
}

fn visibility_of(task: &Path, key: &str) -> Option<Visibility> {
    read_artifacts(&layout::artifacts_file(task))
        .ok()?
        .artifacts
        .into_iter()
        .find(|entry| entry.path == key)
        .and_then(|entry| entry.visibility)
}

/// What a tab on the diagram `slug` of the task `task_id` in `task_dir` is set up with.
struct Tab {
    view: Entity<DiagramView>,
    store: Entity<DiagramStore>,
    clock: Arc<FakeClock>,
}

fn open_tab<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    task_id: &str,
    task_dir: &Path,
    work: Option<Entity<WorkStore>>,
) -> (Tab, &'a mut VisualTestContext) {
    let store = new_store(cx, &temp.path().join("state"));
    let clock = Arc::new(FakeClock::at_unix_seconds(DAY_ONE));
    let shared: Arc<dyn Clock> = clock.clone();
    let (view, vcx) = cx.add_window_view({
        let (store, task_dir, task_id) =
            (store.clone(), task_dir.to_path_buf(), task_id.to_string());
        move |_, cx| {
            let mut view = DiagramView::new(
                ViewRow::new(task_id, "flow"),
                task_dir,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            );
            view.set_clock(shared);
            view.set_work_store(work);
            view
        }
    });
    vcx.run_until_parked();
    view.update_in(vcx, |view, window, cx| window.focus(&view.focus_handle, cx));
    vcx.update(|window, cx| window.draw(cx).clear());
    (Tab { view, store, clock }, vcx)
}

fn select(tab: &Tab, id: &str, cx: &mut VisualTestContext) {
    tab.view.update(cx, |view, cx| {
        view.select_box(Some(id.to_string()), false, cx)
    });
}

/// Adds a note to the selected box and waits for it and the canvas write behind it.
async fn add_note(tab: &Tab, cx: &mut VisualTestContext) {
    let task = tab
        .view
        .update_in(cx, |view, window, cx| view.add_note(window, cx));
    task.await;
    cx.run_until_parked();
}

fn error_of(tab: &Tab, cx: &mut VisualTestContext) -> Option<String> {
    tab.view
        .read_with(cx, |view, _| view.error().map(str::to_string))
}

fn badge(tab: &Tab, cx: &mut VisualTestContext, id: &str) -> u32 {
    tab.view.read_with(cx, |view, _| {
        view.decorations()
            .get(id)
            .map_or(0, |decoration| decoration.notes)
    })
}

/// Waits for the notes of the tab to be read again.
fn settle(cx: &mut VisualTestContext) {
    cx.run_until_parked();
}

#[gpui::test]
async fn n_makes_the_note_of_the_selected_box_with_its_header_and_it_is_listed(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    // Waits for the work store's first load, which the note write reads.
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();

    // Nothing is selected: an error, no file.
    add_note(&tab, cx).await;
    assert!(error_of(&tab, cx).unwrap().contains("select a box"));
    assert!(!task.join("notes").exists());
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);

    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    assert_eq!(error_of(&tab, cx), None);

    let key = "notes/flow/validate.md";
    let text = read(&task, key);
    assert_eq!(
        text,
        "# Validate input\n\
         diagram: diagrams/flow.canvas \u{b7} box: validate \u{b7} code: src/validate.rs:10-20\n"
    );
    // The canvas names the note, and nothing else about it changed.
    let diagram = on_disk(&task);
    assert_eq!(note_of(&diagram, "validate").as_deref(), Some(key));
    assert_eq!(note_of(&diagram, "save"), None);
    // The cursor is on the empty line under the header.
    tab.view.read_with(cx, |view, _| {
        let cursor = view.note_cursor().unwrap();
        assert_eq!(cursor.path, key);
        assert_eq!(cursor.offset, text.len());
        assert_eq!((cursor.row, cursor.column), (2, 0));
    });

    // `notes: list` shows it: its rows come from the same scan of the task's notes folder.
    let listing = scan(&task);
    let listed = rows(
        &[ScopeListing {
            scope: Scope::Task,
            archived: false,
            listing,
        }],
        PrefixChoice::All,
        "",
        clock_now(&tab),
        0,
    );
    assert_eq!(
        listed
            .iter()
            .map(|row| row.path.as_str())
            .collect::<Vec<_>>(),
        [key]
    );
    assert_eq!(listed[0].primary, "flow / Validate input");
}

fn clock_now(tab: &Tab) -> std::time::SystemTime {
    tab.clock.now()
}

#[gpui::test]
async fn a_second_n_appends_a_dated_heading_in_the_notes_own_line_endings(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    // `save` has a note the owner wrote with CRLF line endings, no `bongos.note` yet.
    write(&task.join("notes/flow/save.md"), "# Save\r\nbody\r\n");
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));

    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    let first = read(&task, "notes/flow/validate.md");
    tab.clock.advance(Duration::from_secs(DAY_SECONDS));
    add_note(&tab, cx).await;
    let second = read(&task, "notes/flow/validate.md");
    assert!(second.starts_with(&first), "{second:?}");
    assert_eq!(
        second.get(first.len()..),
        Some("\n## 2000-03-01\n\n"),
        "one blank line, the heading of the clock's day, and a line for the cursor"
    );
    tab.view.read_with(cx, |view, _| {
        let cursor = view.note_cursor().unwrap();
        assert_eq!(second.get(cursor.offset..), Some("\n"));
        assert_eq!(cursor.row, second.matches('\n').count() as u32 - 1);
    });
    // The first note kept its header line untouched.
    assert_eq!(first.lines().count(), 2);
    assert_eq!(on_disk(&task).nodes.len(), 3);

    // The CRLF note stays CRLF, and the box is linked to it now.
    select(&tab, "save", cx);
    add_note(&tab, cx).await;
    let crlf = read(&task, "notes/flow/save.md");
    assert_eq!(crlf, "# Save\r\nbody\r\n\r\n## 2000-03-01\r\n\r\n");
    assert!(!crlf.replace("\r\n", "").contains('\n'));
    assert_eq!(
        note_of(&on_disk(&task), "save").as_deref(),
        Some("notes/flow/save.md")
    );
    assert_eq!(error_of(&tab, cx), None);
}

#[gpui::test]
async fn the_badge_is_the_count_and_the_side_list_shows_the_same_notes(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    // A note a regenerate left behind, whose box is gone, and a note of `save` by its file name.
    write(&task.join("notes/flow/ghost.md"), "# Ghost\n");
    write(&task.join("notes/flow/save.md"), "# Save notes\n");
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));
    settle(cx);

    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    settle(cx);

    tab.view.read_with(cx, |view, _| {
        let notes = view.notes();
        let mut seen = 0;
        for id in ["validate", "save", "lonely", "ghost"] {
            let listed = notes.of_box(id).len() as u32;
            let badge = view.decorations().get(id).map_or(0, |d| d.notes);
            assert_eq!(badge, listed, "{id}: badge and side list differ");
            seen += listed;
        }
        assert_eq!(seen, 2, "validate and save have one note each");
        assert_eq!(notes.count("lonely"), 0);
        assert!(view.decorations().get("lonely").is_none());
        let unattached: Vec<_> = notes
            .unattached
            .iter()
            .map(|row| row.path.as_str())
            .collect();
        assert_eq!(unattached, ["notes/flow/ghost.md"]);
        assert_eq!(notes.total(), 3);
        assert!(!view.notes_open());
    });

    // `N` opens the side list (and paints it); a second `N` closes it.
    cx.dispatch_action(ShowNotes);
    settle(cx);
    cx.update(|window, cx| window.draw(cx).clear());
    tab.view.read_with(cx, |view, _| {
        assert!(view.notes_open());
        let titles: Vec<_> = view
            .notes()
            .boxes
            .iter()
            .map(|group| (group.title.as_str(), group.notes.len()))
            .collect();
        // The boxes are in the order of the file, which is by id.
        assert_eq!(titles, [("Save", 1), ("Validate input", 1)]);
    });
    cx.dispatch_action(ShowNotes);
    tab.view
        .read_with(cx, |view, _| assert!(!view.notes_open()));

    // The selection does not disturb a badge, and a note added later counts at once.
    select(&tab, "save", cx);
    tab.clock.advance(Duration::from_secs(DAY_SECONDS));
    add_note(&tab, cx).await;
    settle(cx);
    assert_eq!(badge(&tab, cx, "save"), 1);
    assert_eq!(badge(&tab, cx, "validate"), 1);
}

#[gpui::test]
async fn activating_a_link_selects_the_box_it_names(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, None);

    let text = "# Save\nthe input is checked in [[validate]] first, not [[nowhere]]\n";
    let validate = text.find("[[validate]]").unwrap();
    let nowhere = text.find("[[nowhere]]").unwrap();
    let selected = |cx: &mut VisualTestContext| {
        tab.view
            .read_with(cx, |view, _| view.selected().map(str::to_string))
    };
    select(&tab, "save", cx);

    // A click on a link to no box does nothing.
    let clicked = tab
        .view
        .update(cx, |view, cx| view.activate_link_at(text, nowhere + 3, cx));
    assert!(!clicked);
    assert_eq!(selected(cx).as_deref(), Some("save"));
    // A click beside a link does nothing either.
    let clicked = tab
        .view
        .update(cx, |view, cx| view.activate_link_at(text, validate - 2, cx));
    assert!(!clicked);

    let clicked = tab
        .view
        .update(cx, |view, cx| view.activate_link_at(text, validate + 4, cx));
    assert!(clicked);
    assert_eq!(selected(cx).as_deref(), Some("validate"));
    tab.view.read_with(cx, |view, _| {
        assert!(view.decorations()["validate"].selected);
        assert!(!view.decorations().get("save").is_some_and(|d| d.selected));
    });
    let by_target = tab
        .view
        .update(cx, |view, cx| view.activate_link("lonely", cx));
    assert!(by_target);
    assert_eq!(selected(cx).as_deref(), Some("lonely"));
}

#[gpui::test]
async fn the_side_list_shows_the_links_of_a_note_and_a_click_on_one_selects_its_box(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(
        &task.join("notes/flow/save.md"),
        "# Save\nthe input is checked in [[validate]] first, not [[nowhere]], and [[validate]] again\n",
    );
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, None);
    settle(cx);
    select(&tab, "save", cx);
    cx.dispatch_action(ShowNotes);
    settle(cx);
    cx.update(|window, cx| window.draw(cx).clear());
    tab.view.read_with(cx, |view, _| {
        assert_eq!(
            view.notes().of_box("save")[0].links,
            ["validate", "nowhere"]
        );
    });
    let selected = |cx: &mut VisualTestContext| {
        tab.view
            .read_with(cx, |view, _| view.selected().map(str::to_string))
    };

    // A click on a link to no box does nothing.
    let nowhere = cx
        .debug_bounds("diagram-note-link-nowhere")
        .expect("the link is painted");
    cx.simulate_click(nowhere.center(), Modifiers::default());
    assert_eq!(selected(cx).as_deref(), Some("save"));
    assert_eq!(error_of(&tab, cx), None);

    // A click on the link of a box selects it.
    let validate = cx
        .debug_bounds("diagram-note-link-validate")
        .expect("the link is painted");
    cx.simulate_click(validate.center(), Modifiers::default());
    assert_eq!(selected(cx).as_deref(), Some("validate"));
    tab.view.read_with(cx, |view, _| {
        assert!(view.decorations()["validate"].selected);
    });
}

#[gpui::test]
async fn n_without_a_work_store_shows_an_error_and_writes_nothing(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, None);

    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    assert!(
        error_of(&tab, cx)
            .unwrap()
            .starts_with("Could not save the note")
    );
    assert!(!task.join("notes").exists());
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
}

#[gpui::test]
async fn a_note_of_a_human_only_diagram_is_human_only_with_its_file(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    let hidden = cx
        .update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();
    assert_eq!(hidden, Visibility::HumanOnly);
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));

    let key = "notes/flow/validate.md";
    assert_eq!(visibility_of(&task, key), None);
    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    assert_eq!(error_of(&tab, cx), None);
    assert!(task.join(key).is_file());
    assert_eq!(visibility_of(&task, key), Some(Visibility::HumanOnly));
    let shared = shared_paths(&task);
    assert!(
        !shared.iter().any(|path| path.ends_with("validate.md")),
        "{shared:?}"
    );
}

/// A new-format project whose task `n2` is human-only by default and has no definition writer to
/// take a manifest entry.
struct HiddenTask {
    project: Project,
}

impl ProjectSource for HiddenTask {
    fn name(&self) -> &str {
        "diagram-notes-test"
    }

    fn projects(&self) -> Vec<Project> {
        vec![self.project.clone()]
    }
}

fn hidden_project(files: &Path) -> Project {
    let task = |slug: &str, id: &str, definition: &str| {
        let mut file = TaskFile::new(slug, Kind::Other);
        file.id = id.to_string();
        file.default_visibility = Visibility::HumanOnly;
        WorkTask {
            slug: slug.to_string(),
            dir: files.join(id),
            definition: Some(PathBuf::from(definition)),
            pending: None,
            needs_conversion: false,
            done_hold: None,
            file: Some(file),
            artifacts: None,
            errors: Vec::new(),
            broken_edges: Vec::new(),
            files: Default::default(),
            hashes: Default::default(),
            children: Vec::new(),
        }
    };
    let mut top = task("shared", "n1", "");
    top.children.push(task("hidden", "n2", "tasks/hidden"));
    Project {
        slug: "drawn".to_string(),
        file: None,
        task: top,
    }
}

#[gpui::test]
async fn no_note_file_appears_when_its_human_only_entry_cannot_be_written(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    seed(&root);
    let files = std::fs::canonicalize(temp.path()).unwrap().join("files");
    cx.update(|cx| {
        ProjectSources::register(
            Arc::new(HiddenTask {
                project: hidden_project(&files),
            }),
            cx,
        )
    });
    let work = work_store(cx, &root);
    let task = files.join("n2");
    write(&canvas_path(&task, "flow"), &render(&flow()));
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    let (tab, cx) = open_tab(cx, &temp, "n2", &task, Some(work));

    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    // The entry is refused first, so the file is never written, never shared for a moment.
    assert!(
        error_of(&tab, cx)
            .unwrap()
            .starts_with("Could not save the note")
    );
    assert!(!task.join("notes").exists());
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    tab.view
        .read_with(cx, |view, _| assert_eq!(view.note_cursor(), None));
}

#[gpui::test]
async fn a_note_whose_canvas_write_never_happened_is_still_its_boxes_note(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    // The note was written and the process died before the canvas was: the file is there, the
    // canvas names no note.
    write(
        &task.join("notes/flow/validate.md"),
        "# Validate input\nthe note a crash left\n",
    );
    assert_eq!(note_of(&on_disk(&task), "validate"), None);

    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));
    settle(cx);
    tab.view.read_with(cx, |view, _| {
        assert_eq!(
            view.notes().note_of("validate"),
            Some("notes/flow/validate.md")
        );
        assert_eq!(view.decorations()["validate"].notes, 1);
        assert!(view.notes().unattached.is_empty());
    });

    // The next `n` appends to that note (no second note is made) and the canvas names it now.
    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    assert_eq!(
        read(&task, "notes/flow/validate.md"),
        "# Validate input\nthe note a crash left\n\n## 2000-02-29\n\n"
    );
    assert_eq!(
        note_of(&on_disk(&task), "validate").as_deref(),
        Some("notes/flow/validate.md")
    );
    assert_eq!(
        std::fs::read_dir(task.join("notes/flow")).unwrap().count(),
        1
    );
}

#[gpui::test]
async fn a_failed_canvas_write_after_the_note_leaves_the_note_and_shows_the_error(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();

    // Every canvas write fails; the note is written first and stays.
    tab.store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_: &Path| {
            Err(std::io::Error::other("disk gone"))
        })));
    });
    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    assert!(task.join("notes/flow/validate.md").is_file());
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    assert!(
        error_of(&tab, cx)
            .unwrap()
            .starts_with("Could not save the diagram"),
        "the failed canvas write is shown"
    );
    // The note counts anyway: the box owns it by its file name.
    settle(cx);
    assert_eq!(badge(&tab, cx, "validate"), 1);

    // The disk comes back: the edit that failed is tried again with the next one.
    tab.store
        .update(cx, |store, _| store.set_before_compare(None));
    select(&tab, "save", cx);
    add_note(&tab, cx).await;
    assert_eq!(
        note_of(&on_disk(&task), "validate").as_deref(),
        Some("notes/flow/validate.md")
    );
    assert_eq!(
        note_of(&on_disk(&task), "save").as_deref(),
        Some("notes/flow/save.md")
    );
}

#[gpui::test]
async fn a_failed_note_write_leaves_nothing_half_written_and_the_canvas_unchanged(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    // `notes` is a file, so the folder of the note cannot be made.
    write(&task.join("notes"), "in the way");
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));
    let before = std::fs::read(canvas_path(&task, "flow")).unwrap();

    select(&tab, "validate", cx);
    add_note(&tab, cx).await;
    let error = error_of(&tab, cx).unwrap();
    assert!(error.starts_with("Could not save the note"), "{error}");
    assert_eq!(
        std::fs::read_to_string(task.join("notes")).unwrap(),
        "in the way"
    );
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
    tab.view.read_with(cx, |view, _| {
        assert_eq!(view.note_cursor(), None);
        assert_eq!(view.notes().total(), 0);
    });
    assert!(tab.view.read_with(cx, |view, _| {
        view.decorations()
            .get("validate")
            .is_none_or(|d| d.notes == 0)
    }));

    // An append that cannot be made (the note is not text) changes neither the note nor the
    // canvas, and leaves no temporary file next to it.
    std::fs::remove_file(task.join("notes")).unwrap();
    let note = task.join("notes/flow/save.md");
    std::fs::create_dir_all(note.parent().unwrap()).unwrap();
    std::fs::write(&note, [0xff, 0xfe, 0x00]).unwrap();
    select(&tab, "save", cx);
    add_note(&tab, cx).await;
    assert!(
        error_of(&tab, cx)
            .unwrap()
            .starts_with("Could not save the note")
    );
    assert_eq!(std::fs::read(&note).unwrap(), [0xff, 0xfe, 0x00]);
    assert_eq!(
        std::fs::read_dir(note.parent().unwrap()).unwrap().count(),
        1
    );
    assert_eq!(std::fs::read(canvas_path(&task, "flow")).unwrap(), before);
}

#[gpui::test]
async fn the_actions_never_delete_a_note(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    let (tab, cx) = open_tab(cx, &temp, "l1", &task, Some(work));

    select(&tab, "validate", cx);
    cx.dispatch_action(AddNote);
    cx.run_until_parked();
    let key = "notes/flow/validate.md";
    assert!(read(&task, key).starts_with("# Validate input\ndiagram: diagrams/flow.canvas"));
    assert_eq!(note_of(&on_disk(&task), "validate").as_deref(), Some(key));
    cx.dispatch_action(AddNote);
    cx.run_until_parked();
    assert!(read(&task, key).ends_with("\n## 2000-02-29\n\n"));

    // Removing the box from the canvas does not remove its note: it is listed as unattached.
    let mut diagram = on_disk(&task);
    diagram.nodes.retain(|node| node.id != "validate");
    std::fs::write(canvas_path(&task, "flow"), render(&diagram)).unwrap();
    tab.store
        .update(cx, |store, cx| store.reload(&task, cx))
        .await;
    settle(cx);
    assert!(task.join(key).is_file());
    tab.view.read_with(cx, |view, _| {
        let unattached: Vec<_> = view
            .notes()
            .unattached
            .iter()
            .map(|row| row.path.as_str())
            .collect();
        assert_eq!(unattached, [key]);
    });
}
