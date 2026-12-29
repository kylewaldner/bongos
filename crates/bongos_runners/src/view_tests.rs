//! Tests of the runners buffer and `runners: show`, over fake lanes and a ledger, on a fixed clock.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use bongos_buffers_core::live::{self, LiveBuffers};
use bongos_emacs::actions::UniversalArgument;
use bongos_lanes::{CapUsage, DispatcherPhase, LaneStatus, LanesStatus};
use bongos_lanes_model::{
    DryRun, JobRecord, LaneId, LaneState, RunSubject, TaskId, WaitReason, Waiting,
};
use bongos_lanes_ui::{LanesSource, LanesView};
use bongos_project_repo::{ProjectRepositorySettings, StateEvent};
use bongos_runners_model::{RowKey, RunKey, RunState, SpanSlot};
use bongos_unattended_model::ledger::JobRow;
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_engine::GlobalWorkStore;
use bongos_work_engine::group_settings::TaskGroupsSettings;
use bongos_work_model::store::WorkTree;
use bongos_work_model::{ProjectFile, fixtures};
use chrono::{DateTime, Utc};
use editor::Editor;
use fs::FakeFs;
use futures::channel::mpsc;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, KeyBinding, Task,
    TestAppContext, VisualTestContext, WindowHandle,
};
use language::Point;
use multi_buffer::ToPoint as _;
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};

use crate::{
    Clock, OFF_MESSAGE, RunnersBuffers, RunnersModel, RunnersSource, RunnersView, Show,
    open_runners, runners_view_of, set_clock, set_source_resolver,
};

/// 2026-01-01 12:00:00 UTC, in Unix milliseconds.
pub(crate) const NOW: i64 = 1_767_268_800_000;
pub(crate) const MINUTE: i64 = 60_000;

pub(crate) fn rfc3339(ms: i64) -> String {
    DateTime::<Utc>::from_timestamp_millis(ms)
        .expect("a valid time")
        .to_rfc3339()
}

pub(crate) struct FakeLanes {
    pub(crate) status: RefCell<Result<LanesStatus, String>>,
    dry: DryRun,
    caps: Vec<CapUsage>,
    senders: RefCell<Vec<mpsc::UnboundedSender<StateEvent>>>,
    /// The source note of a project under shared authority; `None` is local authority.
    pub(crate) note: RefCell<Option<String>>,
}

impl LanesSource for FakeLanes {
    fn goal(&self, task: &TaskId, _: &gpui::App) -> Option<String> {
        Some(format!("Goal of {}", task.0))
    }

    fn changes(&self) -> Option<mpsc::UnboundedReceiver<StateEvent>> {
        let (sender, receiver) = mpsc::unbounded();
        self.senders.borrow_mut().push(sender);
        Some(receiver)
    }

    fn source_note(&self, _: u64, _: &gpui::App) -> Option<String> {
        self.note.borrow().clone()
    }

    fn hosted_caps(&self, _: &gpui::App) -> Vec<CapUsage> {
        self.caps.clone()
    }

    fn status(&self, _: &gpui::App) -> Result<LanesStatus> {
        self.status.borrow().clone().map_err(|error| anyhow!(error))
    }

    fn dry_run(&self, _: &gpui::App) -> Option<Task<Result<DryRun>>> {
        Some(Task::ready(Ok(self.dry.clone())))
    }
}

impl FakeLanes {
    /// Tells every reader that the lanes' state changed.
    fn changed(&self) {
        for sender in self.senders.borrow().iter() {
            sender
                .unbounded_send(StateEvent::Changed {
                    generation: 1,
                    task_ids: Vec::new(),
                    namespaces: Vec::new(),
                })
                .ok();
        }
    }
}

pub(crate) struct FakeRunners {
    pub(crate) lanes: Rc<FakeLanes>,
    pub(crate) jobs: RefCell<Vec<JobRow>>,
    pub(crate) repo: RefCell<Option<bongos_project_repo::ProjectRepo>>,
}

