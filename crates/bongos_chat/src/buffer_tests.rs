//! Chat buffers in a real window over a fake runtime: each chat is a display-only terminal the
//! test adds to the runtime as a launch would (no CLI, no PTY), and reports are handed to the
//! runtime as the report server would. Only the Work store's file watcher runs in real time, and
//! the tests wait on its events with a generous hang guard.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_buffers_core::live::{self, LiveBuffers, LiveBuffersEvent};
use bongos_buffers_core::modes::{ModeKind, ModeRegistry};
use bongos_buffers_model::{Activity, BufferId, Location, ModeName};
use bongos_chat_model::channel::report::{AgentName, ChatId, Event, Report, Token};
use bongos_chat_model::{Agent, ChatRecord, Layout, read_record, record_path, write_record};
use bongos_minibuffer::ReadKeyView;
use bongos_window::actions::{DeleteWindow, SplitWindowRight};
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use fs::RealFs;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use settings::{KeymapFile, Settings as _, SettingsStore};
use tempfile::TempDir;
use terminal::{Terminal, TerminalBuilder, terminal_settings::AlternateScroll};
use ui::DotState;
use util::paths::PathStyle;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Pane, Workspace};

use crate::buffer::{CHAT_MODE, ChatBufferView, FailClose, RUNNING_TURN_REASON, activity_of};
use crate::list_view::{ChatListView, Row};
use crate::runtime_tests::{set_chat_settings, wait_for, write};
use crate::{ChatDirs, ChatRuntime, ChatState, ChatStore, ChatsSettings, init_surface};

/// The `chats.default_width` every world sets, so the width of the list window is told apart.
const LIST_WIDTH: f32 = 320.;

/// The hang guard of a wait on the Work store's watcher: far longer than it ever takes.
const HANG_GUARD: Duration = Duration::from_secs(60);

pub(super) struct World {
    _temp: TempDir,
    pub(super) scope: PathBuf,
    cwd: PathBuf,
    pub(super) store: Entity<ChatStore>,
    pub(super) runtime: Entity<ChatRuntime>,
    workspace: Entity<Workspace>,
    messages: Rc<RefCell<Vec<String>>>,
    pub(super) cx: VisualTestContext,
}

/// A chat the test runs: its record and its fake terminal.
pub(super) struct FakeChat {
    pub(super) record: ChatRecord,
    terminal: Entity<Terminal>,
    token: Option<Token>,
}

/// A window on a work tree with one task, chats on, and buffers on when `buffers` is true. The
/// runtime is the global one and runs no chat yet.
pub(super) async fn setup(cx: &mut TestAppContext) -> World {
    cx.executor().allow_parking();
    let temp = TempDir::new().unwrap();
    let base = std::fs::canonicalize(temp.path()).unwrap();
    let root = base.join("work");
    let scope = root.join("projects/invoicing/tasks/backfill");
    write(
        &root.join("projects/invoicing/project.toml"),
        "schema = 1\ntitle = \"Invoicing\"\n",
    );
    write(
        &root.join("projects/invoicing/task.toml"),
        "schema = 1\nid = \"top\"\ngoal = \"Invoicing\"\nkind = \"other\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n",
    );
    write(
        &scope.join("task.toml"),
        "schema = 1\nid = \"t1\"\ngoal = \"Backfill usage events\"\nkind = \"pr-ship\"\n\
         status = \"open\"\ncreated = 2020-01-01T10:00:00Z\n",
    );
    let cwd = base.join("worktree");
    std::fs::create_dir_all(&cwd).unwrap();
    let home = base.join("home");
    std::fs::create_dir_all(&home).unwrap();

    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        cx.set_global(db::AppDatabase::test_new());
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        bongos_window::init(cx);
        terminal_view::init(cx);
        bongos_buffers::init(cx);
        cx.default_global::<MinibufferRouting>();
        WorkSettings::register(cx);
        ChatsSettings::register(cx);
        crate::buffer::register_mode(cx);
        app_state
    });
    set_chat_settings(cx, true, 60);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.chats.get_or_insert_default().default_width = Some(LIST_WIDTH);
            });
        });
        crate::list_view::register_list_surface(cx);
    });
    let messages = Rc::new(RefCell::new(Vec::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });

    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let work = cx.update(|cx| {
        bongos_work::init(fs, WorkDirs::for_test(root), cx);
        WorkStore::global(cx).unwrap()
    });
    let dirs = ChatDirs {
        types_root: base.join("chat-types"),
        runtime: base.join("runtime"),
    };
    let store = cx.new(|cx| ChatStore::new(work, dirs, cx));
    let runtime = cx.new(|cx| ChatRuntime::new(store.clone(), home, cx));
    cx.update(|cx| ChatRuntime::set_global(runtime.clone(), cx));

    // The project's file system is a fake one: the scope directory exists there, so the prompts
    // file of a chat can be created in it.
    app_state.fs.create_dir(&scope).await.unwrap();
    let project = project::Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| {
        let multi_workspace = MultiWorkspace::test_new(project, window, cx);
        multi_workspace.workspace().update(cx, |workspace, cx| {
            crate::register(workspace);
            init_surface(workspace, window, cx);
        });
        multi_workspace
    });
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let pane = workspace.read_with(&cx, |workspace, _| workspace.active_pane().clone());
    cx.update(|window, cx| window.focus(&pane.focus_handle(cx), cx));
    cx.run_until_parked();
    World {
        _temp: temp,
        scope,
        cwd,
        store,
        runtime,
        workspace,
        messages,
        cx,
    }
}

fn record_file(scope: &Path, id: &str) -> PathBuf {
    record_path(scope, id)
}

impl World {
    /// Writes the record of a prompted chat named `name` and waits for the index to list it.
    pub(super) async fn record(&mut self, name: &str) -> ChatRecord {
        self.record_in_layout(name, Layout::ChatOnly).await
    }

