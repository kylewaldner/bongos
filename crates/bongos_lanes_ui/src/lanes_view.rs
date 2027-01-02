//! The Lanes view: the lanes of the project as a workspace item (key context `LanesView`). It
//! renders [`lanes_view_rows`]: the header ("3 of 5 lanes busy, 4 tasks ready, 6 waiting"), a row
//! per lane with the reason it is not working, and what needs a person. Sections other features
//! register ([`LanesViewSections`]) render below; each has its own [`FocusHandle`] and key
//! context, and the view's point (`n` and `p`, or a click) moves focus into the section that holds
//! the row, so the section's key bindings apply while its row is current, and back to the
//! view's own handle on a lane row.
//!
//! The rows read only the store's run state and records ([`LanesSource`]), so a window that is a
//! client of an engine host shows the lanes before any event arrives.

use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_lanes_model::{DryRun, LaneId, TaskId, explain};
use bongos_project_repo::{ProjectRepo, StateEvent};
use bongos_work_model::groups::GroupRecord;
use chrono::{DateTime, Utc};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, Global, InteractiveElement as _,
    IntoElement, ParentElement as _, Render, SharedString, Stateful,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, WeakEntity, Window, div,
};
use settings::Settings as _;
use ui::{
    Color, ContextMenu, Icon, IconName, Label, LabelCommon as _, LabelSize, prelude::*,
    right_click_menu, v_flex,
};
use util::ResultExt as _;
use workspace::Workspace;
use workspace::item::{Item, ItemEvent};

use bongos_lanes::LanesSettings;
use bongos_lanes::read_modes::{load, read_pick_state};
use bongos_lanes::{LanesStatus, status_from_read};
use bongos_lanes::{LanesViewRows, RowFacts, lanes_view_rows_with, time_in_job};
use bongos_lanes::{WaitTextFn, WaitTextFormatters};

/// One feature's section of the Lanes view (pools, queues).
pub trait LanesViewSection {
    /// The key context of the section; its bindings apply while the point is on its rows.
    fn key_context(&self) -> &'static str;
    /// The heading of the section.
    fn title(&self) -> String;
    /// The rows of the section.
    fn rows(&self, cx: &App) -> Vec<String>;
    /// Whether the section is drawn at all, title included; a section whose feature is off says
    /// `false` and has no rows.
    fn shown(&self, _cx: &App) -> bool {
        true
    }
    /// Lets the section attach its action handlers to its element.
    fn decorate(&self, element: Stateful<gpui::Div>) -> Stateful<gpui::Div> {
        element
    }
    /// What `enter` does on row `row` of the section; `None` does nothing.
    fn enter(&self, _row: usize, _cx: &App) -> Option<SectionCommand> {
        None
    }
    /// The view's point moved to row `row` of this section, or left it (`None`), so a handler
    /// attached in [`Self::decorate`] knows which row it acts on.
    fn point_at(&self, _row: Option<usize>) {}
    /// The key of the wait-graph item row `row` stands for, which `wait: explain` explains.
    fn explain_item(&self, _row: usize) -> Option<String> {
        None
    }
}

/// What a key on a section's row asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SectionCommand {
    /// Shows the run `.0`, as `enter` does on a lane.
    OpenRun(String),
    /// Runs the registered handler of the action named `action` on `subject` (see
    /// [`SectionActions`]).
    Action { action: String, subject: String },
}

type SectionHandler = Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// The handlers of the actions sections ask for by name (`queue: show`, `trigger: show`,
/// `pool: release`), registered by the feature that owns the action.
#[derive(Default, Clone)]
pub struct SectionActions {
    handlers: std::collections::BTreeMap<String, SectionHandler>,
}

impl Global for SectionActions {}

impl SectionActions {
    /// Registers `handler` for `action`; a later registration replaces it.
    pub fn register(
        action: &str,
        handler: impl Fn(&str, &mut Window, &mut App) + 'static,
        cx: &mut App,
    ) {
        cx.default_global::<Self>()
            .handlers
            .insert(action.to_string(), Rc::new(handler));
    }

    /// Runs the handler of `action` on `subject`. False when none is registered.
    pub fn run(action: &str, subject: &str, window: &mut Window, cx: &mut App) -> bool {
        let handler = cx
            .try_global::<Self>()
            .and_then(|actions| actions.handlers.get(action).cloned());
        match handler {
            Some(handler) => {
                handler(subject, window, cx);
                true
            }
            None => false,
        }
    }
}

/// Set whenever a registered section has new facts to show; open views read again.
#[derive(Default)]
struct SectionsChanged(u64);

impl Global for SectionsChanged {}

/// The registered sections of the Lanes view, in the order they were registered.
#[derive(Default, Clone)]
pub struct LanesViewSections {
    sections: Vec<Arc<dyn LanesViewSection>>,
}

