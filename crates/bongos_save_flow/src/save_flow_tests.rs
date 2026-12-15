//! Tests of the save modal: the session chain over the save flow model, the note writes, and what
//! a failed, interrupted or slow write leaves behind. Each test has its own temporary folders, a
//! pinned clock for the dates the scratch store writes, and waits on conditions, never on time.

use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use ::fs::{Fs, RealFs};
use bongos_buffers::{Origin, ScratchBuffers};
use bongos_minibuffer::SessionView;
use bongos_save_flow_model::Row;
use bongos_scratch::{NoteView, ScratchClock, ScratchDirs, ScratchNotes, init_notes};
use bongos_work::model::layout;
use bongos_work::{WorkDirs, WorkStore};
use chrono::{DateTime, TimeZone as _, Utc};
use editor::{Editor, MultiBufferOffset, SelectionEffects};
use futures::channel::oneshot;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use language::{Buffer, LanguageRegistry};
use parking_lot::Mutex;
use project::Project;
use settings::SettingsStore;
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::write::{self, ProjectWriter};
use crate::{
    ALREADY_SAVING_MESSAGE, Hooks, LastSession, NAME_HOST, NAME_PROMPT, SAVING_MESSAGE,
    SaveRequest, TestHooks, WHERE_HOST, WHERE_PROMPT, changed_message, not_available_message,
    saved_message,
};

/// The clock the scratch store writes its dates with, pinned.
struct TestClock(Mutex<DateTime<Utc>>);

impl ScratchClock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        *self.0.lock()
    }
}

const PROJECT_SLUG: &str = "invoicing";
const PROJECT_TITLE: &str = "Invoicing";

const MAKE_PROJECT: &str = "Make a new project";
const SCRATCH_NOTE: &str = "Save as a scratch note";
const FILE: &str = "Save as a file";

#[derive(Default)]
struct Options {
    /// A project `Invoicing` holding the note `todo.md`.
    project: bool,
    /// The scratch store's folder cannot be made, so every scratch note write fails.
    blocked_scratch_store: bool,
}

struct Env {
    workspace: Entity<Workspace>,
    notes: Entity<ScratchNotes>,
    scratch_root: PathBuf,
    work_root: PathBuf,
    messages: Rc<RefCell<Vec<String>>>,
    cx: VisualTestContext,
    _temp: TempDir,
}