    /// [`World::record`] with the layout the record asks for.
    async fn record_in_layout(&mut self, name: &str, layout: Layout) -> ChatRecord {
        let mut record = ChatRecord::new(Agent::Claude, "plan", self.cwd.clone());
        record.name = name.to_string();
        record.layout = layout;
        record.prompted = true;
        record.session_id = Some(format!("session-of-{}", record.id));
        let path = record_file(&self.scope, &record.id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_record(&path, &record).unwrap();
        let store = self.store.clone();
        let id = record.id.clone();
        wait_for(&mut self.cx, "the record in the index", HANG_GUARD, |cx| {
            store.read_with(cx, |store, _| store.find(&id).is_some())
        })
        .await;
        record
    }

    /// Starts `record` in the runtime over a new display-only terminal, as a launch (or a resume)
    /// would; with `channel`, the chat reports over a channel.
    pub(super) fn run(&mut self, record: &ChatRecord, channel: bool) -> FakeChat {
        let terminal = self.cx.update(|_, cx| {
            cx.new(|cx| {
                TerminalBuilder::new_display_only(
                    Default::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .subscribe(cx)
            })
        });
        let token = channel.then(|| Token::new(&format!("token-{}", record.id)).unwrap());
        let path = record_file(&self.scope, &record.id);
        let (inserted, inserted_token) = (terminal.clone(), token.clone());
        self.runtime.update(&mut self.cx, |runtime, cx| {
            runtime.insert_test_chat(record, path, inserted, inserted_token, cx)
        });
        self.cx.run_until_parked();
        FakeChat {
            record: record.clone(),
            terminal,
            token,
        }
    }

    /// Hands `event` of `chat` to the runtime as the report server would.
    fn report(&mut self, chat: &FakeChat, event: Event, at: u64) {
        let report = Report {
            chat: ChatId::new(&chat.record.id).unwrap(),
            token: chat.token.clone().expect("the chat has a channel"),
            at,
            agent: AgentName::claude(),
            event,
            session: None,
        };
        self.runtime
            .update(&mut self.cx, |runtime, cx| runtime.on_report(report, cx));
        self.cx.run_until_parked();
    }

    /// `chat: open` of a running chat, or the list's enter: shows the chat.
    fn reveal(&mut self, chat_id: &str) -> bool {
        let shown = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                crate::commands::reveal(chat_id, workspace, window, cx)
            });
        self.cx.run_until_parked();
        shown
    }

