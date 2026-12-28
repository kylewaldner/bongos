//! The way a window reaches a project's engines: [`EngineAccess::Local`] in the process that
//! holds the writer, where a command runs here, and [`EngineAccess::Remote`] in a client, where
//! it travels to the writer through [`HostClient`].

use std::rc::Rc;
use std::sync::Arc;

use anyhow::{Result, anyhow};
use bongos_checks::host::{CHECKS_NAMESPACE, ChecksForwarderRegistry};
use bongos_project_repo::{ProjectRepo, StateSink};
use bongos_work::group_forward::{GROUPS_NAMESPACE, GroupForwarders};
use futures::channel::{mpsc, oneshot};
use futures::{FutureExt as _, StreamExt as _};
use gpui::{App, AppContext as _, Task};

use crate::client::HostClient;
use crate::commands::{ConnectionId, HostCommands, dispatch, local_identity};
use crate::protocol::HostCommand;

#[derive(Clone)]
pub enum EngineAccess {
    /// This process holds the project's writer.
    Local(ProjectRepo),
    /// Another process holds it.
    Remote(HostClient),
}

impl EngineAccess {
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local(_))
    }

    /// The sink this process's writes go to when it is a client; `None` in the writer.
    pub fn sink(&self) -> Option<Arc<dyn StateSink>> {
        match self {
            Self::Local(_) => None,
            Self::Remote(client) => Some(Arc::new(client.clone())),
        }
    }

    /// Sends `command` to the writer, or runs it here when this process holds it. A repository
    /// command is refused here: the writer's own window calls the repository itself, with the
    /// person's marker.
    pub fn request(&self, command: HostCommand, cx: &mut App) -> Task<Result<serde_json::Value>> {
        match self {
            Self::Remote(client) => cx.background_spawn(client.request(command)),
            Self::Local(repo) => {
                let command = match command {
                    HostCommand::Repo(_) => {
                        return Task::ready(Err(anyhow!(
                            "the writer's window calls the repository directly"
                        )));
                    }
                    HostCommand::WorkWrite { state_ops, origin } => {
                        let repo = repo.clone();
                        return cx.background_spawn(async move {
                            repo.apply_state(state_ops, origin).await?;
                            Ok(serde_json::Value::Null)
                        });
                    }
                    command => command,
                };
                let peer = match local_identity() {
                    Ok(peer) => peer,
                    Err(error) => return Task::ready(Err(error)),
                };
                dispatch(
                    repo,
                    command,
                    &peer,
                    ConnectionId::LOCAL,
                    serde_json::Value::Null,
                    cx,
                )
            }
        }
    }

    /// Sends an extension command of `namespace` to the writer, or runs its handler here.
    pub fn extension(
        &self,
        namespace: &str,
        payload: serde_json::Value,
        cx: &mut App,
    ) -> Task<Result<serde_json::Value>> {
        match self {
            Self::Remote(client) => client.extension(namespace, payload),
            Self::Local(repo) => {
                let Some(handler) = HostCommands::handler(namespace, cx) else {
                    return Task::ready(Err(anyhow!(
                        "this process serves no {namespace} commands"
                    )));
                };
                match local_identity() {
                    Ok(peer) => crate::commands::call_extension(&handler, repo, payload, &peer, cx),
                    Err(error) => Task::ready(Err(error)),
                }
            }
        }
    }

    /// Points task checks' writing commands at the writer: a client registers a forwarder that
    /// sends them as `checks` extension commands, the writer clears it so they run here.
    pub fn hook_up_checks(&self, cx: &mut App) {
        match self {
            Self::Local(_) => ChecksForwarderRegistry::clear(cx),
            Self::Remote(client) => {
                let client = client.clone();
                ChecksForwarderRegistry::set(
                    Rc::new(move |payload, _cx: &mut App| {
                        client.extension(CHECKS_NAMESPACE, payload)
                    }),
                    cx,
                );
            }
        }
    }
}

impl EngineAccess {
    /// Points the group run record commands of `project_id` at the writer: a client registers a
    /// forwarder that sends them as `groups` extension commands, the writer clears it so they run
    /// here. Answers go back in the order they were asked.
    fn hook_up_groups(&self, project_id: &str, cx: &mut App) {
        match self {
            Self::Local(_) => GroupForwarders::clear(project_id, cx),
            Self::Remote(client) => {
                let client = client.clone();
                let (requests, mut asked) = mpsc::unbounded::<(
                    serde_json::Value,
                    oneshot::Sender<Result<serde_json::Value>>,
                )>();
                cx.spawn(async move |_| {
                    while let Some((payload, reply)) = asked.next().await {
                        reply
                            .send(client.extension(GROUPS_NAMESPACE, payload).await)
                            .ok();
                    }
                })
                .detach();
                GroupForwarders::set(
                    project_id,
                    Arc::new(move |payload| {
                        let (reply, answer) = oneshot::channel();
                        let sent = requests.unbounded_send((payload, reply));
                        async move {
                            sent.map_err(|_| anyhow!("the connection to the engine host is gone"))?;
                            answer
                                .await
                                .map_err(|_| anyhow!("the engine host did not answer"))?
                        }
                        .boxed()
                    }),
                    cx,
                );
            }
        }
    }
}

/// The [`EngineAccess`] of every project open in this process, by project id.
#[derive(Default)]
pub struct EngineAccesses(std::collections::BTreeMap<String, EngineAccess>);

impl gpui::Global for EngineAccesses {}

impl EngineAccesses {
    pub fn set(project_id: impl Into<String>, access: EngineAccess, cx: &mut App) {
        let project_id = project_id.into();
        access.hook_up_groups(&project_id, cx);
        cx.default_global::<Self>().0.insert(project_id, access);
    }

    /// Forgets the access of `project_id`, a project closed in this process: its group
    /// forwarder goes, and the checks forwarder too once no project is left.
    pub fn remove(project_id: &str, cx: &mut App) {
        let Some(accesses) = cx.try_global::<Self>() else {
            return;
        };
        if !accesses.0.contains_key(project_id) {
            return;
        }
        GroupForwarders::clear(project_id, cx);
        let accesses = &mut cx.global_mut::<Self>().0;
        accesses.remove(project_id);
        if accesses.is_empty() {
            // No project is left whose checks a forwarder could send.
            ChecksForwarderRegistry::clear(cx);
        }
    }

    pub fn get(project_id: &str, cx: &App) -> Option<EngineAccess> {
        cx.try_global::<Self>()?.0.get(project_id).cloned()
    }

    /// The access of the only project open, `None` with none or several.
    pub fn only(cx: &App) -> Option<EngineAccess> {
        let accesses = &cx.try_global::<Self>()?.0;
        match accesses.len() {
            1 => accesses.values().next().cloned(),
            _ => None,
        }
    }

    /// The access of every project, by id.
    pub fn all(cx: &App) -> Vec<(String, EngineAccess)> {
        cx.try_global::<Self>()
            .map(|accesses| {
                accesses
                    .0
                    .iter()
                    .map(|(id, access)| (id.clone(), access.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }
}