fn write_file(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A window over an empty project with scratch buffers, scratch notes and a Work tree on, each in
/// a fresh temporary folder, with both sessions of the modal routed to the minibuffer strip.
async fn setup(cx: &mut TestAppContext, options: Options) -> Env {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = fs::canonicalize(temp.path()).unwrap();
    let work_root = base.join("work");
    fs::create_dir_all(&work_root).unwrap();
    if options.project {
        let project_dir = layout::project_dir(&work_root, PROJECT_SLUG);
        write_file(
            &layout::project_file(&project_dir),
            &format!("schema = 1\ntitle = \"{PROJECT_TITLE}\"\n"),
        );
        write_file(
            &layout::task_file(&project_dir),
            &format!(
                "schema = 1\nid = \"g1\"\ngoal = \"{PROJECT_TITLE}\"\nkind = \"pr-ship\"\n\
                 status = \"open\"\ncreated = 2020-01-01T10:00:00Z\n"
            ),
        );
        write_file(
            &project_dir.join(layout::NOTES_DIR).join("todo.md"),
            "todo\n",
        );
    }
    let scratch_root = if options.blocked_scratch_store {
        let blocker = base.join("blocker");
        fs::write(&blocker, "a file where a folder should be").unwrap();
        blocker.join("scratch")
    } else {
        base.join("scratch")
    };
    let clock = Arc::new(TestClock(Mutex::new(
        Utc.with_ymd_and_hms(2026, 3, 4, 9, 0, 0).unwrap(),
    )));
    let dirs = ScratchDirs::new(scratch_root.clone());
    let notes = cx.update(|cx| {
        AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_buffers::init(cx);
        bongos_scratch::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_user_settings(
                    r#"{
                        "scratch_buffers": { "enabled": true },
                        "scratch": { "enabled": true },
                        "work": { "enabled": true },
                        "project_repository": { "enabled": false }
                    }"#,
                    cx,
                )
                .result()
                .unwrap();
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![WHERE_HOST.to_string(), NAME_HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
        let languages = Arc::new(LanguageRegistry::test(cx.background_executor().clone()));
        init_notes(dirs, clock, languages, cx)
    });
    let real_fs: Arc<dyn Fs> = Arc::new(RealFs::new(None, cx.executor()));
    let store = cx.update(|cx| {
        bongos_work::init(real_fs.clone(), WorkDirs::for_test(work_root.clone()), cx);
        WorkStore::global(cx).unwrap()
    });
    let project = Project::test(real_fs, [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });
    let mut env = Env {
        workspace,
        notes,
        scratch_root,
        work_root,
        messages,
        cx,
        _temp: temp,
    };
    env.wait_until("the first read of the Work tree", |env| {
        store.read_with(&env.cx, |store, _| store.snapshot().is_some())
    })
    .await;
    env
}

impl Env {
    /// Runs the executor until `check` holds; panics after a generous number of rounds, so a hang
    /// fails instead of blocking.
    async fn wait_until(&mut self, what: &str, check: impl Fn(&mut Env) -> bool) {
        for _ in 0..2400 {
            self.cx.run_until_parked();
            if check(self) {
                return;
            }
            self.cx.executor().timer(Duration::from_millis(25)).await;
        }
        panic!("timed out waiting for {what}");
    }

    /// Makes the scratch buffer `name` holding `text` and shows it in the active pane, active.
    fn scratch_tab(&mut self, name: &str, text: &str) -> Entity<Editor> {
        let name = name.to_string();
        let editor = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                ScratchBuffers::create(workspace, &name, Origin::User, window, cx)
                    .expect("the scratch buffer is made");
                let pane = workspace.active_pane().clone();
                ScratchBuffers::reveal(&name, workspace, &pane, window, cx)
                    .expect("the scratch buffer is shown")
            });
        if !text.is_empty() {
            let buffer = self.buffer(&editor);
            buffer.update(&mut self.cx, |buffer, cx| buffer.set_text(text, cx));
        }
        self.cx.run_until_parked();
        editor
    }

    fn activate(&mut self, editor: &Entity<Editor>) {
        let editor = editor.clone();
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.activate_item(&editor, true, true, window, cx);
            });
        self.cx.run_until_parked();
    }

    fn set_cursor(&mut self, editor: &Entity<Editor>, offset: usize) {
        editor.update_in(&mut self.cx, |editor, window, cx| {
            editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
                selections.select_ranges([MultiBufferOffset(offset)..MultiBufferOffset(offset)])
            })
        });
    }

    fn cursor(&mut self, editor: &Entity<Editor>) -> usize {
        editor.update(&mut self.cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor
                .selections
                .newest::<MultiBufferOffset>(&snapshot)
                .head()
                .0
        })
    }

    fn buffer(&mut self, editor: &Entity<Editor>) -> Entity<Buffer> {
        self.cx.read(|cx| {
            editor
                .read(cx)
                .buffer()
                .read(cx)
                .as_singleton()
                .expect("one buffer")
        })
    }

    fn text(&mut self, editor: &Entity<Editor>) -> String {
        let buffer = self.buffer(editor);
        self.cx.read(|cx| buffer.read(cx).text())
    }

    fn read_only(&mut self, editor: &Entity<Editor>) -> bool {
        let editor = editor.clone();
        self.cx.read(|cx| editor.read(cx).read_only(cx))
    }

    fn type_text(&mut self, editor: &Entity<Editor>, text: &str) {
        editor.update_in(&mut self.cx, |editor, window, cx| {
            editor.handle_input(text, window, cx)
        });
        self.cx.run_until_parked();
    }

    fn scratch_names(&mut self) -> Vec<String> {
        self.cx.read(|cx| {
            ScratchBuffers::global(cx)
                .expect("the registry is installed")
                .read(cx)
                .names()
                .map(str::to_string)
                .collect()
        })
    }

    /// The tab titles of the active pane.
    fn tabs(&mut self) -> Vec<String> {
        self.cx.read(|cx| {
            self.workspace
                .read(cx)
                .active_pane()
                .read(cx)
                .items()
                .map(|item| item.tab_content_text(0, cx).to_string())
                .collect()
        })
    }

    fn active_note(&mut self) -> Option<Entity<NoteView>> {
        self.cx.read(|cx| {
            self.workspace
                .read(cx)
                .active_item(cx)?
                .downcast::<NoteView>()
        })
    }

    fn active_editor(&mut self) -> Option<Entity<Editor>> {
        self.cx
            .read(|cx| self.workspace.read(cx).active_item_as::<Editor>(cx))
    }

    fn open_save(&mut self, editor: &Entity<Editor>) {
        let editor = editor.clone();
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                crate::open_save(workspace, SaveRequest { editor }, window, cx)
            });
        self.cx.run_until_parked();
    }

    /// The prompt of the open session, if one is open.
    fn prompt(&mut self) -> Option<String> {
        self.cx.read(|cx| {
            let view = self.workspace.read(cx).active_modal::<SessionView>(cx)?;
            Some(view.read(cx).prompt_text().to_string())
        })
    }

    /// The rows of the open session, in order, read by walking the selection down.
    fn rows(&mut self) -> Vec<String> {
        let handle = self.cx.read(|cx| cx.global::<LastSession>().0.clone());
        let mut seen = Vec::new();
        let mut labels = Vec::new();
        loop {
            let (index, label) = self.cx.read(|cx| {
                let label = handle.selected(cx).and_then(|value| {
                    value
                        .downcast_ref::<Row>()
                        .map(|row| row.label().to_string())
                });
                (handle.selected_index(cx), label)
            });
            let (Some(index), Some(label)) = (index, label) else {
                break;
            };
            if seen.contains(&index) || seen.len() > 10 {
                break;
            }
            seen.push(index);
            labels.push(label);
            self.cx.dispatch_action(minibuffer::SelectNext);
            self.cx.run_until_parked();
        }
        labels
    }

    /// Types `query` into the first session and confirms the first row it leaves.
    fn pick(&mut self, query: &str) {
        assert_eq!(self.prompt().as_deref(), Some(WHERE_PROMPT));
        self.cx.simulate_input(query);
        self.cx.run_until_parked();
        self.cx.dispatch_action(minibuffer::Confirm);
        self.cx.run_until_parked();
    }

    /// Types `text` (nothing for the default) into the name session and confirms it.
    fn answer(&mut self, text: &str) {
        assert_eq!(self.prompt().as_deref(), Some(NAME_PROMPT));
        if !text.is_empty() {
            self.cx.simulate_input(text);
            self.cx.run_until_parked();
        }
        self.cx.dispatch_action(minibuffer::Confirm);
        self.cx.run_until_parked();
    }

    fn cancel(&mut self) {
        self.cx.dispatch_action(minibuffer::Cancel);
        self.cx.run_until_parked();
    }

    fn messages(&self) -> Vec<String> {
        self.messages.borrow().clone()
    }

    fn has_message_starting(&self, prefix: &str) -> bool {
        self.messages
            .borrow()
            .iter()
            .any(|line| line.starts_with(prefix))
    }

    /// Holds the next save's background task before it builds the text, until the sender is
    /// used.
    fn hold_next_write(&mut self) -> oneshot::Sender<()> {
        let (sender, receiver) = oneshot::channel();
        self.set_hooks(Hooks {
            gate: Some(receiver),
            project_writer: write::create_project_note,
        });
        sender
    }

    fn set_project_writer(&mut self, project_writer: ProjectWriter) {
        self.set_hooks(Hooks {
            gate: None,
            project_writer,
        });
    }

    fn set_hooks(&mut self, hooks: Hooks) {
        self.cx.update(|_, cx| cx.set_global(TestHooks(hooks)));
    }

    fn project_notes(&self) -> PathBuf {
        layout::project_dir(&self.work_root, PROJECT_SLUG).join(layout::NOTES_DIR)
    }

    /// The texts of the scratch note files, in file name order.
    fn scratch_note_texts(&self) -> Vec<String> {
        let mut paths: Vec<PathBuf> = match fs::read_dir(&self.scratch_root) {
            Ok(entries) => entries
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.extension().is_some_and(|ext| ext == "md"))
                .collect(),
            Err(_) => Vec::new(),
        };
        paths.sort();
        paths
            .iter()
            .map(|path| fs::read_to_string(path).unwrap())
            .collect()
    }

    fn note_name(&mut self, view: &Entity<NoteView>) -> Option<String> {
        let id = self.cx.read(|cx| view.read(cx).id().clone());
        self.notes
            .read_with(&self.cx, |notes, _| notes.note_name(&id))
            .map(|name| name.to_string())
    }
}