impl RunnersSource for FakeRunners {
    fn lanes(&self) -> &dyn LanesSource {
        &*self.lanes
    }

    fn local_jobs(&self, _: DateTime<Utc>, _: &gpui::App) -> Result<Vec<JobRow>> {
        Ok(self.jobs.borrow().clone())
    }

    fn run_status(&self, _: &str, _: &gpui::App) -> Option<bongos_workflow::RunStatus> {
        None
    }

    fn repo(&self) -> Option<bongos_project_repo::ProjectRepo> {
        self.repo.borrow().clone()
    }
}

pub(crate) fn lane(kind: &str, index: u32, state: LaneState, task: Option<&str>) -> LaneStatus {
    LaneStatus {
        id: LaneId::new(kind, index),
        state,
        reason: (state == LaneState::Waiting).then(|| WaitReason::Pool {
            name: "gpu".to_string(),
            detail: String::new(),
        }),
        task: task.map(TaskId::new),
        pause_requested: false,
        stop_requested: false,
        asked: None,
        job: None,
        jobs_done: 0,
        runs_on: None,
    }
}

pub(crate) fn job(run: &str, task: &str, started_ago: i64) -> JobRecord {
    JobRecord {
        run_id: run.to_string(),
        subject: RunSubject::Task(TaskId::new(task)),
        workflow: "implement step".to_string(),
        started: rfc3339(NOW - started_ago * MINUTE),
        definition_commit: None,
        extension: None,
    }
}

fn status(lanes: Vec<LaneStatus>) -> LanesStatus {
    LanesStatus {
        phase: Some(DispatcherPhase::Running),
        table_commit: None,
        table_wait: None,
        lanes,
    }
}

pub(crate) fn ledger_row(
    run: &str,
    lane: &str,
    task: &str,
    started_ago: i64,
    ended_ago: i64,
) -> JobRow {
    serde_json::from_value(serde_json::json!({
        "run": run,
        "lane": lane,
        "workflow": "implement step",
        "task": task,
        "subject": format!("task:{task}"),
        "started": rfc3339(NOW - started_ago * MINUTE),
        "ended": rfc3339(NOW - ended_ago * MINUTE),
        "outcome": "succeeded",
    }))
    .expect("a job row")
}

/// `kind-1` runs `task` (run `<kind>-run`), `kind-2` waits for a pool slot on `<task>-next`,
/// `kind-3` is idle; the ledger holds a finished earlier run of `task`. Two tasks are ready and
/// one waits; one hosted job of a cap of four is live.
pub(crate) fn fixture(kind: &str, task: &str) -> Rc<FakeRunners> {
    let mut running = lane(kind, 1, LaneState::Running, Some(task));
    running.job = Some(job(&format!("{kind}-run"), task, 10));
    let next = format!("{task}-next");
    let lanes = vec![
        running,
        lane(kind, 2, LaneState::Waiting, Some(&next)),
        lane(kind, 3, LaneState::Idle, None),
    ];
    Rc::new(FakeRunners {
        lanes: Rc::new(FakeLanes {
            status: RefCell::new(Ok(status(lanes))),
            dry: DryRun {
                per_lane: Vec::new(),
                waiting: vec![Waiting {
                    task: TaskId::new("later"),
                    reason: WaitReason::Held {
                        reason: "held".to_string(),
                    },
                }],
                ready: 2,
                critical_path: 0,
                parallel: 0,
                work_ahead: Vec::new(),
            },
            caps: vec![CapUsage {
                name: "total".to_string(),
                live: 1,
                cap: 4,
            }],
            senders: RefCell::new(Vec::new()),
            note: RefCell::new(None),
        }),
        jobs: RefCell::new(vec![ledger_row(
            &format!("{kind}-old"),
            &format!("{kind}-1"),
            task,
            40,
            30,
        )]),
        repo: RefCell::new(None),
    })
}

