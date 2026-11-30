//! The `graph` host command behind `graph: rebalance`: it is served once registered, refuses an
//! unknown verb, says graph edits are off while `graph_edits.enabled` is false, and says the
//! rebalancer needs the workflow engine while there is none. Who asked decides who the run is
//! started by.

use bongos_engine_host::{HostCommands, local_identity};
use bongos_project_repo::{ClientKind, peer_identity};
use gpui::TestAppContext;
use serde_json::json;

use crate::edits::GraphEdits;
use crate::rebalance_action::{GRAPH_NAMESPACE, OFF_MESSAGE, register_host_command};
use crate::rebalance_check::NO_ENGINE;
use crate::rebalance_run::{RebalanceBy, releases_snapshot};
use bongos_workflow::RunStatus;

async fn ask(
    payload: serde_json::Value,
    cx: &mut TestAppContext,
) -> Result<serde_json::Value, String> {
    let handler = cx
        .update(|cx| HostCommands::handler(GRAPH_NAMESPACE, cx))
        .expect("the graph commands are served");
    let peer = local_identity().unwrap();
    let task = cx.update(|cx| handler(payload, &peer, cx));
    task.await.map_err(|error| format!("{error:#}"))
}

#[gpui::test]
async fn the_graph_command_refuses_what_it_cannot_do(cx: &mut TestAppContext) {
    cx.update(register_host_command);

    let unknown = ask(json!({ "verb": "balance" }), cx).await.unwrap_err();
    assert_eq!(unknown, "graph balance: unknown command");

    // Graph edits are off until the setting turns them on.
    let off = ask(json!({ "verb": "rebalance", "project": "p" }), cx)
        .await
        .unwrap_err();
    assert_eq!(off, OFF_MESSAGE);

    cx.update(|cx| crate::enable(GraphEdits::new(crate::app_projects()), cx));
    let no_engine = ask(json!({ "verb": "rebalance", "project": "p" }), cx)
        .await
        .unwrap_err();
    assert_eq!(no_engine, NO_ENGINE);
    cx.update(crate::disable);
}

#[test]
fn a_window_starts_the_run_as_a_person_and_the_command_line_as_the_host() {
    let (ours, _theirs) = std::os::unix::net::UnixStream::pair().unwrap();
    let window = peer_identity(&ours, ClientKind::Window).unwrap();
    let cli = peer_identity(&ours, ClientKind::Cli).unwrap();
    assert_eq!(RebalanceBy::of(&window), RebalanceBy::Person);
    assert_eq!(RebalanceBy::of(&cli), RebalanceBy::Host);
}

#[test]
fn a_run_that_ends_in_any_way_releases_its_snapshot() {
    assert!(releases_snapshot(RunStatus::Succeeded));
    assert!(releases_snapshot(RunStatus::Cancelled));
    assert!(releases_snapshot(RunStatus::Failed));
    assert!(!releases_snapshot(RunStatus::Running));
}
