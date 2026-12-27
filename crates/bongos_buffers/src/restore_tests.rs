//! Tests of the session restore of hidden buffers, each on its own in-memory database.

use std::{cell::RefCell, collections::HashMap, path::Path, rc::Rc};

use anyhow::{Result, anyhow};
use bongos_buffers_core::{
    live::{self, BufferRow, LiveBuffers},
    surface::{self, Side, SurfaceSize, SurfaceSpec, SurfaceView},
};
use bongos_buffers_model::{ModeName, RestoreRecord, ShowRule};
use db::sqlez::thread_safe_connection::ThreadSafeConnection;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter, FocusHandle,
    Focusable, Global, IntoElement, Render, SharedString, Task, TestAppContext, VisualTestContext,
    Window,
};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use workspace::{
    AppState, MultiWorkspace, Workspace,
    item::{Item, ItemHandle},
};

use super::{
    BuffersDb, RecoveryLink, RestoreReport, RestoreState, StoredRow, WRITE_DEBOUNCE, flush,
    gone_message, restore, set_recovery_link,
};
use crate::{
    ScratchBuffers,
    kinds::item::{ItemRestorer, register_hidden, register_item_restorer},
};

/// A note: an item whose text a test keeps in [`Notes`] by id.
struct NoteItem {
    focus_handle: FocusHandle,
    id: u64,
    text: String,
}

impl EventEmitter<()> for NoteItem {}

impl Focusable for NoteItem {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for NoteItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl Item for NoteItem {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.text.clone().into()
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(NOTE_MODE))
    }
}

const NOTE_MODE: &str = "test-note-mode";

/// The notes that exist, by id.
#[derive(Default)]
struct Notes(HashMap<u64, String>);

impl Global for Notes {}

fn record_note(item: &dyn ItemHandle, cx: &App) -> Option<serde_json::Value> {
    let note = item.downcast::<NoteItem>()?;
    Some(json!({ "note": note.read(cx).id }))
}

fn restore_note(
    payload: &serde_json::Value,
    _: &Entity<Workspace>,
    _: &mut Window,
    cx: &mut App,
) -> Task<Result<Box<dyn ItemHandle>>> {
    let Some(id) = payload["note"].as_u64() else {
        return Task::ready(Err(anyhow!("a note record without an id")));
    };
    let Some(text) = cx
        .try_global::<Notes>()
        .and_then(|notes| notes.0.get(&id).cloned())
    else {
        return Task::ready(Err(anyhow!("note {id} is gone")));
    };
    let item = cx.new(|cx| NoteItem {
        focus_handle: cx.focus_handle(),
        id,
        text,
    });
    Task::ready(Ok(Box::new(item)))
}

/// A Work view: a surface whose payload is its filter.
struct WorkView {
    focus_handle: FocusHandle,
    filter: String,
}

impl Focusable for WorkView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for WorkView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl SurfaceView for WorkView {
    const KIND: &'static str = "TestWorkView";

    fn payload(&self, _: &App) -> String {
        self.filter.clone()
    }

    fn restore(&mut self, payload: &str, _: &mut Window, _: &mut Context<Self>) {
        self.filter = payload.to_string();
    }
}

fn register_work_view(cx: &mut App) {
    surface::register_surface(
        SurfaceSpec::<WorkView> {
            title: "Work".into(),
            mode: ModeName::new("work-mode"),
            side: Side::Left,
            size: SurfaceSize::Fraction(0.25),
            constructor: Rc::new(|_, _, cx| {
                Some(cx.new(|cx| WorkView {
                    focus_handle: cx.focus_handle(),
                    filter: String::new(),
                }))
            }),
            on_active: None,
            show_rule: ShowRule::Moves,
        },
        cx,
    );
    surface::register_surface_restorer::<WorkView>(cx);
}

struct World {
    workspace: Entity<Workspace>,
    db: BuffersDb,
    cx: VisualTestContext,
}

/// The app's crates, a fresh in-memory database, buffers on, and `files` under `/root`.
async fn app(cx: &mut TestAppContext, files: serde_json::Value) -> Entity<Project> {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_window::init(cx);
        bongos_buffers_core::init(cx);
        crate::init(cx);
        register_item_restorer(
            NOTE_MODE,
            ItemRestorer {
                record: record_note,
                restore: restore_note,
            },
            cx,
        );
        register_work_view(cx);
        // The tests start each restore themselves.
        cx.global_mut::<RestoreState>().started = true;
        params
    });
    set_restore_unsaved(cx, true);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    params.fs.as_fake().insert_tree("/root", files).await;
    Project::test(params.fs.clone(), ["/root".as_ref()], cx).await
}