/// The file names in `dir`, sorted; none when it is missing.
fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

/// A project note write cut off after its temporary file was written, as by a crash before the
/// file was published.
fn interrupted_write(dir: &Path, name: &str, text: &str) -> io::Result<PathBuf> {
    let notes = dir.join(layout::NOTES_DIR);
    fs::create_dir_all(&notes)?;
    fs::write(
        notes.join(format!(".{name}.md.tmp-crash")),
        &text[..text.len() / 2],
    )?;
    Err(io::Error::new(io::ErrorKind::Interrupted, "write cut off"))
}

/// A project note write that reserved its file empty and then failed to fill it.
fn reserve_then_fail(dir: &Path, name: &str, _: &str) -> io::Result<PathBuf> {
    let path = dir.join(layout::NOTES_DIR).join(format!("{name}.md"));
    fs::File::create_new(&path)?;
    Err(io::Error::other("disk full"))
}

#[gpui::test]
async fn with_no_projects_only_the_three_choices_show_and_the_first_note_is_scratch_1(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, Options::default()).await;
    let editor = env.scratch_tab("*scratch*", "milk\n");
    env.open_save(&editor);

    assert_eq!(env.prompt().as_deref(), Some(WHERE_PROMPT));
    assert_eq!(env.rows(), [MAKE_PROJECT, SCRATCH_NOTE, FILE]);

    env.pick("scratch note");
    env.answer("");
    env.wait_until("the note to replace the scratch buffer", |env| {
        env.active_note().is_some()
    })
    .await;

    let view = env.active_note().unwrap();
    assert_eq!(env.note_name(&view).as_deref(), Some("scratch-1"));
    assert_eq!(env.scratch_note_texts(), ["milk\n"]);
    assert!(env.messages().contains(&saved_message("scratch-1")));
}