fn empty_fixture() -> Rc<FakeRunners> {
    Rc::new(FakeRunners {
        lanes: Rc::new(FakeLanes {
            status: RefCell::new(Ok(status(Vec::new()))),
            dry: DryRun {
                per_lane: Vec::new(),
                waiting: Vec::new(),
                ready: 0,
                critical_path: 0,
                parallel: 0,
                work_ahead: Vec::new(),
            },
            caps: Vec::new(),
            senders: RefCell::new(Vec::new()),
            note: RefCell::new(None),
        }),
        jobs: RefCell::new(Vec::new()),
        repo: RefCell::new(None),
    })
}

type Sources = Rc<RefCell<HashMap<String, Rc<FakeRunners>>>>;

pub(crate) struct World {
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) cx: VisualTestContext,
    pub(crate) messages: Rc<RefCell<Vec<String>>>,
    pub(crate) sources: Sources,
    pub(crate) store: Entity<WorkStore>,
}

pub(crate) async fn setup(enabled: bool, cx: &mut TestAppContext) -> World {
    let sources: Sources = Rc::default();
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_isearch::init(cx);
        bongos_buffers_core::init(cx);
        WorkSettings::register(cx);
        ProjectRepositorySettings::register(cx);
        TaskGroupsSettings::register(cx);
        crate::init(cx);
        cx.bind_keys([
            KeyBinding::new("ctrl-u", UniversalArgument, Some("Editor")),
            KeyBinding::new("f9", Show, None),
        ]);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.runners.get_or_insert_default().enabled = Some(enabled);
                content.work.get_or_insert_default().enabled = Some(false);
            });
        });
        // After the settings, so the palette starts from them (the default is on).
        crate::init_palette(cx);
        set_clock(
            |cx| Clock::with_base(NOW, Some(0), cx.background_executor().clone()),
            cx,
        );
        let resolving = sources.clone();
        set_source_resolver(
            move |slug, _| {
                resolving
                    .borrow()
                    .get(slug)
                    .cloned()
                    .map(|source| source as Rc<dyn RunnersSource>)
            },
            cx,
        );
        app_state
    });
    let store = cx.new(|cx| {
        WorkStore::new(
            FakeFs::new(cx.background_executor().clone()),
            WorkDirs::for_test("/w"),
            cx,
        )
    });
    cx.update(|cx| cx.set_global(GlobalWorkStore(store.clone())));
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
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
    World {
        workspace,
        cx,
        messages,
        sources,
        store,
    }
}

impl World {
    pub(crate) fn add(&self, slug: &str, source: Rc<FakeRunners>) {
        self.sources.borrow_mut().insert(slug.to_string(), source);
    }

    pub(crate) fn publish(&mut self, slugs: &[&str]) {
        let projects = slugs
            .iter()
            .map(|slug| {
                let mut project = fixtures::project(slug, Vec::new());
                project.file = Some(ProjectFile::new(slug.to_string()));
                project
            })
            .collect();
        let tree = Arc::new(WorkTree {
            root: "/w".into(),
            projects,
            ..Default::default()
        });
        let store = self.store.clone();
        self.cx
            .update(|_, cx| store.update(cx, |store, cx| store.publish_for_test(tree, cx)));
        self.cx.run_until_parked();
    }

    pub(crate) fn active_view(&mut self) -> Option<Entity<RunnersView>> {
        let workspace = self.workspace.clone();
        self.cx.update(|_, cx| {
            let item = workspace.read(cx).active_item(cx)?;
            runners_view_of(&*item, cx)
        })
    }

    /// Shows the runners buffer of `slug` and returns its view, focused.
    pub(crate) fn open(&mut self, slug: &str) -> Entity<RunnersView> {
        let workspace = self.workspace.clone();
        self.cx
            .update(|window, cx| open_runners(slug, &workspace, window, cx));
        self.cx.run_until_parked();
        let view = self.active_view().expect("a runners view is active");
        self.focus(&view);
        view
    }