fn set_restore_unsaved(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .session
                    .get_or_insert_default()
                    .restore_unsaved_buffers = Some(on);
            });
        });
    });
}

async fn world_with(
    cx: &mut TestAppContext,
    files: serde_json::Value,
    rows: Vec<StoredRow>,
    restore_unsaved: bool,
) -> World {
    let project = app(cx, files).await;
    set_restore_unsaved(cx, restore_unsaved);
    let db = cx.update(|cx| BuffersDb::global(cx));
    db.replace(rows).await.expect("the rows are written");
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let cx = VisualTestContext::from_window(window.into(), cx);
    World { workspace, db, cx }
}

/// A second start of the app in `cx`, on the database of the first one, with `files` under `/root`.
async fn restarted(
    cx: &mut TestAppContext,
    connection: ThreadSafeConnection,
    files: serde_json::Value,
) -> World {
    let project = app(cx, files).await;
    cx.update(|cx| cx.set_global(db::AppDatabase(connection)));
    let db = cx.update(|cx| BuffersDb::global(cx));
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let cx = VisualTestContext::from_window(window.into(), cx);
    World { workspace, db, cx }
}

async fn world(cx: &mut TestAppContext, rows: Vec<StoredRow>) -> World {
    world_with(
        cx,
        json!({ "a.txt": "disk a\n", "b.txt": "disk b\n" }),
        rows,
        true,
    )
    .await
}

fn row(kind: &str, record: &RestoreRecord) -> StoredRow {
    StoredRow {
        kind: kind.to_string(),
        record: serde_json::to_string(record).expect("a record serializes"),
        recovery_key: None,
    }
}

fn file_row(path: &str, unsaved: Option<&str>) -> StoredRow {
    row(
        "file",
        &RestoreRecord::File {
            path: path.to_string(),
            cursor_offset: 0,
            unsaved_text: unsaved.map(str::to_string),
        },
    )
}

fn note_row(id: u64) -> StoredRow {
    row(
        "item",
        &RestoreRecord::Item {
            kind: NOTE_MODE.to_string(),
            payload: json!({ "note": id }),
        },
    )
}

impl World {
    async fn restore(&mut self) -> RestoreReport {
        let workspace = self.workspace.clone();
        let report = self
            .cx
            .update(|window, cx| restore(&workspace, window, cx))
            .await;
        self.cx.run_until_parked();
        report
    }

    fn rows(&mut self) -> Vec<BufferRow> {
        self.cx.update(|_, cx| live::list(cx))
    }

    fn pane_items(&mut self) -> usize {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .panes()
                .iter()
                .map(|pane| pane.read(cx).items_len())
                .sum()
        })
    }

    /// The text of the file buffer `id`, and whether it has a file.
    fn file_text(&mut self, id: bongos_buffers_model::BufferId) -> (String, bool, bool) {
        self.cx.update(|_, cx| {
            let project_path = LiveBuffers::global(cx)
                .and_then(|registry| registry.read(cx).kind(id))
                .and_then(|kind| kind.project_path(cx));
            let buffer = crate::kinds::file::buffer_of(id, cx).expect("a file buffer");
            let buffer = buffer.read(cx);
            (buffer.text(), project_path.is_some(), buffer.is_dirty())
        })
    }

    fn add_note(&mut self, id: u64, text: &str) -> bongos_buffers_model::BufferId {
        let workspace = self.workspace.clone();
        let text = text.to_string();
        self.cx.update(|_, cx| {
            cx.default_global::<Notes>().0.insert(id, text.clone());
            let item = cx.new(|cx| NoteItem {
                focus_handle: cx.focus_handle(),
                id,
                text,
            });
            register_hidden(&workspace, Box::new(item), cx).expect("the note registers")
        })
    }

    async fn flush(&mut self) {
        self.cx
            .update(|_, cx| flush(cx))
            .await
            .expect("the rows are written");
    }

    fn stored(&self) -> Vec<StoredRow> {
        self.db.rows().expect("the rows read")
    }
}