#[gpui::test]
async fn a_failed_write_keeps_the_scratch_buffer_writable_with_its_text(cx: &mut TestAppContext) {
    let mut env = setup(
        cx,
        Options {
            blocked_scratch_store: true,
            ..Options::default()
        },
    )
    .await;
    let editor = env.scratch_tab("*scratch*", "milk\n");
    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("groceries");
    env.wait_until("the failure to be echoed", |env| {
        env.has_message_starting("Not saved: ")
    })
    .await;

    assert_eq!(env.text(&editor), "milk\n");
    assert!(!env.read_only(&editor), "the buffer is writable again");
    assert_eq!(env.scratch_names(), ["*scratch*"]);
    assert_eq!(env.active_editor(), Some(editor.clone()));
    assert_eq!(env.scratch_note_texts(), Vec::<String>::new());
    env.type_text(&editor, "eggs");
    assert_eq!(env.text(&editor), "milk\neggs", "typing works again");
}

#[gpui::test]
async fn an_interrupted_note_write_leaves_the_scratch_buffer_and_at_most_a_temp_file(
    cx: &mut TestAppContext,
) {
    let mut env = setup(
        cx,
        Options {
            project: true,
            ..Options::default()
        },
    )
    .await;
    let editor = env.scratch_tab("*scratch*", "first draft\n");
    env.set_project_writer(interrupted_write);
    env.open_save(&editor);
    env.pick("invoic");
    env.answer("draft");
    env.wait_until("the failure to be echoed", |env| {
        env.has_message_starting("Not saved: ")
    })
    .await;

    assert_eq!(
        file_names(&env.project_notes()),
        [".draft.md.tmp-crash", "todo.md"],
        "no note was published, only the temporary file is left"
    );
    assert_eq!(env.text(&editor), "first draft\n");
    assert!(!env.read_only(&editor));
    assert_eq!(env.scratch_names(), ["*scratch*"]);
}

