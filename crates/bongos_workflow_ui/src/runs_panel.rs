//! The Runs panel: the runs of every task in the bottom dock, key context `RunsPanel`. Each
//! row says the state, the task, the todo, the nodes now running or at a gate, the time, the cost
//! and the outcomes. The task, project and state filters cycle with `t`, `p` and `s` (`c` clears
//! them); `enter` opens the run view. The panel exists only while `workflows.enabled` is true:
//! [`init_panel`] adds and removes it as the setting changes. What the rows hold and how they are
//! filtered and sorted is [`RunRow`] and [`Filters`] of [`bongos_workflow::runs_panel`], which
//! need no window.

use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Pixels, Render, Styled as _, Subscription, WeakEntity,
    Window, div, px,
};
use settings::{Settings as _, SettingsStore};
use ui::{Color, IconName, Label, LabelCommon as _, LabelSize, h_flex, prelude::*, v_flex};
use workspace::Workspace;
use workspace::dock::{DockPosition, Panel, PanelEvent};

use crate::actions::{show_toast, workflow};
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::actions::OFF_MESSAGE;
use bongos_workflow::engine::WorkflowEngine;
use bongos_workflow::lifecycle::{RunId, RunStatus};
use bongos_workflow::run_view::{format_cost, format_ms, unattended_text};
use bongos_workflow::runs_panel::{Filters, RunRow, cap_label};
use bongos_workflow::wait_arrival;

/// The key under which the dock remembers the panel.
const PANEL_KEY: &str = "RunsPanel";

/// The panel. One per workspace; every one shows the same runs.
pub struct RunsPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    filters: Filters,
    selected: Option<RunId>,
    _subscription: Subscription,
}

impl EventEmitter<PanelEvent> for RunsPanel {}

impl RunsPanel {
    pub fn new(workspace: WeakEntity<Workspace>, cx: &mut Context<Self>) -> Self {
        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            filters: Filters::default(),
            selected: None,
            _subscription: crate::status_item::observe_changes(cx, |_, cx| cx.notify()),
        }
    }

    fn all(&self, cx: &App) -> Vec<RunRow> {
        let rows = cx
            .try_global::<WorkflowEngine>()
            .map(|engine| {
                RunRow::all_with(&engine.lifecycle(), &|run| {
                    wait_arrival::read(engine, run, cx)
                })
            })
            .unwrap_or_default();
        let rows = match cx.try_global::<bongos_workflow::runs_panel::HostedRunInfos>() {
            Some(infos) => infos.apply(rows),
            None => rows,
        };
        let rows = match cx.try_global::<bongos_workflow::runs_panel::HostedBranchRetries>() {
            Some(retries) => retries.apply(rows),
            None => rows,
        };
        match cx.try_global::<bongos_workflow::runs_panel::HostedBranchLinks>() {
            Some(links) => links.apply(rows),
            None => rows,
        }
    }

    /// The rows shown now.
    pub fn rows(&self, cx: &App) -> Vec<RunRow> {
        self.filters.apply(&self.all(cx))
    }

    /// The wait-graph key of the selected run, which `wait: explain` explains.
    pub fn selected_item(&self, cx: &App) -> Option<String> {
        self.selected(cx)
            .map(|run| bongos_wait_graph::ItemRef::Run(run).key())
    }

    fn explain_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if bongos_wait_graph::explain_requested(cx) {
            cx.propagate();
            return;
        }
        match self.selected_item(cx) {
            Some(item) => bongos_wait_graph::request_explain(item, window, cx),
            None => cx.propagate(),
        }
    }

    pub fn filters(&self) -> &Filters {
        &self.filters
    }

    /// The selected run: the chosen one while it is shown, else the first row.
    pub fn selected(&self, cx: &App) -> Option<RunId> {
        let rows = self.rows(cx);
        self.selected
            .as_ref()
            .filter(|run| rows.iter().any(|row| &row.run == *run))
            .cloned()
            .or_else(|| rows.first().map(|row| row.run.clone()))
    }

    pub fn select_offset(&mut self, offset: isize, cx: &mut Context<Self>) {
        let rows = self.rows(cx);
        if rows.is_empty() {
            return;
        }
        let current = self
            .selected(cx)
            .and_then(|run| rows.iter().position(|row| row.run == run))
            .unwrap_or(0);
        let next = (current as isize + offset).clamp(0, rows.len() as isize - 1) as usize;
        self.selected = Some(rows[next].run.clone());
        cx.notify();
    }

    pub fn cycle_task(&mut self, cx: &mut Context<Self>) {
        let all = self.all(cx);
        self.filters.cycle_task(&all);
        cx.notify();
    }

    pub fn cycle_project(&mut self, cx: &mut Context<Self>) {
        let all = self.all(cx);
        self.filters.cycle_project(&all);
        cx.notify();
    }

    pub fn cycle_state(&mut self, cx: &mut Context<Self>) {
        self.filters.cycle_state();
        cx.notify();
    }

    pub fn clear_filters(&mut self, cx: &mut Context<Self>) {
        self.filters = Filters::default();
        cx.notify();
    }

    /// Opens the run view of the selected run.
    /// Opens the page of the selected hosted run in the browser (`o`).
    pub fn open_run_url(&mut self, cx: &mut Context<Self>) {
        let url = self
            .selected(cx)
            .and_then(|run| self.rows(cx).into_iter().find(|row| row.run == run))
            .and_then(|row| row.run_url);
        if let Some(url) = url {
            cx.open_url(&url);
        }
    }

    pub fn open_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(run) = self.selected(cx) else {
            return;
        };
        let Some(engine) = cx.try_global::<WorkflowEngine>().cloned() else {
            return;
        };
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    crate::run_view::show(engine, run, workspace, window, cx)
                })
                .ok();
        });
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "t" => self.cycle_task(cx),
            "p" => self.cycle_project(cx),
            "s" => self.cycle_state(cx),
            "c" => self.clear_filters(cx),
            "o" => self.open_run_url(cx),
            _ => {}
        }
    }

    fn render_row(&self, row: &RunRow, selected: bool, cx: &App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let status_color = match row.status {
            RunStatus::WaitingOnYou => Color::Warning,
            RunStatus::Failed => Color::Error,
            RunStatus::Succeeded => Color::Success,
            RunStatus::Running | RunStatus::Pausing => Color::Accent,
            _ => Color::Muted,
        };
        let nodes = if row.nodes.is_empty() {
            "-".to_string()
        } else {
            row.nodes.join(", ")
        };
        let mut line = h_flex()
            .id(gpui::SharedString::from(format!("run-{}", row.run)))
            .w_full()
            .px_2()
            .py_1()
            .gap_3()
            .when(selected, |line| line.bg(colors.element_selected))
            .child(
                Label::new(row.status_text())
                    .size(LabelSize::Small)
                    .color(status_color),
            )
            .child(Label::new(row.task.clone()).size(LabelSize::Small))
            .child(
                Label::new(row.todo.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .child(Label::new(nodes).size(LabelSize::Small))
            .child(Label::new(format_ms(row.elapsed_ms)).size(LabelSize::Small))
            .child(Label::new(format_cost(row.cost_usd)).size(LabelSize::Small))
            .child(
                Label::new(unattended_text(row.unattended))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            );
        if let Some(system) = &row.system {
            line = line.child(Label::new(system.clone()).size(LabelSize::Small));
        }
        if let Some(url) = &row.run_url {
            line = line.child(
                Label::new(url.clone())
                    .size(LabelSize::Small)
                    .color(Color::Accent),
            );
        }
        if let Some(reason) = cap_label(row) {
            line = line.child(
                Label::new(reason)
                    .size(LabelSize::Small)
                    .color(Color::Warning),
            );
        }
        for chip in &row.outcomes {
            line = line.child(
                div()
                    .px_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(colors.border)
                    .child(Label::new(chip.clone()).size(LabelSize::XSmall)),
            );
        }
        line
    }
}

impl Render for RunsPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let rows = self.rows(cx);
        let selected = self.selected(cx);
        let header = self
            .filters
            .text()
            .map(|text| format!("Filters: {text} (c clears)"))
            .unwrap_or_else(|| "Filters: none (t task, p project, s state)".to_string());
        let body = if rows.is_empty() {
            div()
                .p_3()
                .child(Label::new("No runs").color(Color::Muted))
                .into_any_element()
        } else {
            v_flex()
                .children(rows.iter().map(|row| {
                    let is_selected = selected.as_ref() == Some(&row.run);
                    v_flex()
                        .child(self.render_row(row, is_selected, cx))
                        .children(row.branch_lines().into_iter().map(|line| {
                            div()
                                .pl_6()
                                .child(Label::new(line).size(LabelSize::Small).color(Color::Muted))
                        }))
                }))
                .into_any_element()
        };
        v_flex()
            .id("runs-panel")
            .key_context("RunsPanel")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.select_offset(1, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.select_offset(-1, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.open_selected(window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &bongos_wait_graph::Explain, window, cx| {
                    this.explain_selected(window, cx)
                }),
            )
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .child(
                div().px_2().py_1().child(
                    Label::new(header)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                ),
            )
            .child(body)
    }
}