#[gpui::test]
async fn a_hidden_file_with_unsaved_text_returns_hidden_and_dirty(cx: &mut TestAppContext) {
    let mut world = world(cx, vec![file_row("/root/a.txt", Some("edited a\n"))]).await;
    let report = world.restore().await;
    assert_eq!(report.restored.len(), 1);
    assert!(report.skipped.is_empty());
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "file");
    assert!(rows[0].dirty, "the unsaved text is back");
    assert!(rows[0].shown_in.is_empty(), "the buffer stays hidden");
    assert_eq!(world.pane_items(), 0);
    let (text, has_file, dirty) = world.file_text(rows[0].id);
    assert_eq!(text, "edited a\n");
    assert!(has_file);
    assert!(dirty);
    // A hidden view is kept, so quitting asks about it.
    let hidden = world.cx.update(|_, cx| live::hidden_dirty_views(cx).len());
    assert_eq!(hidden, 1);
}

#[gpui::test]
async fn with_restore_unsaved_buffers_off_the_file_returns_clean(cx: &mut TestAppContext) {
    let mut world = world_with(
        cx,
        json!({ "a.txt": "disk a\n" }),
        vec![file_row("/root/a.txt", Some("edited a\n"))],
        false,
    )
    .await;
    world.restore().await;
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].dirty);
    assert!(rows[0].shown_in.is_empty());
    let (text, has_file, dirty) = world.file_text(rows[0].id);
    assert_eq!(text, "disk a\n", "the text is the file's");
    assert!(has_file);
    assert!(!dirty);
}

#[gpui::test]
async fn a_record_written_with_restore_unsaved_buffers_off_holds_no_text(cx: &mut TestAppContext) {
    let mut world = world(cx, vec![file_row("/root/a.txt", Some("edited a\n"))]).await;
    world.restore().await;
    let rows = world.cx.update(|_, cx| crate::restore::hidden_rows(cx));
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0].record.contains("edited a"),
        "the text is kept while on"
    );

    set_restore_unsaved(&mut world.cx, false);
    let rows = world.cx.update(|_, cx| crate::restore::hidden_rows(cx));
    assert_eq!(rows.len(), 1);
    assert!(!rows[0].record.contains("edited a"), "{}", rows[0].record);
}

#[gpui::test]
async fn a_hidden_scratch_returns_empty(cx: &mut TestAppContext) {
    let mut world = world(
        cx,
        vec![row(
            "scratch",
            &RestoreRecord::Scratch {
                name: "*notes*".into(),
            },
        )],
    )
    .await;
    world.restore().await;
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "scratch");
    assert_eq!(rows[0].name.as_ref(), "*notes*");
    assert!(rows[0].shown_in.is_empty());
    let text = world.cx.update(|_, cx| {
        let registry = ScratchBuffers::global(cx).expect("the scratch registry");
        let entry = registry
            .read(cx)
            .get("*notes*")
            .expect("the scratch buffer");
        entry.buffer.read(cx).text()
    });
    assert_eq!(text, "");
}

#[gpui::test]
async fn a_restored_untitled_editor_takes_the_place_of_the_restored_scratch(
    cx: &mut TestAppContext,
) {
    let mut world = world(
        cx,
        vec![row(
            "scratch",
            &RestoreRecord::Scratch {
                name: "*scratch*".into(),
            },
        )],
    )
    .await;
    world.restore().await;
    assert_eq!(world.rows().len(), 1);

    // The window's own restore brings back the untitled editor of the same buffer, with its old
    // text, and adds it to a pane after the hook.
    let workspace = world.workspace.clone();
    let editor = world.cx.update(|window, cx| {
        let project = workspace.read(cx).project().clone();
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer("old text", None, false, cx)
        });
        let editor = cx.new(|cx| editor::Editor::for_buffer(buffer, Some(project), window, cx));
        crate::registry::adopt_untitled(&editor, editor::UntitledOrigin::Restored, window, cx);
        let pane = workspace.read(cx).active_pane().clone();
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(editor.clone()), true, true, None, window, cx)
        });
        editor
    });
    world.cx.run_until_parked();

    let rows = world.rows();
    let names: Vec<&str> = rows
        .iter()
        .filter(|row| row.kind == "scratch")
        .map(|row| row.name.as_ref())
        .collect();
    assert_eq!(
        names,
        vec!["*scratch*"],
        "one scratch buffer, under its own name"
    );
    let (held, text) = world.cx.update(|_, cx| {
        let registry = ScratchBuffers::global(cx).expect("the scratch registry");
        let entry = registry
            .read(cx)
            .get("*scratch*")
            .expect("the scratch buffer");
        (entry.editor.clone(), entry.buffer.read(cx).text())
    });
    assert_eq!(held, editor, "the restored editor holds *scratch*");
    assert_eq!(text, "", "scratch text is never kept");
}