#[gpui::test]
async fn a_reserved_empty_note_file_is_removed_when_the_write_fails(cx: &mut TestAppContext) {
    let mut env = setup(
        cx,
        Options {
            project: true,
            ..Options::default()
        },
    )
    .await;
    let editor = env.scratch_tab("*scratch*", "first draft\n");
    env.set_project_writer(reserve_then_fail);
    env.open_save(&editor);
    env.pick("invoic");
    env.answer("draft");
    env.wait_until("the failure to be echoed", |env| {
        env.has_message_starting("Not saved: ")
    })
    .await;

    assert_eq!(file_names(&env.project_notes()), ["todo.md"]);
    assert!(env.messages().iter().any(|line| line.contains("disk full")));
    assert_eq!(env.text(&editor), "first draft\n");
    assert!(!env.read_only(&editor));
    assert_eq!(env.scratch_names(), ["*scratch*"]);
}

#[gpui::test]
async fn typing_while_the_note_is_written_is_blocked(cx: &mut TestAppContext) {
    let mut env = setup(cx, Options::default()).await;
    let editor = env.scratch_tab("*scratch*", "milk\n");
    env.type_text(&editor, "eggs");
    assert_eq!(
        env.text(&editor),
        "milk\neggs",
        "typing works before the save"
    );
    let release = env.hold_next_write();
    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("groceries");

    assert_eq!(env.prompt(), None, "the modal closed on the answer");
    assert!(env.read_only(&editor));
    env.type_text(&editor, " ham");
    assert_eq!(
        env.text(&editor),
        "milk\neggs",
        "nothing typed during the write"
    );

    release.send(()).unwrap();
    env.wait_until("the note to replace the scratch buffer", |env| {
        env.active_note().is_some()
    })
    .await;
    assert_eq!(env.scratch_note_texts(), ["milk\neggs"]);
}

#[gpui::test]
async fn a_large_buffer_closes_the_modal_before_the_background_write(cx: &mut TestAppContext) {
    const SIZE: usize = 50 * 1024 * 1024;
    let mut env = setup(cx, Options::default()).await;
    let line = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcde\n";
    let text = line.repeat(SIZE / line.len());
    let editor = env.scratch_tab("*scratch*", &text);
    let release = env.hold_next_write();
    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("big");

    assert_eq!(env.prompt(), None, "the modal answered before the write");
    assert!(env.read_only(&editor));
    assert!(env.messages().iter().any(|line| line == SAVING_MESSAGE));
    assert_eq!(
        env.scratch_note_texts(),
        Vec::<String>::new(),
        "the write waits on the background task"
    );

    release.send(()).unwrap();
    env.wait_until("the note to replace the scratch buffer", |env| {
        env.active_note().is_some()
    })
    .await;
    let written = env.scratch_note_texts();
    assert_eq!(written.len(), 1);
    assert!(written[0] == text, "the note holds the whole buffer");
    assert!(!env.scratch_names().contains(&"*scratch*".to_string()));
}