impl Global for LanesViewSections {}

impl LanesViewSections {
    /// Registers `section`; views opened afterwards show it.
    pub fn register(section: Arc<dyn LanesViewSection>, cx: &mut App) {
        cx.default_global::<Self>().sections.push(section);
    }

    /// Tells the open views that a section has new facts (read in the background): they read the
    /// sections again.
    pub fn changed(cx: &mut App) {
        cx.default_global::<SectionsChanged>().0 += 1;
    }

    /// Registers the formatter of the text of a lane's wait (see [`WaitTextFormatters`]).
    pub fn wait_text(formatter: WaitTextFn, cx: &mut App) {
        WaitTextFormatters::register(formatter, cx);
    }

    /// Every registered section.
    pub fn sections(cx: &App) -> Vec<Arc<dyn LanesViewSection>> {
        cx.try_global::<Self>()
            .map(|sections| sections.sections.clone())
            .unwrap_or_default()
    }
}

/// The actions of the Lanes view on the row at point. The keys (`enter`, `p`, `c`, `S`, `o`, `d`,
/// `g`, `t`) are bound to them separately; each acts on the row the point is on.
pub mod lanes_view {
    use gpui::actions;

    actions!(
        lanes_view,
        [
            /// Opens the task of the row at point.
            OpenTask,
            /// Pauses the lane at point after its current job.
            PauseLane,
            /// Continues (resumes) the lane at point.
            ContinueLane,
            /// Stops the lane at point at its next job boundary.
            StopLane,
            /// Opens the run of the lane at point.
            OpenRun,
            /// Shows what each lane would take now.
            DryRun,
            /// Reads the lanes again.
            Refresh,
        ]
    );
}

/// What a key of the Lanes view asks for, on the row at point. The view emits it; the workspace
/// carries it out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LanesViewCommand {
    OpenTask(TaskId),
    OpenRun(String),
    /// What a key asked on a row of a registered section.
    Section(SectionCommand),
    Pause(LaneId),
    Continue(LaneId),
    Stop(LaneId),
    DryRun,
}

/// Where the view reads the lanes from.
pub trait LanesSource {
    /// The goal (name) of a task, for the lane rows.
    fn goal(&self, _task: &TaskId, _cx: &App) -> Option<String> {
        None
    }
    /// The run record of branch group `group`, to name the group job a lane runs.
    fn group_record(&self, _group: &TaskId, _cx: &App) -> Option<GroupRecord> {
        None
    }
    /// The lifecycle of a run (`running`, `halted`, ...), for the lane rows.
    fn run_lifecycle(&self, _run: &str, _cx: &App) -> Option<String> {
        None
    }
    /// The line of an area-order exemption, for the lane rows.
    fn exemption_text(&self, _exemption: &bongos_lanes_model::AreaExemption, _cx: &App) -> String {
        String::new()
    }
    /// What the wait graph says of a task, appended to its lane's wait. `None` for a source with
    /// no graph, with the graph off, or for a task the graph does not know.
    fn arrival(&self, _task: &TaskId, _cx: &App) -> Option<bongos_work::ItemArrival> {
        None
    }
    /// A stream that yields whenever the lanes' state changed, so the view reads again. `None`
    /// for a source that cannot tell.
    fn changes(&self) -> Option<mpsc::UnboundedReceiver<StateEvent>> {
        None
    }
    /// Where the rows come from and how old they are, as of `now` (unix seconds): `Some` only
    /// under a remote authority, `None` under local authority, which adds nothing to the view.
    fn source_note(&self, _now: u64, _cx: &App) -> Option<String> {
        None
    }
    /// The live hosted jobs per cap, for the header's caps line.
    fn hosted_caps(&self, _cx: &App) -> Vec<bongos_lanes::CapUsage> {
        Vec::new()
    }
    /// The halted tasks as last read, for the halted rows.
    fn hosted_halted(&self, _cx: &App) -> Vec<bongos_lanes::HaltedRow> {
        Vec::new()
    }
    /// The tasks' remote records as last read and where they were read, for the hosted rows' run
    /// links and age.
    fn hosted_held(
        &self,
        _cx: &App,
    ) -> (
        Vec<(String, bongos_lanes::remote_claims::TaskClaim)>,
        bongos_project_repo_model::authority::Provenance,
    ) {
        (
            Vec::new(),
            bongos_project_repo_model::authority::Provenance::Live,
        )
    }
    /// The leaves worked ahead of their parents, for the lane rows' marker and the header counts.
    fn work_ahead(&self, _cx: &App) -> Vec<bongos_lanes::WorkAheadFact> {
        Vec::new()
    }
    /// The pipelining counters of the project's newest dispatcher run, for the header.
    fn pipeline_counters(&self, _cx: &App) -> Option<bongos_lanes_model::Counters> {
        None
    }
    /// The progress the hosted lanes last published, for the hosted rows' phase and branches.
    fn hosted_progress(
        &self,
        _cx: &App,
    ) -> Vec<(bongos_lanes_model::LaneId, bongos_lanes_model::Progress)> {
        Vec::new()
    }
    /// The lanes' status, from the run state and records.
    fn status(&self, cx: &App) -> Result<LanesStatus>;
    /// A dry run of the same moment, for the ready and waiting counts and the reason of an idle
    /// lane, when it can be had. It runs in the background.
    fn dry_run(&self, _cx: &App) -> Option<Task<Result<DryRun>>> {
        None
    }
}