#[gpui::test]
async fn a_hidden_note_returns_with_its_text(cx: &mut TestAppContext) {
    let mut world = world(cx, vec![note_row(7)]).await;
    world.cx.update(|_, cx| {
        cx.default_global::<Notes>()
            .0
            .insert(7, "buy bongos".to_string());
    });
    let report = world.restore().await;
    assert_eq!(report.restored.len(), 1);
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "item");
    assert_eq!(rows[0].name.as_ref(), "buy bongos");
    assert!(rows[0].shown_in.is_empty());

    // Showing it brings the restored note into the pane.
    let workspace = world.workspace.clone();
    let id = rows[0].id;
    world.cx.update(|window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        live::show(id, &workspace, &pane, window, cx);
    });
    world.cx.run_until_parked();
    assert_eq!(world.pane_items(), 1);
    assert_eq!(world.rows().len(), 1, "the show adds no entry");
}

#[gpui::test]
async fn a_note_whose_id_is_gone_is_skipped_with_a_log_line(cx: &mut TestAppContext) {
    let mut world = world(cx, vec![note_row(9), file_row("/root/a.txt", None)]).await;
    let report = world.restore().await;
    assert_eq!(report.skipped.len(), 1);
    assert!(report.skipped[0].contains("note 9 is gone"), "{report:?}");
    let rows = world.rows();
    assert_eq!(rows.len(), 1, "the file still comes back");
    assert_eq!(rows[0].kind, "file");
}

#[gpui::test]
async fn a_hidden_work_view_returns_hidden(cx: &mut TestAppContext) {
    let mut world = world(
        cx,
        vec![row(
            surface::SURFACE_KIND,
            &RestoreRecord::Item {
                kind: WorkView::KIND.to_string(),
                payload: json!("assignee: me"),
            },
        )],
    )
    .await;
    let report = world.restore().await;
    assert_eq!(report.restored.len(), 1);
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, surface::SURFACE_KIND);
    assert!(rows[0].shown_in.is_empty());
    assert_eq!(world.pane_items(), 0);
    let workspace = world.workspace.clone();
    let filter = world.cx.update(|_, cx| {
        let id = surface::surface_buffer::<WorkView>(&workspace, cx).expect("the surface");
        assert_eq!(id, rows[0].id);
        let record = LiveBuffers::global(cx)
            .and_then(|registry| registry.read(cx).kind(id))
            .and_then(|kind| kind.restore_record(cx));
        record
    });
    assert_eq!(
        filter,
        Some(RestoreRecord::Item {
            kind: WorkView::KIND.to_string(),
            payload: json!("assignee: me"),
        }),
        "the view's filter is back, and the surface records its kind and payload"
    );
}

#[gpui::test]
async fn recency_order_survives_restore(cx: &mut TestAppContext) {
    let mut world = world(
        cx,
        vec![
            file_row("/root/b.txt", None),
            note_row(1),
            file_row("/root/a.txt", None),
        ],
    )
    .await;
    world.cx.update(|_, cx| {
        cx.default_global::<Notes>().0.insert(1, "one".to_string());
    });
    world.restore().await;
    let names: Vec<String> = world
        .rows()
        .into_iter()
        .map(|row| row.name.to_string())
        .collect();
    assert_eq!(names, vec!["b.txt", "one", "a.txt"]);

    // Written back, the order is the same.
    world.flush().await;
    let kinds: Vec<String> = world.stored().into_iter().map(|row| row.kind).collect();
    assert_eq!(kinds, vec!["file", "item", "file"]);
    assert_eq!(
        world.stored()[0].record,
        file_row("/root/b.txt", None).record
    );
}

#[gpui::test]
async fn a_killed_buffer_does_not_return(cx_a: &mut TestAppContext, cx_b: &mut TestAppContext) {
    let mut world = world(cx_a, Vec::new()).await;
    world.restore().await;
    let kept = world.add_note(1, "kept");
    let killed = world.add_note(2, "killed");
    world.flush().await;
    assert_eq!(world.stored().len(), 2);
    world.cx.update(|_, cx| live::remove(killed, cx));
    world.flush().await;
    let stored = world.stored();
    assert_eq!(stored, vec![note_row(1)]);
    assert!(world.rows().iter().any(|row| row.id == kept));

    // At the next start the killed note stays away, though it still exists.
    let mut next = restarted(cx_b, world.db.0.clone(), json!({})).await;
    next.cx.update(|_, cx| {
        let notes = &mut cx.default_global::<Notes>().0;
        notes.insert(1, "kept".to_string());
        notes.insert(2, "killed".to_string());
    });
    let report = next.restore().await;
    assert_eq!(report.restored.len(), 1, "{report:?}");
    let names: Vec<String> = next
        .rows()
        .into_iter()
        .map(|row| row.name.to_string())
        .collect();
    assert_eq!(names, vec!["kept"]);
}