    pub(crate) fn focus(&mut self, view: &Entity<RunnersView>) {
        let view = view.clone();
        self.cx
            .update(|window, cx| window.focus(&view.focus_handle(cx), cx));
        self.cx.run_until_parked();
    }

    pub(crate) fn run(&mut self, action: impl gpui::Action) {
        self.cx.dispatch_action(action);
        self.cx.run_until_parked();
    }

    pub(crate) fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    pub(crate) fn text(&mut self, view: &Entity<RunnersView>) -> String {
        self.cx.update(|_, cx| view.read(cx).text(cx))
    }

    pub(crate) fn model(&mut self, view: &Entity<RunnersView>) -> Entity<RunnersModel> {
        self.cx.update(|_, cx| view.read(cx).model().clone())
    }

    pub(crate) fn editor(&mut self, view: &Entity<RunnersView>) -> Entity<Editor> {
        self.cx.update(|_, cx| view.read(cx).editor().clone())
    }

    /// Every selection as `tail..head`.
    pub(crate) fn selections(&mut self, view: &Entity<RunnersView>) -> Vec<(Point, Point)> {
        let editor = self.editor(view);
        editor.update(&mut self.cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor
                .selections
                .all::<Point>(&snapshot)
                .iter()
                .map(|selection| (selection.tail(), selection.head()))
                .collect()
        })
    }

    pub(crate) fn put_cursor(&mut self, view: &Entity<RunnersView>, at: Point) {
        let editor = self.editor(view);
        editor.update_in(&mut self.cx, |editor, window, cx| {
            editor.change_selections(Default::default(), window, cx, |s| {
                s.select_ranges([at..at])
            })
        });
        self.cx.run_until_parked();
    }

    pub(crate) fn line_of(&mut self, view: &Entity<RunnersView>, key: &RowKey) -> Option<usize> {
        let model = self.model(view);
        self.cx.update(|_, cx| {
            model
                .read(cx)
                .page()
                .keys
                .iter()
                .position(|other| other.as_ref() == Some(key))
        })
    }

    pub(crate) fn key_at(&mut self, view: &Entity<RunnersView>, line: usize) -> Option<RowKey> {
        let model = self.model(view);
        self.cx
            .update(|_, cx| model.read(cx).page().keys.get(line).cloned().flatten())
    }

    pub(crate) fn buffer_rows(&mut self, slug: &str) -> usize {
        let name = crate::buffer_name(slug);
        self.cx.update(|_, cx| {
            live::list(cx)
                .into_iter()
                .filter(|row| row.name == name)
                .count()
        })
    }

    pub(crate) fn picker_open(&mut self) -> bool {
        let workspace = self.workspace.clone();
        self.cx.update(|_, cx| {
            workspace
                .read(cx)
                .active_modal::<bongos_minibuffer::SessionView>(cx)
                .is_some()
        })
    }
}

pub(crate) fn running_key(kind: &str, task: &str) -> RowKey {
    RowKey::run(task, RunKey::Local(format!("{kind}-run")))
}

#[gpui::test]
async fn a_second_show_selects_the_same_buffer(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    let first = world.open("alpha");
    // `runners: show` from the runners view acts on its project.
    world.run(Show);
    let second = world.active_view().expect("a runners view is active");
    assert_eq!(first.entity_id(), second.entity_id());
    assert_eq!(world.buffer_rows("alpha"), 1);
    assert_eq!(world.cx.update(|_, cx| RunnersBuffers::len(cx)), 1);
    assert!(!world.picker_open());
}