/// The lanes read from a project's store: through a read handle in a client window, through the
/// writer in the window that holds it.
pub struct StoreLanes {
    pub repo: ProjectRepo,
}

impl LanesSource for StoreLanes {
    fn source_note(&self, now: u64, _cx: &App) -> Option<String> {
        self.repo.source_note(now)
    }

    fn goal(&self, task: &TaskId, cx: &App) -> Option<String> {
        let tree = bongos_work::WorkStore::global(cx)?.read(cx).snapshot()?;
        let graph = bongos_lanes_model::from_work_tree(
            &tree,
            &self.repo.location().id,
            &bongos_lanes::live_facts(&tree, cx),
        )?;
        graph.task(task).map(|task| task.name.clone())
    }

    fn exemption_text(&self, exemption: &bongos_lanes_model::AreaExemption, cx: &App) -> String {
        let graph = bongos_work::WorkStore::global(cx)
            .and_then(|store| store.read(cx).snapshot())
            .and_then(|tree| {
                bongos_lanes_model::from_work_tree(
                    &tree,
                    &self.repo.location().id,
                    &bongos_lanes::live_facts(&tree, cx),
                )
            });
        match graph {
            Some(graph) => exemption.text(&graph),
            None => format!("allowed in area `{}`", exemption.tag),
        }
    }

    fn arrival(&self, task: &TaskId, cx: &App) -> Option<bongos_work::ItemArrival> {
        bongos_work::task_arrival(&self.repo.location().id, &task.0, cx)
    }

    fn group_record(&self, group: &TaskId, cx: &App) -> Option<GroupRecord> {
        Some(bongos_work::GroupRecordCache::get(&group.0, cx))
    }

    fn run_lifecycle(&self, run: &str, cx: &App) -> Option<String> {
        let engine = cx.try_global::<bongos_workflow::WorkflowEngine>()?;
        engine.read(|view| bongos_lanes::run_lifecycle_text(view, run))
    }

    fn hosted_caps(&self, cx: &App) -> Vec<bongos_lanes::CapUsage> {
        bongos_lanes::HostedCapUsage::get(&self.repo.location().id, cx)
    }

    fn hosted_halted(&self, cx: &App) -> Vec<bongos_lanes::HaltedRow> {
        bongos_lanes::halted_rows(&bongos_lanes::HostedHalted::get(cx))
    }

    fn hosted_held(
        &self,
        cx: &App,
    ) -> (
        Vec<(String, bongos_lanes::remote_claims::TaskClaim)>,
        bongos_project_repo_model::authority::Provenance,
    ) {
        let project = &self.repo.location().id;
        (
            bongos_lanes::remote_claims::HeldTasks::get(project, cx),
            bongos_lanes::HostedReadProvenance::get(project, cx),
        )
    }

    fn hosted_progress(
        &self,
        cx: &App,
    ) -> Vec<(bongos_lanes_model::LaneId, bongos_lanes_model::Progress)> {
        bongos_lanes::remote_claims::HostedLaneProgress::get(&self.repo.location().id, cx)
    }

    fn changes(&self) -> Option<mpsc::UnboundedReceiver<StateEvent>> {
        Some(self.repo.state()?.opened_writer()?.subscribe())
    }

    fn pipeline_counters(&self, cx: &App) -> Option<bongos_lanes_model::Counters> {
        bongos_lanes::PipelineCounters::get(&self.repo.location().id, cx)
    }

    fn work_ahead(&self, _cx: &App) -> Vec<bongos_lanes::WorkAheadFact> {
        let Some(state) = self.repo.state() else {
            return Vec::new();
        };
        let records = state
            .read(bongos_lanes::read_work_ahead)
            .unwrap_or_default();
        records
            .into_values()
            .filter(|record| record.is_held() || !record.state.is_active())
            .map(|record| bongos_lanes::WorkAheadFact {
                mark: bongos_lanes_model::WorkAheadMark::of(&record),
                child: record.child,
                unmerged: None,
            })
            .collect()
    }