#[gpui::test]
async fn a_corrupt_row_is_skipped_with_a_log_line(cx: &mut TestAppContext) {
    let mut world = world(
        cx,
        vec![
            StoredRow {
                kind: "item".into(),
                record: "{not json".into(),
                recovery_key: None,
            },
            row("bogus", &RestoreRecord::Scratch { name: "x".into() }),
            file_row("/root/a.txt", Some("edited\n")),
        ],
    )
    .await;
    let report = world.restore().await;
    assert_eq!(report.skipped.len(), 2, "{report:?}");
    assert!(
        report.skipped[0].contains("unknown kind bogus"),
        "{report:?}"
    );
    assert!(report.skipped[1].contains("does not parse"), "{report:?}");
    let rows = world.rows();
    assert_eq!(rows.len(), 1, "the good row still comes back");
    assert!(rows[0].dirty);
}

#[gpui::test]
async fn an_empty_table_restores_nothing(cx: &mut TestAppContext) {
    let mut world = world(cx, Vec::new()).await;
    let report = world.restore().await;
    assert_eq!(report, RestoreReport::default());
    assert!(world.rows().is_empty());
    // Once restored, changes are written.
    world.add_note(3, "three");
    world.flush().await;
    assert_eq!(world.stored(), vec![note_row(3)]);
}

#[gpui::test]
async fn a_file_gone_at_restore_returns_its_text_with_no_file_echoed_once(cx: &mut TestAppContext) {
    let mut world = world(
        cx,
        vec![
            file_row("/root/gone.txt", Some("kept text\n")),
            file_row("/root/also-gone.txt", Some("more\n")),
            file_row("/root/clean-gone.txt", None),
        ],
    )
    .await;
    let report = world.restore().await;
    assert_eq!(
        report.restored.len(),
        2,
        "a clean buffer of a gone file is dropped"
    );
    assert_eq!(
        report.echoed,
        vec![gone_message(&[
            "/root/also-gone.txt".to_string(),
            "/root/gone.txt".to_string()
        ])],
        "one echo for the restore"
    );
    let rows = world.rows();
    assert_eq!(rows.len(), 2);
    let (text, has_file, dirty) = world.file_text(rows[0].id);
    assert_eq!(text, "kept text\n");
    assert!(!has_file);
    assert!(dirty);

    // The text is saved again under its old path, so a second restart keeps it.
    world.flush().await;
    let stored = world.stored();
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0], file_row("/root/gone.txt", Some("kept text\n")));
}

#[gpui::test]
async fn a_rewrite_is_one_transaction(cx: &mut TestAppContext) {
    let world = world(cx, vec![note_row(1), note_row(2)]).await;
    // Two rows at one position: the second insert fails midway.
    let failing = world
        .db
        .replace_positioned(vec![(0, note_row(3)), (0, note_row(4))])
        .await;
    assert!(failing.is_err());
    assert_eq!(
        world.stored(),
        vec![note_row(1), note_row(2)],
        "the complete set from before is kept"
    );
}

#[gpui::test]
async fn the_last_write_wins_with_its_full_set(cx: &mut TestAppContext) {
    let world = world(cx, Vec::new()).await;
    world
        .db
        .replace(vec![note_row(1), note_row(2)])
        .await
        .expect("written");
    world.db.replace(vec![note_row(3)]).await.expect("written");
    assert_eq!(world.stored(), vec![note_row(3)], "no mix of the two sets");
}

#[gpui::test]
async fn changes_are_written_after_the_debounce(cx: &mut TestAppContext) {
    let mut world = world(cx, Vec::new()).await;
    world.restore().await;
    world.add_note(5, "five");
    world.cx.run_until_parked();
    assert!(world.stored().is_empty(), "nothing before the debounce");
    world.cx.executor().advance_clock(WRITE_DEBOUNCE);
    world.cx.run_until_parked();
    assert_eq!(world.stored(), vec![note_row(5)]);
}

#[gpui::test]
async fn nothing_is_written_before_the_restore_ran(cx: &mut TestAppContext) {
    let mut world = world(cx, vec![note_row(1)]).await;
    world.add_note(2, "early");
    world.flush().await;
    world.cx.executor().advance_clock(WRITE_DEBOUNCE);
    world.cx.run_until_parked();
    assert_eq!(world.stored(), vec![note_row(1)], "the saved set is kept");
}