#[gpui::test]
async fn two_projects_get_two_buffers_with_only_their_own_runs(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    world.add("beta", fixture("check", "billing"));
    let alpha = world.open("alpha");
    let beta = world.open("beta");
    assert_ne!(alpha.entity_id(), beta.entity_id());
    let alpha_text = world.text(&alpha);
    let beta_text = world.text(&beta);
    assert!(alpha_text.starts_with("alpha"), "{alpha_text}");
    assert!(beta_text.starts_with("beta"), "{beta_text}");
    for part in ["usage", "build-1"] {
        assert!(alpha_text.contains(part), "{alpha_text}");
        assert!(!beta_text.contains(part), "{beta_text}");
    }
    for part in ["billing", "check-1"] {
        assert!(beta_text.contains(part), "{beta_text}");
        assert!(!alpha_text.contains(part), "{alpha_text}");
    }
    assert!(
        world
            .line_of(&alpha, &running_key("build", "usage"))
            .is_some()
    );
    assert!(
        world
            .line_of(&alpha, &running_key("check", "billing"))
            .is_none()
    );
    assert_eq!(world.cx.update(|_, cx| RunnersBuffers::len(cx)), 2);
}

#[gpui::test]
async fn a_prefix_argument_asks_with_the_projects_picker(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.publish(&["alpha", "beta"]);
    world.add("alpha", fixture("build", "usage"));
    world.open("alpha");
    world.keys("ctrl-u f9");
    assert!(world.picker_open(), "C-u asks which project");
}

#[gpui::test]
async fn kill_then_show_rebuilds_the_same_text_and_drops_the_model(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    let before = world.text(&view);
    let model = world.model(&view).downgrade();
    let (id, _) = world
        .cx
        .update(|_, cx| RunnersBuffers::get("alpha", cx))
        .expect("the buffer is live");
    let kind = world
        .cx
        .update(|_, cx| LiveBuffers::global(cx).and_then(|registry| registry.read(cx).kind(id)))
        .expect("the buffer has a kind");
    world.cx.update(|window, cx| kind.kill(window, cx).detach());
    assert!(world.cx.update(|_, cx| live::remove(id, cx)));
    let pane = world
        .cx
        .update(|_, cx| world.workspace.read(cx).active_pane().clone());
    let workspace = world.workspace.clone();
    world.cx.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            pane.close_all_items(&workspace::CloseAllItems::default(), window, cx)
                .detach()
        })
    });
    drop(view);
    drop(kind);
    drop(workspace);
    world.cx.run_until_parked();
    assert_eq!(world.cx.update(|_, cx| RunnersBuffers::len(cx)), 0);
    assert!(
        model.upgrade().is_none(),
        "the killed buffer's model is gone"
    );
    let view = world.open("alpha");
    assert_eq!(world.text(&view), before);
    let (new_id, _) = world
        .cx
        .update(|_, cx| RunnersBuffers::get("alpha", cx))
        .expect("the buffer is live again");
    assert_ne!(id, new_id);
}

#[gpui::test]
async fn a_stale_entry_whose_buffer_is_gone_is_replaced(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    world.open("alpha");
    let (id, _) = world
        .cx
        .update(|_, cx| RunnersBuffers::get("alpha", cx))
        .expect("the buffer is live");
    // The buffer goes without a kill: the map still names it.
    assert!(world.cx.update(|_, cx| live::remove(id, cx)));
    assert!(
        world
            .cx
            .update(|_, cx| RunnersBuffers::get("alpha", cx))
            .is_none()
    );
    world.open("alpha");
    let (new_id, _) = world
        .cx
        .update(|_, cx| RunnersBuffers::get("alpha", cx))
        .expect("a new buffer is live");
    assert_ne!(id, new_id);
    assert_eq!(world.cx.update(|_, cx| RunnersBuffers::len(cx)), 1);
}

#[gpui::test]
async fn the_buffer_is_read_only_and_motion_and_copy_work(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    let before = world.text(&view);
    world.cx.simulate_input("xyz");
    world.cx.run_until_parked();
    assert_eq!(world.text(&view), before, "typing changes nothing");
    world.put_cursor(&view, Point::new(2, 3));
    world.run(editor::actions::MoveToBeginning);
    assert_eq!(
        world.selections(&view),
        [(Point::new(0, 0), Point::new(0, 0))]
    );
    let first = before.lines().next().expect("a header line").to_string();
    let editor = world.editor(&view);
    editor.update_in(&mut world.cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |s| {
            s.select_ranges([Point::new(0, 0)..Point::new(0, first.len() as u32)])
        })
    });
    world.run(editor::actions::Copy);
    let copied = world
        .cx
        .update(|_, cx| cx.read_from_clipboard().and_then(|item| item.text()));
    assert_eq!(copied.as_deref(), Some(first.as_str()));
}

