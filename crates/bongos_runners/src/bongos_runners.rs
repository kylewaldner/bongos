//! The active runners chart: one read-only buffer per project, `*runners: <project>*`, in
//! `runners-mode`, whose text is a page laid out by `bongos_runners_model` from the records the
//! lanes, the local ledger and the hosted view hold. Everything is hidden while `runners.enabled`
//! is false.

mod buffers;
mod clock;
mod model;
mod navigation;
mod row_actions;
mod runners_settings;
mod source;
mod view;

#[cfg(test)]
mod navigation_tests;
#[cfg(test)]
mod palette_gate_tests;
#[cfg(test)]
mod row_actions_tests;
#[cfg(test)]
mod tick_tests;
#[cfg(test)]
mod view_tests;

pub use buffers::{RunnersBuffers, buffer_name, not_open_message, open_runners, set_clock};
pub use clock::Clock;
pub use model::{DEFAULT_WIDTH, RemoteFacts, RunnersModel, TICK};
pub use navigation::{
    Bury, CycleGroups, FirstRow, FollowNow, LastRow, NextGroup, NextRow, PreviousGroup,
    PreviousRow, ScrollBack, ScrollForward, ToggleGroup, ZoomIn, ZoomOut,
};
pub use row_actions::{
    CancelRun, JumpToTask, LOG_ON_GITHUB, NO_HOSTED_RUN, NO_RUN_AT_POINT, NO_TASK_AT_POINT,
    OpenInBrowser, OpenRun, Refresh,
};
pub use runners_settings::RunnersSettings;
pub use source::{RunnersSource, StoreRunners, set_source_resolver};
pub use view::{RunnersView, runners_view_of};

use std::any::TypeId;
use std::rc::Rc;

use bongos_emacs::prefix_arg::{self, Meaning};
use command_palette_hooks::{FeatureGate, register_gated_action};
use gpui::{Action as _, App, Context, Window, actions};
use util::ResultExt as _;
use workspace::Workspace;

/// The major mode of a runners buffer.
pub const RUNNERS_MODE: &str = "runners-mode";

/// What a `runners` command says while `runners.enabled` is false.
pub const OFF_MESSAGE: &str = "Runners are off (runners.enabled)";

actions!(
    runners,
    [
        /// Shows the runners chart of the current project; with a prefix argument asks which.
        Show,
    ]
);

#[cfg(debug_assertions)]
actions!(
    runners,
    [
        /// Debug builds only: writes the text of the runners buffer to `runners-<project>.txt` in
        /// the logs directory.
        Dump,
    ]
);

/// Every `runners` action.
pub fn action_types() -> Vec<TypeId> {
    let mut types = vec![TypeId::of::<Show>()];
    types.extend(navigation_types());
    types.extend(row_action_types());
    #[cfg(debug_assertions)]
    types.push(TypeId::of::<Dump>());
    types
}

fn navigation_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<NextRow>(),
        TypeId::of::<PreviousRow>(),
        TypeId::of::<NextGroup>(),
        TypeId::of::<PreviousGroup>(),
        TypeId::of::<FirstRow>(),
        TypeId::of::<LastRow>(),
        TypeId::of::<ToggleGroup>(),
        TypeId::of::<CycleGroups>(),
        TypeId::of::<ZoomIn>(),
        TypeId::of::<ZoomOut>(),
        TypeId::of::<ScrollBack>(),
        TypeId::of::<ScrollForward>(),
        TypeId::of::<FollowNow>(),
        TypeId::of::<Bury>(),
    ]
}

fn row_action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<OpenRun>(),
        TypeId::of::<JumpToTask>(),
        TypeId::of::<OpenInBrowser>(),
        TypeId::of::<CancelRun>(),
        TypeId::of::<Refresh>(),
    ]
}