#[gpui::test]
async fn the_quit_flushes_the_hidden_set(cx: &mut TestAppContext) {
    let mut world = world(cx, Vec::new()).await;
    world.restore().await;
    world.add_note(6, "six");
    assert!(world.stored().is_empty());
    let app: &mut TestAppContext = &mut world.cx;
    app.update(|cx| cx.shutdown());
    assert_eq!(world.stored(), vec![note_row(6)]);
}

#[gpui::test]
async fn shown_buffers_are_not_saved(cx: &mut TestAppContext) {
    let mut world = world(cx, Vec::new()).await;
    world.restore().await;
    let id = world.add_note(8, "eight");
    let workspace = world.workspace.clone();
    world.cx.update(|window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        live::show(id, &workspace, &pane, window, cx);
    });
    world.cx.run_until_parked();
    world.flush().await;
    assert!(
        world.stored().is_empty(),
        "the pane's items come back with it"
    );
}

#[gpui::test]
async fn a_hidden_note_survives_a_restart(cx_a: &mut TestAppContext, cx_b: &mut TestAppContext) {
    let mut first = world(cx_a, Vec::new()).await;
    first.restore().await;
    first.add_note(4, "four");
    first.flush().await;
    let connection = first.db.0.clone();

    let project = app(cx_b, json!({})).await;
    cx_b.update(|cx| {
        cx.set_global(db::AppDatabase(connection));
        cx.default_global::<Notes>().0.insert(4, "four".to_string());
    });
    let window = cx_b.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx_b, |multi_workspace, _| {
            multi_workspace.workspace().clone()
        })
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx_b);
    let report = cx
        .update(|window, cx| restore(&workspace, window, cx))
        .await;
    assert_eq!(report.restored.len(), 1);
    let rows = cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name.as_ref(), "four");
}

/// Renames a table of `db`, so a read of the hidden buffers fails while it is away.
async fn rename_table(db: &BuffersDb, from: &str, to: &str) {
    let sql = format!("ALTER TABLE {from} RENAME TO {to}");
    db.0.write(move |connection| connection.exec(&sql)?())
        .await
        .expect("the table is renamed");
}

#[gpui::test]
async fn a_table_that_cannot_be_read_is_left_as_it_is(cx: &mut TestAppContext) {
    let saved = vec![note_row(1), file_row("/root/a.txt", Some("edited a\n"))];
    let mut world = world(cx, saved.clone()).await;
    rename_table(&world.db, "hidden_buffers", "hidden_buffers_away").await;
    let report = world.restore().await;
    assert_eq!(report, RestoreReport::default());
    let restored = world
        .cx
        .update(|_, cx| cx.global::<RestoreState>().restored);
    assert!(!restored, "a read error does not start the writes");

    // The table readable again, neither a change nor the quit's flush replaces the saved set.
    rename_table(&world.db, "hidden_buffers_away", "hidden_buffers").await;
    world.add_note(2, "new");
    world.cx.executor().advance_clock(WRITE_DEBOUNCE);
    world.cx.run_until_parked();
    world.flush().await;
    assert_eq!(world.stored(), saved);
}

#[gpui::test]
async fn a_file_row_that_cannot_open_now_is_kept_for_the_next_start(
    cx_a: &mut TestAppContext,
    cx_b: &mut TestAppContext,
) {
    let a = file_row("/root/a.txt", Some("edited a\n"));
    let b = file_row("/root/b.txt", Some("edited b\n"));
    let mut world = world(cx_a, vec![a.clone(), b.clone()]).await;
    world.cx.update(|_, cx| {
        cx.global_mut::<RestoreState>()
            .failing_opens
            .push("/root/a.txt".to_string())
    });
    let report = world.restore().await;
    assert_eq!(report.restored.len(), 1, "{report:?}");
    assert!(report.skipped.is_empty(), "{report:?}");
    assert_eq!(report.kept.len(), 1, "{report:?}");
    assert!(report.kept[0].contains("/root/a.txt"), "{report:?}");

    // Written back, the row that did not open is kept after the live one, unsaved text and all.
    world.flush().await;
    assert_eq!(world.stored(), vec![b.clone(), a.clone()]);

    // At the next start it opens and its text is back.
    let mut next = restarted(
        cx_b,
        world.db.0.clone(),
        json!({ "a.txt": "disk a\n", "b.txt": "disk b\n" }),
    )
    .await;
    let report = next.restore().await;
    assert_eq!(report.restored.len(), 2, "{report:?}");
    assert!(report.kept.is_empty(), "{report:?}");
    let mut texts: Vec<String> = next
        .rows()
        .into_iter()
        .map(|row| next.file_text(row.id).0)
        .collect();
    texts.sort();
    assert_eq!(texts, vec!["edited a\n", "edited b\n"]);
}