#[gpui::test]
async fn isearch_finds_text_in_the_buffer(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    let text = world.text(&view);
    world.run(bongos_isearch::actions::Forward);
    let workspace = world.workspace.clone();
    let open = world.cx.update(|_, cx| {
        let workspace = workspace.read(cx);
        workspace
            .active_modal::<bongos_minibuffer::SessionView>(cx)
            .is_some()
            || workspace.modal_layer().read(cx).bottom_modal().is_some()
    });
    assert!(open, "the isearch session is open");
    for character in "build-1".chars() {
        world.cx.simulate_input(&character.to_string());
        world.cx.run_until_parked();
    }
    let at = text.find("build-1").expect("the lane is drawn");
    let line = text[..at].matches('\n').count() as u32;
    let (_, head) = world.selections(&view)[0];
    assert_eq!(head.row, line, "point is on the match: {text}");
}

#[gpui::test]
async fn the_header_figures_equal_the_lanes_views(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let source = fixture("build", "usage");
    world.add("alpha", source.clone());
    let view = world.open("alpha");
    let lanes: Rc<dyn LanesSource> = source.lanes.clone();
    let lanes_view = world
        .cx
        .update(|_, cx| cx.new(|cx| LanesView::new(lanes, cx)));
    world.cx.run_until_parked();
    let (lanes_header, lanes_caps) = world.cx.update(|_, cx| {
        let rows = lanes_view.read(cx).rows().expect("the lanes are read");
        (rows.header.clone(), rows.caps_line.clone())
    });
    let model = world.model(&view);
    let header = world.cx.update(|_, cx| model.read(cx).header().clone());
    assert_eq!(
        lanes_header,
        format!(
            "{} of {} lanes busy, {} tasks ready, {} waiting",
            header.local_busy, header.local_total, header.ready, header.waiting
        )
    );
    assert_eq!(lanes_header, "1 of 3 lanes busy, 2 tasks ready, 1 waiting");
    assert_eq!(header.caps_line, lanes_caps);
    assert!(lanes_caps.is_some());
    let text = world.text(&view);
    assert!(text.contains("local 1/3 busy"), "{text}");
    assert!(text.contains("ready 2"), "{text}");
    assert!(text.contains("waiting 1"), "{text}");
}

#[gpui::test]
async fn a_local_state_change_redraws_with_point_on_the_same_row(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let source = fixture("build", "usage");
    world.add("alpha", source.clone());
    let view = world.open("alpha");
    let key = running_key("build", "usage");
    let line = world
        .line_of(&view, &key)
        .expect("the running row is drawn");
    world.put_cursor(&view, Point::new(line as u32, 3));
    // The mark is on the same row, two columns in.
    let editor = world.editor(&view);
    world.cx.update(|_, cx| {
        let anchor = editor
            .read(cx)
            .buffer()
            .read(cx)
            .snapshot(cx)
            .anchor_before(Point::new(line as u32, 2));
        assert!(bongos_emacs::mark::set_mark(&editor, anchor, cx));
    });
    let model = world.model(&view);
    let redraws = world.cx.update(|_, cx| model.read(cx).redraws());
    // A new live run on another task, started earlier, is drawn above the running row.
    {
        let mut status = source.lanes.status.borrow_mut();
        let status = status.as_mut().expect("the status reads");
        let mut earlier = lane("build", 4, LaneState::Running, Some("aardvark"));
        earlier.job = Some(job("build-early", "aardvark", 50));
        status.lanes.push(earlier);
    }
    source.lanes.changed();
    world.cx.run_until_parked();
    assert!(world.cx.update(|_, cx| model.read(cx).redraws()) > redraws);
    let text = world.text(&view);
    assert!(text.contains("aardvark"), "{text}");
    let moved = world
        .line_of(&view, &key)
        .expect("the running row is drawn");
    assert!(moved > line, "the row moved down: {text}");
    let (tail, head) = world.selections(&view)[0];
    assert_eq!(tail, head);
    assert_eq!(world.key_at(&view, head.row as usize), Some(key.clone()));
    assert_eq!(head.column, 3);
    let mark = world
        .cx
        .update(|_, cx| {
            let anchor = bongos_emacs::mark::mark_for(&editor, cx)?;
            let snapshot = editor.read(cx).buffer().read(cx).snapshot(cx);
            Some(anchor.to_point(&snapshot))
        })
        .expect("the mark is kept");
    assert_eq!(mark, Point::new(moved as u32, 2));
}