#[gpui::test]
async fn saving_to_a_project_refuses_a_taken_name_then_writes_the_note_in_place(
    cx: &mut TestAppContext,
) {
    let mut env = setup(
        cx,
        Options {
            project: true,
            ..Options::default()
        },
    )
    .await;
    env.scratch_tab("*left*", "");
    let editor = env.scratch_tab("*scratch*", "first line\nsecond\n");
    env.scratch_tab("*right*", "");
    env.activate(&editor);
    env.set_cursor(&editor, 7);
    env.open_save(&editor);

    assert_eq!(
        env.rows(),
        [PROJECT_TITLE, MAKE_PROJECT, SCRATCH_NOTE, FILE]
    );
    env.pick("invoic");
    env.answer("TODO");
    assert_eq!(
        env.prompt().as_deref(),
        Some(NAME_PROMPT),
        "a taken name keeps the session open"
    );
    assert_eq!(file_names(&env.project_notes()), ["todo.md"]);

    env.cx.dispatch_action(editor::actions::SelectAll);
    env.answer("plan");
    let notes = env.project_notes();
    env.wait_until("the note to replace the scratch buffer", |env| {
        !env.scratch_names().contains(&"*scratch*".to_string())
            && env.tabs().len() == 3
            && env.active_editor().is_some_and(|active| active != editor)
    })
    .await;

    assert_eq!(
        fs::read_to_string(notes.join("plan.md")).unwrap(),
        "first line\nsecond\n"
    );
    let tabs = env.tabs();
    assert_eq!(tabs.len(), 3);
    assert_eq!([tabs[0].as_str(), tabs[2].as_str()], ["*left*", "*right*"]);
    assert!(
        tabs[1].ends_with("notes/plan.md"),
        "the note took the scratch buffer's tab: {tabs:?}"
    );
    let note = env.active_editor().unwrap();
    let note_buffer = env.buffer(&note);
    assert!(env.cx.read(|cx| note_buffer.read(cx).file().is_some()));
    assert_eq!(env.cursor(&note), 7);
    assert!(env.messages().contains(&saved_message("plan")));
}

#[gpui::test]
async fn saving_as_a_scratch_note_keeps_the_tab_index_and_cursor_and_frees_the_name(
    cx: &mut TestAppContext,
) {
    let mut env = setup(cx, Options::default()).await;
    env.scratch_tab("*left*", "");
    let editor = env.scratch_tab("*scratch*", "milk\neggs\n");
    env.scratch_tab("*right*", "");
    env.activate(&editor);
    env.set_cursor(&editor, 4);
    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("groceries");
    env.wait_until("the note to replace the scratch buffer", |env| {
        env.active_note().is_some() && env.tabs().len() == 3
    })
    .await;

    assert_eq!(env.tabs(), ["*left*", "groceries", "*right*"]);
    let view = env.active_note().unwrap();
    assert_eq!(env.note_name(&view).as_deref(), Some("groceries"));
    let note_editor = env.cx.read(|cx| view.read(cx).editor().clone());
    assert_eq!(env.cursor(&note_editor), 4);
    assert_eq!(env.scratch_note_texts(), ["milk\neggs\n"]);
    assert_eq!(env.scratch_names(), ["*left*", "*right*"]);
    let made = env
        .workspace
        .update_in(&mut env.cx, |workspace, window, cx| {
            ScratchBuffers::create(workspace, "*scratch*", Origin::User, window, cx)
        });
    let made = made.expect("the freed name makes a new scratch buffer");
    assert_eq!(env.text(&made), "", "the name is free: a new, empty buffer");
}

#[gpui::test]
async fn canceling_at_any_step_writes_nothing(cx: &mut TestAppContext) {
    let mut env = setup(
        cx,
        Options {
            project: true,
            ..Options::default()
        },
    )
    .await;
    let editor = env.scratch_tab("*scratch*", "milk\n");

    env.open_save(&editor);
    env.cancel();
    assert_eq!(env.prompt(), None);

    env.open_save(&editor);
    env.pick("invoic");
    env.cancel();
    assert_eq!(env.prompt(), None);

    env.open_save(&editor);
    env.pick("scratch note");
    env.cancel();
    assert_eq!(env.prompt(), None);

    // The choices this modal does not carry out end it with a message and change nothing.
    env.open_save(&editor);
    env.pick("fi");
    assert_eq!(env.prompt(), None);
    assert!(env.messages().contains(&not_available_message(FILE)));
    env.open_save(&editor);
    env.pick("new project");
    assert!(
        env.messages()
            .contains(&not_available_message(MAKE_PROJECT))
    );

    env.cx.run_until_parked();
    assert_eq!(file_names(&env.project_notes()), ["todo.md"]);
    assert_eq!(env.scratch_note_texts(), Vec::<String>::new());
    assert!(!env.messages().iter().any(|line| line == SAVING_MESSAGE));
    assert_eq!(env.text(&editor), "milk\n");
    assert!(!env.read_only(&editor));
    assert_eq!(env.scratch_names(), ["*scratch*"]);
    assert_eq!(env.active_editor(), Some(editor.clone()));
}