/// Registers `runners-mode`, the prefix argument meaning of `runners: show` and its handler in
/// every workspace, the run-at-point and task-at-point providers of the row actions, and the
/// hook that reads a project's remote ledgers after its refresh.
pub fn init(cx: &mut App) {
    register_mode(cx);
    row_actions::init(cx);
    model::init_remote(cx);
    prefix_arg::declare(cx, Show::name_for_type(), Meaning::Reads);
    #[cfg(debug_assertions)]
    prefix_arg::declare(cx, Dump::name_for_type(), Meaning::Ignored);
    for name in [
        NextRow::name_for_type(),
        PreviousRow::name_for_type(),
        NextGroup::name_for_type(),
        PreviousGroup::name_for_type(),
        FirstRow::name_for_type(),
        LastRow::name_for_type(),
        ToggleGroup::name_for_type(),
        CycleGroups::name_for_type(),
        ZoomIn::name_for_type(),
        ZoomOut::name_for_type(),
        ScrollBack::name_for_type(),
        ScrollForward::name_for_type(),
        FollowNow::name_for_type(),
        Bury::name_for_type(),
        OpenRun::name_for_type(),
        JumpToTask::name_for_type(),
        OpenInBrowser::name_for_type(),
        CancelRun::name_for_type(),
        Refresh::name_for_type(),
    ] {
        prefix_arg::declare(cx, name, Meaning::Ignored);
    }
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        register_gated_action::<Show>(workspace, runners_enabled, show_off, show);
        workspace.register_action(navigation::bury);
    })
    .detach();
    init_palette(cx);
}

/// The palette gate of the `runners` actions: shown while `runners.enabled` is true.
fn palette_gate() -> FeatureGate {
    FeatureGate::new("runners", action_types(), runners_enabled)
}

/// Hides the `runners` actions from the command palette while `runners.enabled` is false and
/// shows them while it is true. Call after `command_palette_hooks::init` and once the settings
/// are loaded; calling it again does nothing.
pub fn init_palette(cx: &mut App) {
    palette_gate().install(cx);
}

fn runners_enabled(cx: &App) -> bool {
    RunnersSettings::enabled(cx)
}

fn register_mode(cx: &mut App) {
    let registry = cx.default_global::<bongos_buffers_core::modes::ModeRegistry>();
    let mode = bongos_buffers_model::ModeName::new(RUNNERS_MODE);
    if !registry.contains(&mode) {
        registry
            .register(bongos_buffers_core::modes::Mode::new(
                mode,
                bongos_buffers_core::modes::ModeKind::Major,
                "The runs of a project's lanes over time",
            ))
            .log_err();
    }
}

/// The project `runners: show` acts on: the runners view's in front, else the project the
/// project view would show.
fn current_project(workspace: &Workspace, window: &Window, cx: &App) -> Option<String> {
    if let Some(view) = workspace.active_item_as::<RunnersView>(cx) {
        return Some(view.read(cx).model().read(cx).slug().to_string());
    }
    bongos_project_view::current_project(workspace, window, cx)
}

/// `runners: show` while `runners.enabled` is false: takes the prefix argument and says so.
fn show_off(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    prefix_arg::take(window, cx);
    bongos_minibuffer::message(window, cx, OFF_MESSAGE);
}

/// `runners: show`.
fn show(workspace: &mut Workspace, _: &Show, window: &mut Window, cx: &mut Context<Workspace>) {
    let asked = prefix_arg::take(window, cx).is_some();
    let current = if asked {
        None
    } else {
        current_project(workspace, window, cx)
    };
    match current {
        Some(slug) => {
            let workspace = cx.entity();
            window.defer(cx, move |window, cx| {
                open_runners(&slug, &workspace, window, cx)
            });
        }
        None => bongos_project_view::open_picker_then(
            "Runners of project: ",
            Rc::new(|slug, workspace, window, cx| open_runners(slug, workspace, window, cx)),
            workspace,
            window,
            cx,
        ),
    }
}