    fn active_pane(&mut self) -> Entity<Pane> {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.active_pane().clone())
    }

    fn center_panes(&mut self) -> Vec<Entity<Pane>> {
        self.cx
            .update(|_, cx| self.workspace.read(cx).center_panes())
    }

    fn chat_view_in(&mut self, pane: &Entity<Pane>) -> Option<Entity<ChatBufferView>> {
        pane.read_with(&self.cx, |pane, _| {
            pane.items()
                .find_map(|item| item.downcast::<ChatBufferView>())
        })
    }

    fn active_chat_view(&mut self, pane: &Entity<Pane>) -> Option<Entity<ChatBufferView>> {
        pane.read_with(&self.cx, |pane, _| {
            pane.active_item()
                .and_then(|item| item.downcast::<ChatBufferView>())
        })
    }

    /// The chat buffer named as the chat `chat_id` in the live registry.
    fn buffer_of(&mut self, chat_id: &str) -> Option<BufferId> {
        self.cx.update(|_, cx| {
            let name = crate::commands::chat_name(chat_id, cx);
            live::list(cx)
                .into_iter()
                .find(|row| row.kind == "chat" && row.name.as_ref() == name)
                .map(|row| row.id)
        })
    }

    /// The id of the prompts buffer, a file buffer named `prompts.txt`, when the registry has one.
    fn prompts_buffer(&mut self) -> Option<BufferId> {
        self.cx.update(|_, cx| {
            live::list(cx)
                .into_iter()
                .find(|row| row.kind == "file" && row.name.as_ref() == "prompts.txt")
                .map(|row| row.id)
        })
    }

    fn prompts_rows(&mut self) -> usize {
        self.cx.update(|_, cx| {
            live::list(cx)
                .into_iter()
                .filter(|row| row.kind == "file" && row.name.as_ref() == "prompts.txt")
                .count()
        })
    }

    /// The text buffer of the prompts editor a center window shows, when one does.
    fn prompts_text_buffer(&mut self) -> Option<Entity<language::Buffer>> {
        let panes = self.center_panes();
        panes.iter().find_map(|pane| {
            pane.read_with(&self.cx, |pane, cx| {
                pane.items().find_map(|item| {
                    item.act_as::<editor::Editor>(cx)
                        .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
                })
            })
        })
    }

    /// Dispatches the chat action `name` to the focused view.
    fn dispatch(&mut self, name: &str) {
        let action = self.cx.update(|_, cx| {
            cx.build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"))
        });
        self.cx
            .update(|window, cx| window.dispatch_action(action, cx));
        self.cx.run_until_parked();
    }

    fn chat_rows(&mut self) -> usize {
        self.cx.update(|_, cx| {
            live::list(cx)
                .into_iter()
                .filter(|row| row.kind == "chat")
                .count()
        })
    }

    /// The Chats list's row of the chat named `name`.
    fn list_row(&mut self, name: &str) -> Row {
        let list = self
            .workspace
            .read_with(&self.cx, |workspace, cx| {
                workspace::buffers::surface::<ChatListView>(workspace, cx)
            })
            .expect("the Chats list surface");
        let listing = list.read_with(&self.cx, |list, cx| list.listing(cx));
        listing
            .open
            .into_iter()
            .find(|row| row.title == name)
            .unwrap_or_else(|| panic!("the Chats list has no row {name}"))
    }

    fn row_says(&mut self, name: &str, text: &str) -> bool {
        self.list_row(name).lines.join("\n").contains(text)
    }

    fn state(&mut self, chat_id: &str) -> ChatState {
        self.runtime
            .read_with(&self.cx, |runtime, _| runtime.state(chat_id))
    }

    fn is_live(&mut self, chat_id: &str) -> bool {
        self.runtime
            .read_with(&self.cx, |runtime, _| runtime.live(chat_id).is_some())
    }

    fn prompt(&mut self) -> Option<String> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .active_modal::<ReadKeyView>(cx)
                .map(|view| view.read(cx).prompt_text().to_string())
        })
    }

    fn kill(&mut self, id: BufferId) -> gpui::Task<anyhow::Result<()>> {
        let workspace = self.workspace.clone();
        let kill = self
            .cx
            .update(|window, cx| live::kill_many(vec![id], &workspace, window, cx));
        self.cx.run_until_parked();
        kill
    }

    fn focus_chat(&mut self, view: &Entity<ChatBufferView>) {
        self.cx
            .update(|window, cx| window.focus(&view.focus_handle(cx), cx));
        self.cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_hidden_chat_still_updates_the_chats_list_on_bell_and_report(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let quiet = world.record("Quiet chat").await;
    let reporting = world.record("Reporting chat").await;
    let quiet = world.run(&quiet, false);
    let reporting = world.run(&reporting, true);
    for chat in [&quiet, &reporting] {
        assert!(world.reveal(&chat.record.id));
    }
    // Both buffers are hidden: their views close, the chats run on.
    let pane = world.active_pane();
    let views: Vec<Entity<ChatBufferView>> = pane.read_with(&world.cx, |pane, _| {
        pane.items()
            .filter_map(|item| item.downcast::<ChatBufferView>())
            .collect()
    });
    assert_eq!(views.len(), 2);
    for view in views {
        world.cx.update(|window, cx| live::hide(&view, window, cx));
    }
    world.cx.run_until_parked();
    assert!(world.chat_view_in(&pane).is_none(), "no chat is shown");
    assert_eq!(world.chat_rows(), 2);

    world.cx.update(|_, cx| {
        quiet
            .terminal
            .update(cx, |terminal, cx| terminal.write_output(b"Allow?\x07", cx))
    });
    world.cx.run_until_parked();
    assert_eq!(world.state(&quiet.record.id), ChatState::Waiting);
    assert!(world.row_says("Quiet chat", "state: waiting"));

    world.report(&reporting, Event::PromptSubmitted, 1_000);
    assert_eq!(world.state(&reporting.record.id), ChatState::Running);
    assert!(world.row_says("Reporting chat", "state: running"));
}

#[gpui::test]
async fn a_chat_deleted_elsewhere_drops_its_buffer_and_an_archived_one_says_so(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let doomed = world.record("Doomed chat").await;
    let kept = world.record("Kept chat").await;
    let _doomed_run = world.run(&doomed, false);
    let _kept_run = world.run(&kept, false);
    for record in [&doomed, &kept] {
        assert!(world.reveal(&record.id));
    }
    assert_eq!(world.chat_rows(), 2);

    // Archived elsewhere: the record is rewritten, the buffer stays and its name says so.
    let mut archived = kept.clone();
    archived.archived = true;
    write_record(&record_file(&world.scope, &kept.id), &archived).unwrap();
    let store = world.store.clone();
    let kept_id = kept.id.clone();
    wait_for(
        &mut world.cx,
        "the archived record in the index",
        HANG_GUARD,
        |cx| {
            store.read_with(cx, |store, _| {
                store
                    .find(&kept_id)
                    .and_then(|chat| chat.entry.record())
                    .is_some_and(|record| record.archived)
            })
        },
    )
    .await;
    world.cx.run_until_parked();
    let name = world.cx.update(|_, cx| {
        live::list(cx)
            .into_iter()
            .find(|row| row.kind == "chat" && row.name.contains("Kept chat"))
            .map(|row| row.name.to_string())
    });
    assert_eq!(name.as_deref(), Some("Kept chat (archived)"));

    // Deleted elsewhere: the record file goes, and the buffer goes with it, view and all.
    std::fs::remove_file(record_file(&world.scope, &doomed.id)).unwrap();
    let doomed_id = doomed.id.clone();
    wait_for(
        &mut world.cx,
        "the deleted record out of the index",
        HANG_GUARD,
        |cx| store.read_with(cx, |store, _| store.find(&doomed_id).is_none()),
    )
    .await;
    world.cx.run_until_parked();
    assert_eq!(
        world.chat_rows(),
        1,
        "only the archived chat's buffer is left"
    );
    let pane = world.active_pane();
    let left: Vec<String> = pane.read_with(&world.cx, |pane, cx| {
        pane.items()
            .filter_map(|item| item.downcast::<ChatBufferView>())
            .map(|view| view.read(cx).chat_id().to_string())
            .collect()
    });
    assert_eq!(
        left,
        vec![kept.id.clone()],
        "the deleted chat's view is closed"
    );
}

#[gpui::test]
async fn a_hidden_chats_bell_posts_one_inbox_item_per_wait(cx: &mut TestAppContext) {
    use crate::inbox_bridge::{CHAT_FIELD, InboxSink, KIND_WAITING};
    use bongos_inbox_model::format::Item;

    let mut world = setup(cx).await;
    let posted: Rc<RefCell<Vec<Item>>> = Rc::default();
    let sink = posted.clone();
    world.cx.update(|_, cx| {
        cx.set_global(InboxSink(Rc::new(move |item: &Item, _: &mut gpui::App| {
            sink.borrow_mut().push(item.clone())
        })))
    });
    let shown = world.record("Shown chat").await;
    let hidden = world.record("Hidden chat").await;
    let shown = world.run(&shown, false);
    let hidden = world.run(&hidden, false);
    for chat in [&shown, &hidden] {
        assert!(world.reveal(&chat.record.id));
    }
    let pane = world.active_pane();
    let hidden_view = pane
        .read_with(&world.cx, |pane, cx| {
            pane.items()
                .filter_map(|item| item.downcast::<ChatBufferView>())
                .find(|view| view.read(cx).chat_id() == hidden.record.id)
        })
        .expect("the hidden chat was shown first");
    world
        .cx
        .update(|window, cx| live::hide(&hidden_view, window, cx));
    world.cx.run_until_parked();

    let ring = |world: &mut World, chat: &FakeChat| {
        world.cx.update(|_, cx| {
            chat.terminal
                .update(cx, |terminal, cx| terminal.write_output(b"Allow?\x07", cx))
        });
        world.cx.run_until_parked();
    };

    // The shown chat's bell makes it waiting and posts nothing: its window says so.
    ring(&mut world, &shown);
    assert_eq!(world.state(&shown.record.id), ChatState::Waiting);
    assert!(posted.borrow().is_empty(), "a shown chat posts no item");

    // The hidden chat's bell posts one item naming the chat.
    ring(&mut world, &hidden);
    assert_eq!(world.state(&hidden.record.id), ChatState::Waiting);
    {
        let posted = posted.borrow();
        assert_eq!(posted.len(), 1, "one item for the hidden chat's bell");
        assert_eq!(posted[0].kind, KIND_WAITING);
        assert!(
            posted[0].summary.contains("Hidden chat"),
            "{}",
            posted[0].summary
        );
        assert!(
            posted[0]
                .extra
                .contains(&(CHAT_FIELD.to_string(), hidden.record.id.clone()))
        );
    }

    // Another bell while it still waits is the same wait.
    ring(&mut world, &hidden);
    assert_eq!(world.state(&hidden.record.id), ChatState::Waiting);
    assert_eq!(
        posted.borrow().len(),
        1,
        "a second bell posts no second item"
    );
}

#[gpui::test]
async fn ctrl_x_3_moves_the_chat_and_ctrl_x_0_keeps_its_session(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record("Moving chat").await;
    let chat = world.run(&record, false);
    assert!(world.reveal(&record.id));
    let first = world.active_pane();
    let view = world
        .active_chat_view(&first)
        .expect("the chat buffer is shown");
    world.focus_chat(&view);
    world.cx.update(|_, cx| {
        chat.terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"before the move\n", cx)
        })
    });

    // `C-x 3`: the one view moves to the new window.
    world.cx.dispatch_action(SplitWindowRight);
    world.cx.run_until_parked();
    let panes = world.center_panes();
    assert_eq!(panes.len(), 2);
    let moved = world
        .chat_view_in(&panes[1])
        .expect("the new window shows the chat");
    assert_eq!(moved.entity_id(), view.entity_id());
    assert!(
        world.chat_view_in(&panes[0]).is_none(),
        "a chat buffer is shown in one place"
    );

    // `C-x 0` in that window: the window goes, the chat runs on with its terminal.
    world.focus_chat(&moved);
    world.cx.dispatch_action(DeleteWindow);
    world.cx.run_until_parked();
    assert_eq!(world.center_panes().len(), 1);
    assert!(world.is_live(&record.id), "the chat still runs");
    assert_eq!(world.chat_rows(), 1, "the buffer is kept, hidden");
    world.cx.update(|_, cx| {
        chat.terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"while hidden\n", cx)
        })
    });

    assert!(world.reveal(&record.id));
    let pane = world.active_pane();
    let shown = world.chat_view_in(&pane).expect("the chat is shown again");
    let content = shown.read_with(&world.cx, |view, cx| {
        let terminal = view.terminal_view().unwrap().read(cx).terminal().clone();
        assert_eq!(terminal, chat.terminal, "the same terminal");
        terminal.read(cx).get_content()
    });
    assert!(content.contains("before the move") && content.contains("while hidden"));
}