#[gpui::test]
async fn text_appended_during_the_write_keeps_the_scratch_buffer(cx: &mut TestAppContext) {
    let mut env = setup(cx, Options::default()).await;
    let editor = env.scratch_tab("*scratch*", "milk\n");
    let buffer = env.buffer(&editor);
    let release = env.hold_next_write();
    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("groceries");
    assert!(env.read_only(&editor));

    let length = env.cx.read(|cx| buffer.read(cx).len());
    buffer.update(&mut env.cx, |buffer, cx| {
        buffer.edit([(length..length, "eggs\n")], None, cx)
    });
    release.send(()).unwrap();
    env.wait_until("the change to be echoed", |env| {
        env.messages().contains(&changed_message("groceries"))
    })
    .await;

    assert_eq!(
        env.scratch_note_texts(),
        ["milk\n"],
        "the note holds the snapshot"
    );
    assert_eq!(
        env.scratch_names(),
        ["*scratch*"],
        "the scratch buffer is kept"
    );
    assert_eq!(env.text(&editor), "milk\neggs\n");
    assert!(!env.read_only(&editor), "the buffer is writable again");
    assert!(!env.messages().contains(&saved_message("groceries")));
}

#[gpui::test]
async fn a_second_save_during_a_write_is_refused_and_makes_no_second_note(cx: &mut TestAppContext) {
    let mut env = setup(cx, Options::default()).await;
    let editor = env.scratch_tab("*scratch*", "milk\n");
    let release = env.hold_next_write();
    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("groceries");

    env.open_save(&editor);
    assert_eq!(env.prompt(), None, "no modal opens during the write");
    assert!(env.messages().contains(&ALREADY_SAVING_MESSAGE.to_string()));

    release.send(()).unwrap();
    env.wait_until("the note to replace the scratch buffer", |env| {
        env.active_note().is_some()
    })
    .await;
    assert_eq!(env.scratch_note_texts(), ["milk\n"], "one note only");

    let again = env.scratch_tab("*again*", "eggs\n");
    env.open_save(&again);
    assert_eq!(
        env.prompt().as_deref(),
        Some(WHERE_PROMPT),
        "the mark is cleared once the save is done"
    );
}

#[gpui::test]
async fn an_invalid_or_taken_name_is_refused_and_keeps_the_session_open(cx: &mut TestAppContext) {
    let mut env = setup(
        cx,
        Options {
            project: true,
            ..Options::default()
        },
    )
    .await;
    let editor = env.scratch_tab("*scratch*", "milk\n");

    env.open_save(&editor);
    env.pick("invoic");
    env.answer("a/b");
    assert_eq!(
        env.prompt().as_deref(),
        Some(NAME_PROMPT),
        "invalid, project"
    );
    env.cancel();

    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("a/b");
    assert_eq!(
        env.prompt().as_deref(),
        Some(NAME_PROMPT),
        "invalid, scratch"
    );
    env.cancel();
    assert_eq!(file_names(&env.project_notes()), ["todo.md"]);
    assert_eq!(env.scratch_note_texts(), Vec::<String>::new());

    env.open_save(&editor);
    env.pick("scratch note");
    env.answer("groceries");
    env.wait_until("the note to replace the scratch buffer", |env| {
        env.active_note().is_some()
    })
    .await;

    let second = env.scratch_tab("*second*", "eggs\n");
    env.open_save(&second);
    env.pick("scratch note");
    env.answer("groceries");
    assert_eq!(
        env.prompt().as_deref(),
        Some(NAME_PROMPT),
        "a taken scratch name keeps the session open"
    );
    assert_eq!(env.scratch_note_texts(), ["milk\n"]);
}
