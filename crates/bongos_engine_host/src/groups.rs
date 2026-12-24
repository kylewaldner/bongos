//! Group run record commands served by the writer: `groups` extension commands read and write the
//! records of the project's group store, in the process that holds the project's state.

use std::rc::Rc;

use anyhow::{Result, anyhow};
use bongos_work::group_forward::{GROUPS_NAMESPACE, GroupRequest, serve};
use bongos_work::group_store::GroupStore;
use gpui::{App, AppContext as _, Task};

use crate::access::{EngineAccess, EngineAccesses};
use crate::commands::HostCommands;

/// Serves `groups` commands. Any peer may send them: they only read the records and make the
/// requests a person makes with the group commands.
pub fn register_groups(cx: &mut App) {
    HostCommands::register(
        GROUPS_NAMESPACE,
        Rc::new(|payload, _peer, cx| handle(payload, cx)),
        cx,
    );
}

fn handle(payload: serde_json::Value, cx: &mut App) -> Task<Result<serde_json::Value>> {
    let request: GroupRequest = match serde_json::from_value(payload) {
        Ok(request) => request,
        Err(error) => return Task::ready(Err(anyhow!("not a groups command: {error}"))),
    };
    let Some(EngineAccess::Local(repo)) = EngineAccesses::get(&request.project, cx) else {
        return Task::ready(Err(anyhow!(
            "this process does not hold the state of {}",
            request.project
        )));
    };
    let store = match GroupStore::for_project(&repo, cx.background_executor().clone()) {
        Ok(store) => store,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        serve(&store, &request.group, request.call)
            .await?
            .to_value()
    })
}
