//! The `graph: rebalance` action. It is unbound, hidden from the command palette while
//! `graph_edits.enabled` is false, and sends `{ "verb": "rebalance" }` to the process that holds
//! the project's writer, where the workflow engine is ([`EngineAccess::extension`]); the `graph`
//! host command that serves it is in `bongos_graph`.

use std::any::TypeId;

use bongos_engine_host::EngineAccesses;
use bongos_graph::GraphEditsSettings;
use bongos_graph::rebalance_host::{GRAPH_NAMESPACE, OFF_MESSAGE, ONE_PROJECT_MESSAGE};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Window, actions};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

actions!(
    graph,
    [
        /// Rebalances the project's graph: refines edges, tags and sizes, and lands the result.
        Rebalance,
    ]
);

/// Every action of the graph, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![TypeId::of::<Rebalance>()]
        .into_iter()
        .chain(crate::edits_view::action_types())
        .chain(crate::trees_view::action_types())
        .chain([TypeId::of::<crate::graph_dump::Dump>()])
        .collect()
}

/// Hides the actions from the command palette while `graph_edits.enabled` is false and shows
/// them while it is true. Call after `command_palette_hooks::init` and [`bongos_graph::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = GraphEditsSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

pub(crate) fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    struct GraphToast;
    workspace.show_toast(
        Toast::new(NotificationId::unique::<GraphToast>(), message.to_string()),
        cx,
    );
}

/// Registers the action on a workspace.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(rebalance_action);
    crate::edits_view::register(workspace);
    crate::trees_view::register(workspace);
    workspace.register_action(crate::graph_dump::dump_action);
}

fn rebalance_action(
    workspace: &mut Workspace,
    _: &Rebalance,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !bongos_graph::is_on() {
        show_toast(workspace, OFF_MESSAGE, cx);
        return;
    }
    let repos = bongos_work::OpenProjectRepos::listed(cx);
    let [project] = repos.as_slice() else {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
        return;
    };
    let id = project.repo().location().id.clone();
    let Some(access) = EngineAccesses::get(&id, cx) else {
        show_toast(workspace, "The project has no engine to rebalance with", cx);
        return;
    };
    let sending = access.extension(
        GRAPH_NAMESPACE,
        json!({ "verb": "rebalance", "project": id }),
        cx,
    );
    cx.spawn_in(window, async move |workspace, cx| {
        let message = match sending.await {
            Ok(answer) => answer
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("Rebalancer started")
                .to_string(),
            Err(error) => format!("{error:#}"),
        };
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
            .ok();
    })
    .detach();
}