#[gpui::test]
async fn killing_a_chat_mid_turn_asks_and_yes_closes_it_keeping_its_record(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let record = world.record("Busy chat").await;
    let chat = world.run(&record, true);
    world.report(&chat, Event::PromptSubmitted, 1_000);
    assert!(world.reveal(&record.id));
    let id = world.buffer_of(&record.id).expect("the chat buffer");
    let pane = world.active_pane();

    // No keeps it running.
    let kill = world.kill(id);
    assert_eq!(
        world.prompt(),
        Some(format!("{RUNNING_TURN_REASON}; kill buffer anyway? "))
    );
    world.cx.simulate_keystrokes("n");
    world.cx.run_until_parked();
    kill.await.unwrap();
    assert!(world.is_live(&record.id));
    assert!(world.active_chat_view(&pane).is_some());

    // Yes closes the chat; its record stays, so it is listed and resumes.
    let kill = world.kill(id);
    world.cx.simulate_keystrokes("y");
    world.cx.run_until_parked();
    kill.await.unwrap();
    world.cx.run_until_parked();
    assert!(!world.is_live(&record.id), "the chat is closed");
    assert_eq!(world.chat_rows(), 0, "the buffer is gone");
    assert!(world.active_chat_view(&pane).is_none());
    assert!(world.row_says("Busy chat", "state: closed"));
    let on_disk = read_record(&record_file(&world.scope, &record.id)).unwrap();
    assert!(!on_disk.archived);
    assert_eq!(on_disk.session_id, record.session_id, "resumable");

    // A resume (a new launch of the same record) shows in a new chat buffer.
    let resumed = world.run(&record, false);
    assert!(world.reveal(&record.id));
    let view = world
        .active_chat_view(&pane)
        .expect("the resumed chat is shown");
    let terminal = view.read_with(&world.cx, |view, cx| {
        view.terminal_view().unwrap().read(cx).terminal().clone()
    });
    assert_eq!(terminal, resumed.terminal);
}