    fn status(&self, _cx: &App) -> Result<LanesStatus> {
        self.repo
            .state()
            .context("the project's state is not open")?
            .read(status_from_read)
    }

    fn dry_run(&self, cx: &App) -> Option<Task<Result<DryRun>>> {
        let read = self.repo.state()?.read(read_pick_state).ok()?;
        let location = self.repo.location().clone();
        let project = location.id.clone();
        let limit = LanesSettings::get_global(cx).dry_run_limit as usize;
        let loading = cx.background_spawn(async move { load(&location, limit).await });
        Some(cx.spawn(async move |cx| {
            let mut loaded = loading.await?;
            cx.update(|cx| loaded.use_options_now(&read, &project, cx));
            Ok(explain(
                &loaded.graph,
                &read.state,
                &loaded.table,
                &loaded.options,
            ))
        }))
    }
}

/// A row the point can be on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointRow {
    Lane(usize),
    NeedsYou(usize),
    /// Row `.1` of the section `.0`.
    Section(usize, usize),
}

struct ViewSection {
    section: Arc<dyn LanesViewSection>,
    handle: FocusHandle,
    rows: Vec<String>,
}

/// The Lanes view.
pub struct LanesView {
    source: Rc<dyn LanesSource>,
    status: Option<LanesStatus>,
    dry: Option<DryRun>,
    rows: Option<LanesViewRows>,
    error: Option<String>,
    sections: Vec<ViewSection>,
    point: usize,
    focus_handle: FocusHandle,
    /// The time "time in job" is measured to.
    clock: Rc<dyn Fn() -> DateTime<Utc>>,
    _dry_task: Option<Task<()>>,
    _changes_task: Option<Task<()>>,
    /// Rebuilds the rows when the wait graph publishes, so an arrival changes within one update
    /// even when no lanes event comes (a pool release).
    _graph_subscription: Option<Subscription>,
}

impl LanesView {
    pub fn new(source: Rc<dyn LanesSource>, cx: &mut Context<Self>) -> Self {
        Self::with_clock(source, Rc::new(Utc::now), cx)
    }

