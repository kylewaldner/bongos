//! The `authority-handoff` commands ([`bongos_authority::headless`]), served in the process that
//! holds a project's writer and told of each connection and its close.

use std::rc::Rc;

use anyhow::anyhow;
use bongos_authority::headless::{self, HANDOFF_NAMESPACE};
use bongos_work::project_repos::OpenProjectRepos;
use gpui::{App, Task};

use crate::commands::{ConnectionId, HostCommands};

/// Serves `authority-handoff` for every project whose writer this process holds.
pub fn register_authority_handoff(cx: &mut App) {
    HostCommands::register_with_connection(
        HANDOFF_NAMESPACE,
        Rc::new(|payload, _peer, connection: ConnectionId, cx: &mut App| {
            let Some(project) = HostCommands::dispatching_project(cx) else {
                return Task::ready(Err(anyhow!("no project is served here")));
            };
            let Some(repo) = OpenProjectRepos::listed(cx)
                .into_iter()
                .map(|loaded| loaded.repo().clone())
                .find(|repo| repo.location().id == project)
            else {
                return Task::ready(Err(anyhow!("project {project} is not open here")));
            };
            let engine = match bongos_work::this_engine() {
                Ok(engine) => engine,
                Err(error) => {
                    return Task::ready(Err(anyhow!("Hand over authority: {error:#}")));
                }
            };
            headless::serve(payload, repo, engine, connection.0, cx)
        }),
        Rc::new(|project: &str, connection: ConnectionId, cx: &mut App| {
            headless::connection_closed(project, connection.0, cx)
        }),
        cx,
    );
}
