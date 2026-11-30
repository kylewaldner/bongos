//! The `graph: rebalance` action and the `graph` host command behind it. The action is unbound,
//! hidden from the command palette while `graph_edits.enabled` is false, and sends
//! `{ "verb": "rebalance" }` to the process that holds the project's writer, where the workflow
//! engine is ([`EngineAccess::extension`]); the command line sends the same.

use std::any::TypeId;
use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_engine_host::{EngineAccesses, HostCommands, HostHandler};
use bongos_project_repo::PeerIdentity;
use bongos_workflow::worktrees::short_id;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Task, Window, actions};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

use crate::rebalance_run::{GraphRebalance, RebalanceBy};
use crate::settings::GraphEditsSettings;

actions!(
    graph,
    [
        /// Rebalances the project's graph: refines edges, tags and sizes, and lands the result.
        Rebalance,
    ]
);

/// The namespace of the host command.
pub const GRAPH_NAMESPACE: &str = "graph";

/// What `graph: rebalance` says while `graph_edits.enabled` is false.
pub const OFF_MESSAGE: &str = "Graph edits are off (graph_edits.enabled)";

/// What it says with no single project open to rebalance.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to rebalance its graph";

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
/// them while it is true. Call after `command_palette_hooks::init` and [`crate::init`].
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

/// Serves the `graph` commands of the command line and of other windows.
pub fn register_host_command(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(GRAPH_NAMESPACE, handler, cx);
}

/// The project a command names, else the only one open.
fn project_of(payload: &Value, cx: &App) -> Result<String> {
    if let Some(id) = payload.get("project").and_then(Value::as_str) {
        return Ok(id.to_string());
    }
    let open = bongos_work::OpenProjectRepos::listed(cx);
    match open.as_slice() {
        [only] => Ok(only.repo().location().id.clone()),
        _ => Err(anyhow!(ONE_PROJECT_MESSAGE)),
    }
}

fn handle(payload: Value, peer: &PeerIdentity, cx: &mut App) -> Task<Result<Value>> {
    let verb = payload.get("verb").and_then(Value::as_str).unwrap_or("");
    if verb != "rebalance" {
        return Task::ready(Err(anyhow!("graph {verb}: unknown command")));
    }
    if !crate::is_on() {
        return Task::ready(Err(anyhow!(OFF_MESSAGE)));
    }
    let project = match project_of(&payload, cx) {
        Ok(project) => project,
        Err(error) => return Task::ready(Err(error)),
    };
    let by = RebalanceBy::of(peer);
    let starting = GraphRebalance::run(&project, by, cx);
    cx.spawn(async move |_| {
        let outcome = starting.await?;
        Ok(json!({
            "message": format!(
                "Rebalancer run {} started: it lands its own change when it ends",
                short_id(&outcome.run_id)
            ),
            "run": outcome.run_id,
            "workflow": outcome.workflow,
        }))
    })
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
    if !crate::is_on() {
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