    /// A view that measures the time in job to the time `clock` gives.
    pub fn with_clock(
        source: Rc<dyn LanesSource>,
        clock: Rc<dyn Fn() -> DateTime<Utc>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let sections = LanesViewSections::sections(cx)
            .into_iter()
            .map(|section| ViewSection {
                section,
                handle: cx.focus_handle(),
                rows: Vec::new(),
            })
            .collect();
        let mut view = Self {
            source,
            status: None,
            dry: None,
            rows: None,
            error: None,
            sections,
            point: 0,
            focus_handle: cx.focus_handle(),
            clock,
            _dry_task: None,
            _changes_task: None,
            _graph_subscription: None,
        };
        view.refresh(cx);
        let this = cx.weak_entity();
        view._graph_subscription = bongos_wait_graph::WaitGraph::observe(cx, move |cx| {
            this.update(cx, |this, cx| this.rebuild(cx)).ok();
        });
        cx.observe_global::<SectionsChanged>(|this, cx| this.refresh(cx))
            .detach();
        // A remote read of the hosted lanes (a pass, `github: status` or `github: sync`) sets the
        // caps and the held tasks together; the rows are built again from them.
        cx.observe_global::<bongos_lanes::github_host::HostedViews>(|this, cx| this.rebuild(cx))
            .detach();
        view._changes_task = view.source.changes().map(|mut changes| {
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                while changes.next().await.is_some() {
                    // Changes that came meanwhile are read by the same refresh.
                    while changes.try_recv().is_ok() {}
                    if this.update(cx, |this, cx| this.refresh(cx)).is_err() {
                        break;
                    }
                }
            })
        });
        view
    }

    /// The rows the view shows now.
    pub fn rows(&self) -> Option<&LanesViewRows> {
        self.rows.as_ref()
    }

    /// The error that kept the lanes from being read, if any.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// The handle of section `index`.
    pub fn section_handle(&self, index: usize) -> Option<FocusHandle> {
        self.sections
            .get(index)
            .map(|section| section.handle.clone())
    }

    /// Reads the lanes again (`g`). The status is read at once; the dry run that gives the ready
    /// and waiting counts follows in the background.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        match self.source.status(cx) {
            Ok(status) => {
                self.status = Some(status);
                self.error = None;
            }
            Err(error) => {
                self.error = Some(format!("{error:#}"));
            }
        }
        for section in &mut self.sections {
            section.rows = section.section.rows(cx);
        }
        self.rebuild(cx);
        self._dry_task = self.source.dry_run(cx).map(|task| {
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                let dry = task.await;
                this.update(cx, |this, cx| {
                    match dry {
                        Ok(dry) => this.dry = Some(dry),
                        Err(error) => {
                            log::warn!("lanes: the dry run of the view failed: {error:#}")
                        }
                    }
                    this.rebuild(cx);
                })
                .ok();
            })
        });
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        if let Some(status) = &self.status {
            let source = &self.source;
            let mut rows = lanes_view_rows_with(
                status,
                &RowFacts {
                    goal: &|task| source.goal(task, cx),
                    run_lifecycle: &|run| source.run_lifecycle(run, cx),
                    exemption: &|exemption| source.exemption_text(exemption, cx),
                    group_record: &|group| source.group_record(group, cx),
                },
                self.dry.as_ref(),
                &WaitTextFormatters::global(cx),
                &|task| source.arrival(task, cx),
            );
            bongos_lanes::apply_work_ahead(&mut rows, &source.work_ahead(cx), &|task| {
                source.goal(task, cx)
            });
            bongos_lanes::apply_pipeline_counters(&mut rows, source.pipeline_counters(cx).as_ref());
            let now = (self.clock)();
            rows.source_note = source.source_note(now.timestamp().max(0) as u64, cx);
            for row in &mut rows.rows {
                row.in_job = row
                    .job_started
                    .as_deref()
                    .and_then(|started| time_in_job(started, now));
            }
            let (held, provenance) = source.hosted_held(cx);
            rows.hosted = bongos_lanes::hosted_rows_of_status(
                status,
                &held,
                &source.hosted_progress(cx),
                &provenance,
                now,
                now.timestamp().max(0) as u64,
            );
            rows.halted = source.hosted_halted(cx);
            rows.caps_line = bongos_lanes::caps_line(&source.hosted_caps(cx));
            self.rows = Some(rows);
        }
        let len = self.point_rows().len();
        self.point = self.point.min(len.saturating_sub(1));
        self.tell_sections_the_point();
        cx.notify();
    }

    /// Tells each section which of its rows the point is on, if any.
    fn tell_sections_the_point(&self) {
        let at = self.point();
        for (index, section) in self.sections.iter().enumerate() {
            section.section.point_at(match at {
                Some(PointRow::Section(of, row)) if of == index => Some(row),
                _ => None,
            });
        }
    }

    /// Every row the point can be on, in order: the lanes, what needs a person, then the rows
    /// of each section.
    pub fn point_rows(&self) -> Vec<PointRow> {
        let mut rows = Vec::new();
        if let Some(view) = &self.rows {
            rows.extend((0..view.rows.len()).map(PointRow::Lane));
            rows.extend((0..view.needs_you.len()).map(PointRow::NeedsYou));
        }
        for (index, section) in self.sections.iter().enumerate() {
            rows.extend((0..section.rows.len()).map(|row| PointRow::Section(index, row)));
        }
        rows
    }

    /// The wait-graph item key of the row the point is on, if the row stands for one.
    pub fn point_item(&self) -> Option<String> {
        use bongos_wait_graph::ItemRef;
        let rows = self.rows.as_ref();
        match self.point()? {
            PointRow::Lane(index) => {
                let row = rows?.rows.get(index)?;
                Some(match (&row.task, &row.run) {
                    (Some(task), _) => ItemRef::Task(task.0.clone()),
                    (None, Some(run)) => ItemRef::Run(run.clone()),
                    (None, None) => ItemRef::Lane(row.id.to_string()),
                })
                .map(|item| item.key())
            }
            PointRow::NeedsYou(index) => {
                let row = rows?.needs_you.get(index)?;
                Some(match &row.task {
                    Some(task) => ItemRef::Task(task.0.clone()),
                    None => ItemRef::Lane(row.lane.to_string()),
                })
                .map(|item| item.key())
            }
            PointRow::Section(section, row) => {
                self.sections.get(section)?.section.explain_item(row)
            }
        }
    }

    /// `wait: explain` on the row the point is on; a row that is no item lets the workspace ask.
    fn explain_point(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if bongos_wait_graph::explain_requested(cx) {
            cx.propagate();
            return;
        }
        match self.point_item() {
            Some(item) => bongos_wait_graph::request_explain(item, window, cx),
            None => cx.propagate(),
        }
    }

    /// The row the point is on.
    pub fn point(&self) -> Option<PointRow> {
        self.point_rows().get(self.point).copied()
    }

    /// Puts the point on row `index` of [`Self::point_rows`] and moves focus: into the handle of
    /// the section that holds the row, else to the view's own.
    pub fn set_point(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let rows = self.point_rows();
        if rows.is_empty() {
            return;
        }
        self.point = index.min(rows.len() - 1);
        let task = self.lane_at_point().and_then(|(_, task, _)| task);
        bongos_work_model::SelectedTask::set(task.map(|task| task.0), cx);
        let handle = match rows[self.point] {
            PointRow::Section(section, _) => self.sections[section].handle.clone(),
            _ => self.focus_handle.clone(),
        };
        self.tell_sections_the_point();
        window.focus(&handle, cx);
        cx.notify();
    }

    /// Selects a halted row: its task becomes the selected task.
    pub fn select_halted(&mut self, task: &str, cx: &mut Context<Self>) {
        bongos_work_model::SelectedTask::set(Some(task.to_string()), cx);
    }

    /// The lane row at point, with its task and run; `None` on any other row. A row of what
    /// needs a person counts as its lane.
    fn lane_at_point(&self) -> Option<(LaneId, Option<TaskId>, Option<String>)> {
        let rows = self.rows.as_ref()?;
        let lane = match self.point()? {
            PointRow::Lane(index) => rows.rows.get(index)?,
            PointRow::NeedsYou(index) => {
                let lane = &rows.needs_you.get(index)?.lane;
                rows.rows.iter().find(|row| &row.id == lane)?
            }
            PointRow::Section(..) => return None,
        };
        Some((lane.id.clone(), lane.task.clone(), lane.run.clone()))
    }

    /// `t`: asks to open the task of the row at point.
    pub fn open_task(&mut self, cx: &mut Context<Self>) {
        if let Some((_, Some(task), _)) = self.lane_at_point() {
            cx.emit(LanesViewCommand::OpenTask(task));
        }
    }

    /// `enter`: asks to open the run of the lane at point; on a row of a section, what the section
    /// does for it.
    pub fn open_run(&mut self, cx: &mut Context<Self>) {
        if let Some(PointRow::Section(index, row)) = self.point() {
            let command = self.sections[index].section.enter(row, cx);
            match command {
                Some(SectionCommand::OpenRun(run)) => cx.emit(LanesViewCommand::OpenRun(run)),
                Some(command) => cx.emit(LanesViewCommand::Section(command)),
                None => {}
            }
            return;
        }
        if let Some((_, _, Some(run))) = self.lane_at_point() {
            cx.emit(LanesViewCommand::OpenRun(run));
        }
    }

    /// `p`: asks to pause the lane at point.
    pub fn pause_lane(&mut self, cx: &mut Context<Self>) {
        if let Some((lane, ..)) = self.lane_at_point() {
            cx.emit(LanesViewCommand::Pause(lane));
        }
    }

    /// `c`: asks to continue the lane at point.
    pub fn continue_lane(&mut self, cx: &mut Context<Self>) {
        if let Some((lane, ..)) = self.lane_at_point() {
            cx.emit(LanesViewCommand::Continue(lane));
        }
    }

    /// `S`: asks to stop the lane at point.
    pub fn stop_lane(&mut self, cx: &mut Context<Self>) {
        if let Some((lane, ..)) = self.lane_at_point() {
            cx.emit(LanesViewCommand::Stop(lane));
        }
    }

    /// `d`: asks for the dry run.
    pub fn dry_run(&mut self, cx: &mut Context<Self>) {
        cx.emit(LanesViewCommand::DryRun);
    }

    /// `n` and `p`: moves the point by `offset` rows.
    pub fn move_point(&mut self, offset: isize, window: &mut Window, cx: &mut Context<Self>) {
        let next = (self.point as isize + offset).max(0) as usize;
        self.set_point(next, window, cx);
    }
}