#[gpui::test]
async fn an_empty_project_shows_the_header_and_no_runs(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", empty_fixture());
    let view = world.open("alpha");
    let text = world.text(&view);
    assert!(text.starts_with("alpha"), "{text}");
    assert!(text.contains("local 0/0 busy"), "{text}");
    assert_eq!(text.lines().last(), Some("no runs in the window"));
}

#[gpui::test]
async fn a_failed_store_read_shows_its_error_and_keeps_the_last_page(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let source = fixture("build", "usage");
    world.add("alpha", source.clone());
    let view = world.open("alpha");
    let key = running_key("build", "usage");
    assert!(world.line_of(&view, &key).is_some());
    *source.lanes.status.borrow_mut() = Err("the state store is locked".to_string());
    source.lanes.changed();
    world.cx.run_until_parked();
    let text = world.text(&view);
    let error = text
        .lines()
        .position(|line| line == "the state store is locked")
        .expect("the error has its own header line");
    let first_row = world
        .cx
        .update(|_, cx| {
            view.read(cx)
                .model()
                .read(cx)
                .page()
                .keys
                .iter()
                .position(Option::is_some)
        })
        .expect("rows are drawn");
    assert!(error < first_row, "the error is on the header: {text}");
    assert!(world.line_of(&view, &key).is_some(), "the last rows stay");
}

#[gpui::test]
async fn states_are_highlighted_by_slot(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    world.add("alpha", fixture("build", "usage"));
    let view = world.open("alpha");
    let running = world.cx.update(|_, cx| {
        view.read(cx)
            .highlighted(SpanSlot::State(RunState::Running), cx)
    });
    assert!(!running.is_empty());
    assert!(
        running
            .iter()
            .any(|text| text.contains('=') || text.contains("run"))
    );
}

#[gpui::test]
async fn a_project_not_open_here_is_refused(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let workspace = world.workspace.clone();
    world
        .cx
        .update(|window, cx| open_runners("gamma", &workspace, window, cx));
    world.cx.run_until_parked();
    assert_eq!(
        *world.messages.borrow(),
        ["project gamma is not open here".to_string()]
    );
    assert!(world.active_view().is_none());
    assert_eq!(world.cx.update(|_, cx| RunnersBuffers::len(cx)), 0);
}

#[gpui::test]
async fn while_off_the_commands_are_hidden_and_refuse(cx: &mut TestAppContext) {
    let mut world = setup(false, cx).await;
    world.add("alpha", fixture("build", "usage"));
    let hidden = world.cx.update(|_, cx| {
        command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .is_some_and(|filter| filter.is_hidden(&Show))
    });
    assert!(hidden, "runners: show is hidden from M-x");
    world.run(Show);
    assert_eq!(*world.messages.borrow(), [OFF_MESSAGE.to_string()]);
    assert!(world.active_view().is_none());
    world.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.runners.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    world.cx.run_until_parked();
    let shown = world.cx.update(|_, cx| {
        command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .is_some_and(|filter| !filter.is_hidden(&Show))
    });
    assert!(shown);
}