#[gpui::test]
async fn a_report_during_a_kill_is_applied_before_the_close(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record("Late chat").await;
    let chat = world.run(&record, true);
    world.report(&chat, Event::PromptSubmitted, 1_000);
    assert!(world.reveal(&record.id));
    let id = world.buffer_of(&record.id).expect("the chat buffer");
    let kill = world.kill(id);
    assert!(world.prompt().is_some());

    // The turn ends while the question is open: the report lands, then yes closes.
    world.report(&chat, Event::TurnDone, 2_000);
    assert_eq!(world.state(&record.id), ChatState::Idle);
    world.cx.simulate_keystrokes("y");
    world.cx.run_until_parked();
    kill.await.unwrap();
    assert!(!world.is_live(&record.id));
    assert!(world.row_says("Late chat", "state: closed"));
}

#[gpui::test]
async fn a_failed_close_keeps_the_buffer_and_echoes_why(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record("Stuck chat").await;
    let chat = world.run(&record, true);
    // The turn is over, so the kill asks nothing.
    world.report(&chat, Event::TurnDone, 1_000);
    assert!(world.reveal(&record.id));
    let id = world.buffer_of(&record.id).expect("the chat buffer");
    world
        .cx
        .update(|_, cx| cx.set_global(FailClose("the runtime refused".to_string())));

    let kill = world.kill(id);
    assert_eq!(world.prompt(), None);
    kill.await.unwrap();
    world.cx.run_until_parked();

    assert!(world.is_live(&record.id), "the chat runs on");
    assert_eq!(world.chat_rows(), 1, "the buffer is kept");
    let expected = "Could not kill Stuck chat: the runtime refused".to_string();
    assert!(
        world.messages.borrow().contains(&expected),
        "{:?}",
        world.messages.borrow()
    );
}

#[gpui::test]
async fn ctrl_c_ctrl_c_in_a_chat_buffer_sends_the_interrupt(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let keymap = if cfg!(target_os = "macos") {
        "keymaps/macos/emacs.json"
    } else {
        "keymaps/linux/emacs.json"
    };
    world.cx.update(|_, cx| {
        let bindings = KeymapFile::load_asset_allow_partial_failure(keymap, cx).unwrap();
        cx.bind_keys(bindings);
    });
    let record = world.record("Interrupted chat").await;
    let chat = world.run(&record, false);
    assert!(world.reveal(&record.id));
    let pane = world.active_pane();
    let view = world
        .active_chat_view(&pane)
        .expect("the chat buffer is shown");
    world.focus_chat(&view);
    world.cx.update(|_, cx| {
        chat.terminal
            .update(cx, |terminal, _| terminal.take_input_log())
    });

    world.cx.simulate_keystrokes("ctrl-c ctrl-c");
    world.cx.run_until_parked();

    let input = world.cx.update(|_, cx| {
        chat.terminal
            .update(cx, |terminal, _| terminal.take_input_log())
    });
    assert_eq!(
        input,
        vec![b"\x03".to_vec()],
        "one interrupt reaches the CLI"
    );
    assert!(world.is_live(&record.id));
}

#[gpui::test]
async fn the_chat_kind_registers_nothing_without_chats(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let mode = world.cx.update(|_, cx| {
        cx.global::<ModeRegistry>()
            .get(&ModeName::new(CHAT_MODE))
            .cloned()
    });
    assert_eq!(mode.expect("chat-mode is registered").kind, ModeKind::Major);
    // Only the hidden Chats list surface is registered.
    let kinds: Vec<_> = world.cx.update(|_, cx| {
        live::list(cx)
            .into_iter()
            .map(|row| row.kind.to_string())
            .collect()
    });
    assert_eq!(kinds, vec!["surface".to_string()]);
    assert!(
        !world.reveal("no-such-chat"),
        "an unknown chat shows nothing"
    );
    assert_eq!(world.chat_rows(), 0);

    let record = world.record("First chat").await;
    world.run(&record, false);
    assert!(world.reveal(&record.id));
    let rows = world.cx.update(|_, cx| live::list(cx));
    let chats: Vec<_> = rows.iter().filter(|row| row.kind == "chat").collect();
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0].name.as_ref(), "First chat");
    assert_eq!(chats[0].mode.as_str(), CHAT_MODE);
    assert!(chats[0].live);
    let pane = world.active_pane();
    let view = world.active_chat_view(&pane).unwrap();
    let context = view.read_with(&world.cx, |view, cx| view.mode_line(cx));
    assert!(
        context.starts_with("First chat - claude - plan - "),
        "{context}"
    );
}

/// Shows the dual chat `name` and returns its record and the window of its chat buffer.
async fn show_dual_chat(world: &mut World, name: &str) -> (ChatRecord, Entity<ChatBufferView>) {
    let record = world.record_in_layout(name, Layout::Dual).await;
    world.run(&record, false);
    assert!(world.reveal(&record.id));
    let view = world
        .cx
        .update(|_, cx| world.workspace.read(cx).center_panes())
        .iter()
        .find_map(|pane| world.chat_view_in(pane))
        .expect("the chat buffer is shown");
    (record, view)
}

#[gpui::test]
async fn showing_a_dual_chat_gives_two_windows(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    show_dual_chat(&mut world, "Dual chat").await;
    assert_eq!(world.center_panes().len(), 2);
    assert_eq!(world.prompts_rows(), 1);
    assert!(
        world.prompts_text_buffer().is_some(),
        "the prompts file is shown"
    );
}

#[gpui::test]
async fn toggling_hides_the_prompts_window_and_keeps_the_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let (record, view) = show_dual_chat(&mut world, "Toggled chat").await;
    let prompts = world.prompts_buffer().expect("the prompts buffer");
    world.focus_chat(&view);
    world.dispatch("chat::TogglePromptEditor");
    assert_eq!(
        world.center_panes().len(),
        1,
        "the prompts window is hidden"
    );
    assert_eq!(world.prompts_buffer(), Some(prompts), "the buffer is kept");
    let path = record_file(&world.scope, &record.id);
    wait_for(&mut world.cx, "the layout on record", HANG_GUARD, |_| {
        read_record(&path).is_ok_and(|record| record.layout == Layout::ChatOnly)
    })
    .await;
}