impl EventEmitter<()> for LanesView {}
impl EventEmitter<LanesViewCommand> for LanesView {}

impl Focusable for LanesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// The action that releases the halted task of `row`, built by name (this crate does not depend
/// on the crate that defines it). `None` when the row is held by a fix item, when the action is
/// not registered, or while the command palette hides it (until the hosted commands are turned
/// on, and while lanes are off), so the row's menu then has no Release entry.
pub fn release_action(row: &bongos_lanes::HaltedRow, cx: &App) -> Option<Box<dyn gpui::Action>> {
    if !row.may_release {
        return None;
    }
    let action = cx
        .build_action(
            "github::ReleaseTaskFor",
            Some(serde_json::json!({ "task": row.task })),
        )
        .ok()?;
    let hidden = command_palette_hooks::CommandPaletteFilter::try_global(cx)
        .is_some_and(|filter| filter.is_hidden(action.as_ref()));
    (!hidden).then_some(action)
}

impl Render for LanesView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let point = self.point();
        let selected = |row: PointRow| point == Some(row);
        let mut lines: Vec<gpui::AnyElement> = Vec::new();
        let mut index = 0usize;
        if let Some(rows) = &self.rows {
            lines.push(
                v_flex()
                    .p_2()
                    .gap_1()
                    .border_b_1()
                    .border_color(colors.border)
                    .child(Label::new(rows.header.clone()).size(LabelSize::Large))
                    .children(
                        rows.source_note
                            .iter()
                            .map(|note| Label::new(note.clone()).color(Color::Muted)),
                    )
                    .children(
                        rows.caps_line
                            .iter()
                            .map(|line| Label::new(line.clone()).color(Color::Muted)),
                    )
                    .child(
                        Label::new(format!(
                            "dispatcher {}{}",
                            rows.dispatcher,
                            rows.table_commit
                                .as_ref()
                                .map(|commit| format!(", lane table {commit}"))
                                .unwrap_or_default()
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    )
                    .into_any_element(),
            );
            for (lane_index, lane) in rows.rows.iter().enumerate() {
                let mut text = format!("{}  {}  {:?}", lane.id, lane.kind, lane.state);
                if let Some(task) = &lane.task {
                    text.push_str(&format!("  {}", lane.goal.as_ref().unwrap_or(&task.0)));
                }
                if let Some(workflow) = lane.job_text() {
                    text.push_str(&format!("  {workflow}"));
                    if let Some(lifecycle) = &lane.run_lifecycle {
                        text.push_str(&format!(" ({lifecycle})"));
                    }
                }
                if let Some(in_job) = &lane.in_job {
                    text.push_str(&format!("  {in_job} in job"));
                }
                if let Some(runs_on) = bongos_lanes::runs_on_text(lane.runs_on.as_deref()) {
                    text.push_str(&format!("  {runs_on}"));
                }
                if let Some(reason) = &lane.reason {
                    text.push_str(&format!("  {reason}"));
                }
                let row = PointRow::Lane(lane_index);
                let at = index;
                lines.push(
                    div()
                        .id(("lanes-view-lane", lane_index))
                        .px_2()
                        .when(selected(row), |element| element.bg(colors.element_selected))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.set_point(at, window, cx)),
                        )
                        .child(Label::new(text))
                        .children(lane.work_ahead.iter().flat_map(|note| {
                            let marker_color = if note.needs_resolution {
                                Color::Warning
                            } else {
                                Color::Muted
                            };
                            let mut parts = vec![
                                Label::new(note.marker.clone())
                                    .color(marker_color)
                                    .into_any_element(),
                                Label::new(note.waits.clone())
                                    .color(Color::Muted)
                                    .into_any_element(),
                            ];
                            if note.needs_resolution {
                                parts.push(
                                    Button::new(
                                        ("lanes-view-resolve", lane_index),
                                        "Resolve parent change",
                                    )
                                    .on_click(|_, window, cx| {
                                        use gpui::Action as _;
                                        window.dispatch_action(
                                            crate::actions::lanes::ResolveParentChange
                                                .boxed_clone(),
                                            cx,
                                        );
                                    })
                                    .into_any_element(),
                                );
                            }
                            parts
                        }))
                        .children(
                            lane.allowed
                                .iter()
                                .map(|line| Label::new(line.clone()).color(Color::Muted)),
                        )
                        .into_any_element(),
                );
                index += 1;
            }
            lines.extend(
                rows.hosted
                    .iter()
                    .enumerate()
                    .map(|(hosted_index, hosted)| {
                        div()
                            .id(("lanes-view-hosted", hosted_index))
                            .px_2()
                            .child(Label::new(hosted.lane_text()).color(Color::Muted))
                            .children(hosted.branch_lines().into_iter().map(|line| {
                                div().pl_4().child(Label::new(line).color(Color::Muted))
                            }))
                            .into_any_element()
                    }),
            );
            if !rows.halted.is_empty() {
                lines.push(
                    div()
                        .px_2()
                        .pt_2()
                        .child(Label::new("halted").color(Color::Muted))
                        .into_any_element(),
                );
            }
            for (halted_index, halted) in rows.halted.iter().enumerate() {
                let halted_task = halted.task.clone();
                let row = div()
                    .id(("lanes-view-halted", halted_index))
                    .px_2()
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.select_halted(&halted_task, cx);
                    }))
                    .child(Label::new(halted.text()).color(Color::Muted));
                lines.push(match release_action(halted, cx) {
                    Some(action) => right_click_menu(("lanes-view-halted-menu", halted_index))
                        .trigger(move |_, _, _| row)
                        .menu(move |window, cx| {
                            let action = action.boxed_clone();
                            ContextMenu::build(window, cx, move |menu, _, _| {
                                menu.action("Release", action.boxed_clone())
                            })
                        })
                        .into_any_element(),
                    None => row.into_any_element(),
                });
            }
            if !rows.needs_you.is_empty() {
                lines.push(
                    div()
                        .px_2()
                        .pt_2()
                        .child(Label::new("Needs you").color(Color::Muted))
                        .into_any_element(),
                );
            }
            for (ask_index, ask) in rows.needs_you.iter().enumerate() {
                let row = PointRow::NeedsYou(ask_index);
                let at = index;
                lines.push(
                    div()
                        .id(("lanes-view-ask", ask_index))
                        .px_2()
                        .when(selected(row), |element| element.bg(colors.element_selected))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.set_point(at, window, cx)),
                        )
                        .child(
                            Label::new(format!("{}  {}", ask.lane, ask.text)).color(Color::Warning),
                        )
                        .into_any_element(),
                );
                index += 1;
            }
        }
        if let Some(error) = &self.error {
            lines.push(
                div()
                    .p_2()
                    .child(Label::new(error.clone()).color(Color::Error))
                    .into_any_element(),
            );
        }
        for (section_index, section) in self.sections.iter().enumerate() {
            if !section.section.shown(cx) {
                continue;
            }
            let mut element = div()
                .id(("lanes-view-section", section_index))
                .key_context(section.section.key_context())
                .track_focus(&section.handle)
                .px_2()
                .pt_2()
                .child(Label::new(section.section.title()).color(Color::Muted));
            for (row_index, text) in section.rows.iter().enumerate() {
                let row = PointRow::Section(section_index, row_index);
                let at = index;
                element = element.child(
                    div()
                        .id(("lanes-view-section-row", section_index * 1000 + row_index))
                        .when(selected(row), |element| element.bg(colors.element_selected))
                        .on_click(
                            cx.listener(move |this, _, window, cx| this.set_point(at, window, cx)),
                        )
                        .child(Label::new(text.clone())),
                );
                index += 1;
            }
            lines.push(section.section.decorate(element).into_any_element());
        }
        v_flex()
            .id("lanes-view")
            .key_context("LanesView")
            .track_focus(&self.focus_handle)
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, window, cx| {
                    this.move_point(1, window, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                this.move_point(-1, window, cx)
            }))
            .on_action(cx.listener(|this, _: &lanes_view::OpenTask, _, cx| this.open_task(cx)))
            .on_action(cx.listener(|this, _: &lanes_view::PauseLane, _, cx| this.pause_lane(cx)))
            .on_action(
                cx.listener(|this, _: &lanes_view::ContinueLane, _, cx| this.continue_lane(cx)),
            )
            .on_action(cx.listener(|this, _: &lanes_view::StopLane, _, cx| this.stop_lane(cx)))
            .on_action(cx.listener(|this, _: &lanes_view::OpenRun, _, cx| this.open_run(cx)))
            .on_action(cx.listener(|this, _: &lanes_view::DryRun, _, cx| this.dry_run(cx)))
            .on_action(cx.listener(|this, _: &lanes_view::Refresh, _, cx| this.refresh(cx)))
            .on_action(
                cx.listener(|this, _: &bongos_wait_graph::Explain, window, cx| {
                    this.explain_point(window, cx)
                }),
            )
            .size_full()
            .overflow_y_scroll()
            .children(lines)
    }
}