#[gpui::test]
async fn a_kept_row_gives_way_to_a_live_buffer_of_its_path(cx: &mut TestAppContext) {
    let a = file_row("/root/a.txt", Some("edited a\n"));
    let mut world = world(cx, vec![a.clone()]).await;
    world.cx.update(|_, cx| {
        cx.global_mut::<RestoreState>()
            .failing_opens
            .push("/root/a.txt".to_string())
    });
    let report = world.restore().await;
    assert_eq!(report.kept.len(), 1, "{report:?}");
    world.flush().await;
    assert_eq!(world.stored(), vec![a.clone()]);

    // The user opens the file again: its live buffer is what the session keeps.
    let workspace = world.workspace.clone();
    let project = world
        .workspace
        .read_with(&world.cx, |workspace, _| workspace.project().clone());
    let opening = world.cx.update(|_, cx| {
        project.update(cx, |project, cx| {
            project.open_local_buffer(Path::new("/root/a.txt"), cx)
        })
    });
    let buffer = opening.await.expect("the file opens");
    let id = world.cx.update(|window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        crate::kinds::file::register_hidden(&workspace, &pane, buffer, 0, window, cx)
            .expect("the buffer registers")
    });
    world.flush().await;
    assert_eq!(world.stored(), vec![file_row("/root/a.txt", None)]);

    // Killed, it does not bring the old kept text back.
    world.cx.update(|_, cx| live::remove(id, cx));
    world.flush().await;
    assert!(world.stored().is_empty(), "{:?}", world.stored());
}

/// A recovery link that remembers what the restore told it.
struct TestLink(Rc<RefCell<Vec<(String, String)>>>);

impl RecoveryLink for TestLink {
    fn key_for(&self, _: &Path, _: &App) -> Option<String> {
        None
    }

    fn restored(&self, key: &str, text: &str, _: &mut App) {
        self.0
            .borrow_mut()
            .push((key.to_string(), text.to_string()));
    }
}

fn link(world: &mut World) -> Rc<RefCell<Vec<(String, String)>>> {
    let told = Rc::new(RefCell::new(Vec::new()));
    let link = TestLink(told.clone());
    world
        .cx
        .update(|_, cx| set_recovery_link(Some(Rc::new(link)), cx));
    told
}

fn keyed(row: StoredRow, key: &str) -> StoredRow {
    StoredRow {
        recovery_key: Some(key.to_string()),
        ..row
    }
}

#[gpui::test]
async fn a_restored_text_tells_recovery(cx: &mut TestAppContext) {
    let a = keyed(file_row("/root/a.txt", Some("edited a\n")), "a-key");
    let mut world = world(cx, vec![a]).await;
    let told = link(&mut world);
    let report = world.restore().await;
    assert_eq!(report.restored.len(), 1, "{report:?}");
    assert_eq!(
        *told.borrow(),
        vec![("a-key".to_string(), "edited a\n".to_string())]
    );
}

#[gpui::test]
async fn a_buffer_that_does_not_register_keeps_its_recovery_file(cx: &mut TestAppContext) {
    let a = keyed(file_row("/root/a.txt", Some("edited a\n")), "a-key");
    let mut world = world(cx, vec![a.clone()]).await;
    let told = link(&mut world);
    world
        .cx
        .update(|_, cx| cx.global_mut::<RestoreState>().failing_registers = true);
    let report = world.restore().await;
    assert!(report.restored.is_empty(), "{report:?}");
    assert_eq!(report.kept.len(), 1, "{report:?}");
    assert!(
        told.borrow().is_empty(),
        "recovery still keeps the only safe copy of the text"
    );
    world.flush().await;
    assert_eq!(world.stored(), vec![a], "the row is kept with its key");
}

/// Terminal buffers with display-only shells, which keep the directory each was asked to start in.
fn use_terminals(world: &mut World) {
    world.cx.update(|_, cx| {
        terminal_view::init(cx);
        terminal_view::terminals::use_display_only_terminals(cx);
    });
}

fn terminal_row(cwd: &str) -> StoredRow {
    row(
        "terminal",
        &RestoreRecord::Terminal {
            cwd: Some(cwd.to_string()),
        },
    )
}

