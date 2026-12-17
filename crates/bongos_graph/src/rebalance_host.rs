//! The `graph` host command behind `graph: rebalance`: it sends `{ "verb": "rebalance" }` to the
//! process that holds the project's writer, where the workflow engine is
//! ([`bongos_engine_host::EngineAccess::extension`]); the command line sends the same. The
//! action that asks for it is in `bongos_graph_ui`.

use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_engine_host::{HostCommands, HostHandler};
use bongos_project_repo::PeerIdentity;
use bongos_workflow::worktrees::short_id;
use gpui::{App, Task};
use serde_json::{Value, json};

use crate::rebalance_run::{GraphRebalance, RebalanceBy};

/// The namespace of the host command.
pub const GRAPH_NAMESPACE: &str = "graph";

/// What `graph: rebalance` says while `graph_edits.enabled` is false.
pub const OFF_MESSAGE: &str = "Graph edits are off (graph_edits.enabled)";

/// What it says with no single project open to rebalance.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to rebalance its graph";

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
    let open = bongos_work_engine::project_repos::OpenProjectRepos::listed(cx);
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