/// The major mode of the Lanes view.
pub const LANES_MODE: &str = "lanes-mode";

/// Registers `lanes-mode`.
pub(crate) fn register_mode(cx: &mut App) {
    let registry = cx.default_global::<bongos_buffers_core::modes::ModeRegistry>();
    let mode = bongos_buffers_model::ModeName::new(LANES_MODE);
    if !registry.contains(&mode) {
        registry
            .register(bongos_buffers_core::modes::Mode::new(
                mode,
                bongos_buffers_core::modes::ModeKind::Major,
                "The lanes and what each is doing",
            ))
            .log_err();
    }
}

impl Item for LanesView {
    type Event = ();

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        "Lanes".into()
    }

    fn tab_icon(&self, _window: &Window, _cx: &App) -> Option<Icon> {
        Some(Icon::new(IconName::ListTree))
    }

    fn major_mode(&self, _cx: &App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new(LANES_MODE))
    }

    fn to_item_events(_event: &(), _f: &mut dyn FnMut(ItemEvent)) {}
}

/// Shows the Lanes view of `source` in the workspace: its open view, read again, or a new item in
/// the active pane.
pub fn show_lanes_view(
    source: Rc<dyn LanesSource>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let existing = workspace.items_of_type::<LanesView>(cx).next();
    if let Some(view) = existing {
        view.update(cx, |view, cx| view.refresh(cx));
        workspace.activate_item(&view, true, true, window, cx);
        return;
    }
    let view = cx.new(|cx| LanesView::new(source, cx));
    cx.subscribe_in(&view, window, crate::actions::carry_out_view_command)
        .detach();
    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
}