impl Focusable for RunsPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Panel for RunsPanel {
    fn persistent_name() -> &'static str {
        "Runs Panel"
    }

    fn panel_key() -> &'static str {
        PANEL_KEY
    }

    fn position(&self, _: &Window, _: &App) -> DockPosition {
        DockPosition::Bottom
    }

    fn position_is_valid(&self, position: DockPosition) -> bool {
        position == DockPosition::Bottom
    }

    fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

    fn default_size(&self, _: &Window, _: &App) -> Pixels {
        px(240.)
    }

    fn icon(&self, _: &Window, _: &App) -> Option<IconName> {
        Some(IconName::PlayOutlined)
    }

    fn icon_tooltip(&self, _: &Window, _: &App) -> Option<&'static str> {
        Some("Runs Panel")
    }

    fn toggle_action(&self) -> Box<dyn gpui::Action> {
        Box::new(workflow::ShowRuns)
    }

    fn activation_priority(&self) -> u32 {
        8
    }
}

/// Adds the Runs panel to `workspace` while `workflows.enabled` is true and removes it while
/// false, now and whenever the settings change.
pub fn init_panel(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    sync_panel(workspace, window, cx);
    cx.observe_global_in::<SettingsStore>(window, |workspace, window, cx| {
        sync_panel(workspace, window, cx)
    })
    .detach();
}

fn sync_panel(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let enabled = WorkflowsSettings::get_global(cx).enabled;
    match (enabled, workspace.panel::<RunsPanel>(cx)) {
        (true, None) => {
            let weak = cx.entity().downgrade();
            let panel = cx.new(|cx| RunsPanel::new(weak, cx));
            workspace.add_panel(panel, window, cx);
        }
        (false, Some(panel)) => workspace.remove_panel(&panel, window, cx),
        _ => {}
    }
}

/// `workflow: show runs`: focuses the Runs panel, or hides it when it already has focus.
pub(crate) fn register(workspace: &mut Workspace) {
    workspace.register_action(|workspace, _: &workflow::ShowRuns, window, cx| {
        if !WorkflowsSettings::get_global(cx).enabled {
            show_toast(workspace, OFF_MESSAGE.to_string(), cx);
            return;
        }
        workspace.toggle_panel_focus::<RunsPanel>(window, cx);
    });
}