#[gpui::test]
async fn toggling_back_reuses_the_prompts_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let (record, view) = show_dual_chat(&mut world, "Reused chat").await;
    let prompts = world.prompts_buffer().expect("the prompts buffer");
    let text = world.prompts_text_buffer().expect("the prompts text");
    world.focus_chat(&view);
    world.dispatch("chat::TogglePromptEditor");
    assert_eq!(world.center_panes().len(), 1);
    world.focus_chat(&view);
    world.dispatch("chat::TogglePromptEditor");
    assert_eq!(world.center_panes().len(), 2, "the prompts window is back");
    assert_eq!(world.prompts_buffer(), Some(prompts));
    assert_eq!(world.prompts_rows(), 1, "no second prompts buffer");
    assert_eq!(
        world.prompts_text_buffer(),
        Some(text),
        "the same buffer entity"
    );
    let path = record_file(&world.scope, &record.id);
    wait_for(&mut world.cx, "the layout on record", HANG_GUARD, |_| {
        read_record(&path).is_ok_and(|record| record.layout == Layout::Dual)
    })
    .await;
}

#[gpui::test]
async fn killing_the_prompts_buffer_leaves_the_chat(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let (record, _view) = show_dual_chat(&mut world, "Surviving chat").await;
    let prompts = world.prompts_buffer().expect("the prompts buffer");
    world.kill(prompts).await.unwrap();
    world.cx.run_until_parked();
    assert_eq!(world.prompts_rows(), 0, "the prompts buffer is gone");
    assert_eq!(world.chat_rows(), 1, "the chat buffer stays");
    let panes = world.center_panes();
    assert!(
        panes.iter().any(|pane| world.chat_view_in(pane).is_some()),
        "the chat window stays"
    );
    assert!(world.is_live(&record.id));
}

#[gpui::test]
async fn ctrl_x_0_on_the_chat_leaves_the_prompts_window(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let (_record, view) = show_dual_chat(&mut world, "Closing chat").await;
    world.focus_chat(&view);
    world.cx.dispatch_action(DeleteWindow);
    world.cx.run_until_parked();
    // The window goes and its tabs move to the sibling: the prompts window is the one left.
    let panes = world.center_panes();
    assert_eq!(panes.len(), 1, "one window is left");
    assert!(
        world.prompts_text_buffer().is_some(),
        "the prompts window stays"
    );
    assert_eq!(world.chat_rows(), 1, "the chat buffer is kept");
}

#[gpui::test]
async fn a_chat_only_chat_shows_one_window(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record_in_layout("Only chat", Layout::ChatOnly).await;
    world.run(&record, false);
    assert!(world.reveal(&record.id));
    assert_eq!(world.center_panes().len(), 1);
    assert_eq!(world.prompts_rows(), 0, "no prompts buffer is opened");
}

/// Selects the prompts window of the dual chat on show and returns its editor.
fn focus_prompts_editor(world: &mut World) -> Entity<editor::Editor> {
    let (pane, editor) = world
        .center_panes()
        .into_iter()
        .find_map(|pane| {
            let editor = pane.read_with(&world.cx, |pane, cx| {
                pane.active_item()?.act_as::<editor::Editor>(cx)
            })?;
            Some((pane, editor))
        })
        .expect("a window shows the prompts editor");
    world
        .cx
        .update(|window, cx| pane.update(cx, |pane, cx| pane.focus_active_item(window, cx)));
    world.cx.run_until_parked();
    editor
}

impl World {
    fn shown_chat(&mut self) -> Option<String> {
        self.workspace
            .read_with(&self.cx, |workspace, cx| crate::shown_chat(workspace, cx))
    }

    fn focused_prompts(&mut self) -> Option<(Entity<editor::Editor>, String)> {
        let workspace = self.workspace.clone();
        self.cx
            .update(|_, cx| crate::focused_prompts(workspace.read(cx), cx))
    }

    fn prompts_chat(&mut self, editor: &Entity<editor::Editor>) -> Option<String> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            crate::prompts_chat(workspace, editor, cx)
        })
    }
}

#[gpui::test]
async fn a_focused_prompts_buffer_sends_to_its_chat(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let (record, view) = show_dual_chat(&mut world, "Sending chat").await;
    world.focus_chat(&view);
    assert_eq!(
        world.focused_prompts(),
        None,
        "the chat buffer is not prompts"
    );
    let editor = focus_prompts_editor(&mut world);
    // `chat: send region` sends to the chat this names.
    let (found, chat_id) = world
        .focused_prompts()
        .expect("the prompts buffer is focused");
    assert_eq!(found, editor);
    assert_eq!(chat_id, record.id);
}

#[gpui::test]
async fn attach_names_the_chat_of_a_prompts_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let (record, _view) = show_dual_chat(&mut world, "Attached chat").await;
    let editor = focus_prompts_editor(&mut world);
    assert_eq!(
        world.prompts_chat(&editor).as_deref(),
        Some(record.id.as_str())
    );
    let other = world
        .cx
        .update(|window, cx| cx.new(|cx| editor::Editor::single_line(window, cx)));
    assert_eq!(
        world.prompts_chat(&other),
        None,
        "another editor names no chat"
    );
}