impl World {
    /// Shows buffer `id` in the active pane and returns what its terminal view shows.
    fn shown_terminal_text(&mut self, id: bongos_buffers_model::BufferId) -> String {
        let workspace = self.workspace.clone();
        let pane = workspace.read_with(&self.cx, |workspace, _| workspace.active_pane().clone());
        self.cx
            .update(|window, cx| live::show(id, &workspace, &pane, window, cx));
        self.cx.run_until_parked();
        pane.read_with(&self.cx, |pane, cx| {
            let view = pane
                .active_item()
                .and_then(|item| item.downcast::<terminal_view::TerminalView>())
                .expect("the pane shows a terminal view");
            view.read(cx).entity().read(cx).get_content()
        })
    }

    fn shell_directories(&mut self) -> Vec<Option<std::path::PathBuf>> {
        self.cx
            .update(|_, cx| terminal_view::terminals::display_only_shell_directories(cx))
    }
}

#[gpui::test]
async fn restored_hidden_terminal_returns_as_a_new_shell_in_its_directory_with_the_note(
    cx: &mut TestAppContext,
) {
    let mut world = world_with(
        cx,
        json!({ "term-dir": { "file.txt": "" } }),
        vec![terminal_row("/root/term-dir")],
        true,
    )
    .await;
    use_terminals(&mut world);
    let report = world.restore().await;
    assert_eq!(report.restored.len(), 1, "{report:?}");
    assert!(
        report.kept.is_empty() && report.skipped.is_empty(),
        "{report:?}"
    );
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "terminal");
    assert!(rows[0].shown_in.is_empty(), "the terminal stays hidden");
    assert!(rows[0].live, "a new shell runs in it");
    assert_eq!(world.pane_items(), 0);
    assert_eq!(
        world.shell_directories(),
        vec![Some(std::path::PathBuf::from("/root/term-dir"))]
    );
    let text = world.shown_terminal_text(rows[0].id);
    assert!(
        text.contains(terminal_view::buffer::PREVIOUS_PROCESS_ENDED),
        "{text:?}"
    );
    assert!(!text.contains("is gone"), "{text:?}");
}

#[gpui::test]
async fn restored_terminal_whose_directory_is_gone_starts_in_the_project_root_naming_the_old_path(
    cx: &mut TestAppContext,
) {
    let mut world = world_with(
        cx,
        json!({ "a.txt": "" }),
        vec![terminal_row("/root/removed-dir")],
        true,
    )
    .await;
    use_terminals(&mut world);
    let report = world.restore().await;
    assert_eq!(report.restored.len(), 1, "{report:?}");
    assert_eq!(
        world.shell_directories(),
        vec![Some(std::path::PathBuf::from("/root"))]
    );
    let id = world.rows()[0].id;
    let text = world.shown_terminal_text(id);
    assert!(
        text.contains(terminal_view::buffer::PREVIOUS_PROCESS_ENDED),
        "{text:?}"
    );
    assert!(
        text.contains(&terminal_view::buffer::directory_gone_note(
            "/root/removed-dir",
            true
        )),
        "{text:?}"
    );
}

#[gpui::test]
async fn restored_terminal_row_with_no_restorer_is_kept_for_the_next_start(
    cx: &mut TestAppContext,
) {
    let mut world = world(cx, vec![terminal_row("/root")]).await;
    let report = world.restore().await;
    assert!(report.restored.is_empty());
    assert_eq!(report.kept.len(), 1, "{report:?}");
    assert!(world.rows().is_empty());
}

#[gpui::test]
async fn an_updated_row_fact_schedules_no_restore_write(cx: &mut TestAppContext) {
    let mut world = world(cx, Vec::new()).await;
    world.restore().await;
    let id = world.add_note(1, "text");
    world.flush().await;
    let pending = |world: &mut World| {
        world
            .cx
            .update(|_, cx| cx.global::<RestoreState>().pending.is_some())
    };
    assert!(!pending(&mut world), "the flush left nothing scheduled");
    world.cx.update(|_, cx| {
        let registry = LiveBuffers::global(cx).expect("registry installed");
        registry.update(cx, |_, cx| cx.emit(live::LiveBuffersEvent::Updated(id)));
    });
    assert!(!pending(&mut world), "an update writes nothing");
    world.cx.update(|_, cx| {
        let registry = LiveBuffers::global(cx).expect("registry installed");
        registry.update(cx, |_, cx| cx.emit(live::LiveBuffersEvent::Changed(id)));
    });
    assert!(pending(&mut world), "a change does schedule a write");
}