#[gpui::test]
async fn the_shown_chat_follows_chat_buffers_and_carries_its_task(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    assert_eq!(world.shown_chat(), None, "no chat is shown");
    let (record, view) = show_dual_chat(&mut world, "Proposing chat").await;
    // The chat buffer, then its prompts buffer, name the chat; the chat is on its task.
    world.focus_chat(&view);
    assert_eq!(world.shown_chat().as_deref(), Some(record.id.as_str()));
    focus_prompts_editor(&mut world);
    assert_eq!(world.shown_chat().as_deref(), Some(record.id.as_str()));
    let task = world.store.read_with(&world.cx, |store, _| {
        store.find(&record.id).and_then(|chat| chat.task_id.clone())
    });
    assert_eq!(task.as_deref(), Some("t1"));
}

#[gpui::test]
async fn the_shown_chat_is_the_most_recent_one_when_the_active_window_has_none(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let record = world.record("Elsewhere chat").await;
    world.run(&record, false);
    assert!(world.reveal(&record.id));
    let chat_pane = world.active_pane();
    // `C-x 3` copies nothing: the new window shows another buffer than the chat.
    let other = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.split_pane(
                chat_pane.clone(),
                workspace::SplitDirection::Right,
                window,
                cx,
            )
        });
    world.cx.run_until_parked();
    assert_ne!(world.active_pane(), chat_pane);
    assert_eq!(world.active_pane(), other);
    assert_eq!(world.shown_chat().as_deref(), Some(record.id.as_str()));
}

#[gpui::test]
async fn chat_resume_of_a_hidden_chat_shows_its_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record("Hidden chat").await;
    world.run(&record, false);
    assert!(world.reveal(&record.id));
    let pane = world.active_pane();
    let view = world.active_chat_view(&pane).expect("the chat is shown");
    world.cx.update(|window, cx| live::hide(&view, window, cx));
    world.cx.run_until_parked();
    assert!(world.chat_view_in(&pane).is_none(), "the chat is hidden");

    let id = record.id.clone();
    let opened = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            crate::open_chat(&id, workspace, window, cx)
        });
    opened.await.unwrap();
    world.cx.run_until_parked();
    let pane = world.active_pane();
    assert!(
        world.chat_view_in(&pane).is_some(),
        "its buffer is shown again"
    );
    assert_eq!(world.chat_rows(), 1, "no second chat buffer");
}

#[gpui::test]
async fn chat_focus_prompts_selects_the_prompts_window_of_a_chat_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let (record, view) = show_dual_chat(&mut world, "Focused chat").await;
    world.focus_chat(&view);
    assert_eq!(world.focused_prompts(), None);
    world.dispatch("chat::FocusPrompts");
    let (_, chat_id) = world
        .focused_prompts()
        .expect("the prompts window has focus");
    assert_eq!(chat_id, record.id);

    // A hidden prompts window is shown first, and the layout is recorded.
    world.focus_chat(&view);
    world.dispatch("chat::TogglePromptEditor");
    assert_eq!(world.center_panes().len(), 1);
    world.focus_chat(&view);
    world.dispatch("chat::FocusPrompts");
    assert_eq!(world.center_panes().len(), 2, "the prompts window is back");
    let (_, chat_id) = world
        .focused_prompts()
        .expect("the prompts window has focus");
    assert_eq!(chat_id, record.id);
}

#[gpui::test]
async fn chat_focus_terminal_shows_the_chat_buffer_of_the_shown_chat(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record("Terminal chat").await;
    world.run(&record, false);
    assert!(world.reveal(&record.id));
    let chat_pane = world.active_pane();
    // The new window shows another buffer; the shown chat is still the one of the other window.
    let other = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.split_pane(
                chat_pane.clone(),
                workspace::SplitDirection::Right,
                window,
                cx,
            )
        });
    world.cx.run_until_parked();
    assert_eq!(world.active_pane(), other);
    assert!(world.chat_view_in(&other).is_none());
    world.dispatch("chat::FocusTerminal");
    let pane = world.active_pane();
    let shown = world
        .chat_view_in(&pane)
        .expect("the chat buffer is shown in the active window");
    assert_eq!(
        shown.read_with(&world.cx, |view, _| view.chat_id().to_string()),
        record.id
    );
    assert_eq!(world.chat_rows(), 1, "no second chat buffer");
}

#[gpui::test]
async fn chat_focus_terminal_without_a_shown_chat_toasts(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    assert!(!crate::commands_tests::toast_shown(
        &world.workspace,
        &mut world.cx
    ));
    world.dispatch("chat::FocusTerminal");
    assert!(crate::commands_tests::toast_shown(
        &world.workspace,
        &mut world.cx
    ));
}

#[gpui::test]
async fn chat_focus_prompts_without_a_focused_task_toasts(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    assert!(!crate::commands_tests::toast_shown(
        &world.workspace,
        &mut world.cx
    ));
    world.dispatch("chat::FocusPrompts");
    assert!(crate::commands_tests::toast_shown(
        &world.workspace,
        &mut world.cx
    ));
}

#[gpui::test]
async fn a_dual_chat_shows_chat_only_while_the_prompt_pane_is_off(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.chats.get_or_insert_default().prompt_pane = Some(false);
            });
        });
    });
    let record = world.record_in_layout("Forced chat", Layout::Dual).await;
    world.run(&record, false);
    assert!(world.reveal(&record.id));
    assert_eq!(world.center_panes().len(), 1, "one window");
    assert_eq!(world.prompts_rows(), 0, "no prompts buffer is opened");
}

#[path = "list_surface_tests.rs"]
mod list_surface;

#[gpui::test]
async fn restored_hidden_chat_returns_hidden_and_ended_and_resumes(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world
        .cx
        .update(|_, cx| crate::buffer::register_restorer(cx));
    let record = world.record("Restored chat").await;
    // The last run left the chat's buffer hidden and saved it; the chat ended with that run.
    let project = world
        .workspace
        .read_with(&world.cx, |workspace, _| workspace.project().downgrade());
    let chat_id = record.id.clone();
    let (old_id, saved) = world.cx.update(|_, cx| {
        let old_id = crate::buffer::chat_buffer(&chat_id, Some(project), cx).unwrap();
        (old_id, bongos_buffers::restore::hidden_rows(cx))
    });
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].kind, "chat");
    assert!(world.cx.update(|_, cx| live::remove(old_id, cx)));
    let db = world
        .cx
        .update(|_, cx| bongos_buffers::restore::BuffersDb::global(cx));
    db.replace(saved).await.unwrap();

    let workspace = world.workspace.clone();
    let report = world
        .cx
        .update(|window, cx| bongos_buffers::restore::restore(&workspace, window, cx))
        .await;
    world.cx.run_until_parked();
    assert_eq!(report.restored.len(), 1, "{report:?}");
    let id = world
        .buffer_of(&record.id)
        .expect("the chat buffer is back");
    assert_eq!(report.restored, vec![id]);
    assert_eq!(world.chat_rows(), 1);
    let shown = world.cx.update(|_, cx| {
        live::list(cx)
            .into_iter()
            .find(|row| row.id == id)
            .map(|row| (row.shown_in.len(), row.live))
    });
    assert_eq!(shown, Some((0, false)), "hidden, with no process");
    assert!(!world.is_live(&record.id));
    assert_eq!(world.state(&record.id), ChatState::Closed, "ended");
    // The saved record of the restored buffer names the chat again.
    let resaved = world
        .cx
        .update(|_, cx| bongos_buffers::restore::hidden_rows(cx));
    assert_eq!(resaved.len(), 1);
    assert_eq!(resaved[0].kind, "chat");

    // A resume launches the record again and shows it in the restored buffer.
    let resumed = world.run(&record, false);
    assert!(world.reveal(&record.id));
    assert_eq!(world.chat_rows(), 1, "no second chat buffer");
    assert_eq!(world.buffer_of(&record.id), Some(id));
    let pane = world.active_pane();
    let view = world
        .active_chat_view(&pane)
        .expect("the resumed chat is shown");
    let terminal = view.read_with(&world.cx, |view, cx| {
        view.terminal_view().unwrap().read(cx).terminal().clone()
    });
    assert_eq!(terminal, resumed.terminal);
}

#[gpui::test]
async fn restoring_a_chat_the_store_has_no_record_of_registers_nothing(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record("Kept chat").await;
    let workspace = world.workspace.clone();

    let gone = world.cx.update(|window, cx| {
        crate::buffer::restore_chat(
            bongos_buffers_model::RestoreRecord::Chat {
                chat_id: "no-such-chat".into(),
            },
            &workspace,
            window,
            cx,
        )
    });
    assert!(gone.await.unwrap().is_none());
    assert_eq!(world.chat_rows(), 0);

    let kept = world.cx.update(|window, cx| {
        crate::buffer::restore_chat(
            bongos_buffers_model::RestoreRecord::Chat {
                chat_id: record.id.clone(),
            },
            &workspace,
            window,
            cx,
        )
    });
    assert!(kept.await.unwrap().is_some());
    assert_eq!(world.chat_rows(), 1);
}

#[test]
fn a_chat_state_maps_to_the_activity_of_its_row() {
    assert_eq!(activity_of(ChatState::Running), Activity::Running);
    assert_eq!(activity_of(ChatState::Waiting), Activity::Waiting);
    assert_eq!(activity_of(ChatState::Idle), Activity::Idle);
    assert_eq!(
        activity_of(ChatState::Exited { code: Some(1) }),
        Activity::Exited
    );
    assert_eq!(activity_of(ChatState::Closed), Activity::Exited);
}

#[gpui::test]
async fn a_chat_buffer_reports_its_location_and_each_state_change_once(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let record = world.record("Reporting chat").await;
    let chat = world.run(&record, true);
    assert!(world.reveal(&record.id));
    let id = world.buffer_of(&record.id).expect("the chat buffer");

    let updates = Rc::new(RefCell::new(0usize));
    let _subscription = world.cx.update(|_, cx| {
        let registry = LiveBuffers::global(cx).expect("the registry");
        let updates = updates.clone();
        cx.subscribe(&registry, move |_, event: &LiveBuffersEvent, _| {
            if *event == LiveBuffersEvent::Updated(id) {
                *updates.borrow_mut() += 1;
            }
        })
    });
    let row = |world: &mut World| world.cx.update(|_, cx| live::row(id, cx).expect("the row"));
    assert_eq!(
        row(&mut world).location,
        Location::Session("Reporting chat".to_string())
    );

    let before = row(&mut world).activity;
    assert_eq!(before, activity_of(world.state(&record.id)));
    world.report(&chat, Event::TurnDone, 1_000);
    assert_eq!(world.state(&record.id), ChatState::Idle);
    assert_eq!(row(&mut world).activity, Activity::Idle);
    assert_eq!(*updates.borrow(), usize::from(before != Activity::Idle));
    let seen = *updates.borrow();

    // The same state again changes nothing.
    world.report(&chat, Event::TurnDone, 1_100);
    assert_eq!(*updates.borrow(), seen);

    world.report(&chat, Event::PromptSubmitted, 2_000);
    assert_eq!(row(&mut world).activity, Activity::Running);
    assert_eq!(*updates.borrow(), seen + 1);
}

#[gpui::test]
async fn the_chats_list_draws_the_dot_of_each_open_chat(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let busy = world.record("Busy chat").await;
    let ended = world.record("Ended chat").await;
    let busy_run = world.run(&busy, true);
    let _ended_run = world.run(&ended, true);
    world.report(&busy_run, Event::PromptSubmitted, 1_000);
    assert_eq!(world.list_row("Busy chat").dot, Some(DotState::InProgress));

    world.runtime.update(&mut world.cx, |runtime, cx| {
        runtime.close(&ended.id, cx);
    });
    world.cx.run_until_parked();
    assert_eq!(world.state(&ended.id), ChatState::Closed);
    assert_eq!(world.list_row("Ended chat").dot, Some(DotState::Ring));
}
