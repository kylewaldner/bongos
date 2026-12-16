//! `slack: allow channel` and `slack: disallow channel`: the pickers that write `allowed.toml`
//! for the active task's project. The file itself is read and written by `allowed_list`, whose
//! items are re-exported here.

use std::path::Path;

use bongos_minibuffer::{Candidate, Outcome, Session, Source, open};
use gpui::{App, Context, Window};
use workspace::Workspace;

use crate::connection;
use crate::service::SlackService;
use crate::token_prompt::{offer_connect, show_error, show_toast};
pub use bongos_slack_engine::allowed_list::{
    AllowedWriteError, add_in, allow_in, allowed_entries, disallow_in, load, load_in, names_in,
    person_of, remove_in,
};
#[cfg(test)]
pub(crate) use bongos_slack_engine::allowed_list::{add_with, remove_with};
use bongos_slack_engine::read_data::{ConversationEntry, conversation_entries, picker_entries};

/// The host name of the Slack prompts in the minibuffer.
const HOST: &str = "slack";
const NO_PROJECT: &str = "No project is open: focus a task or open a project first";

/// The project of the focused task, when it belongs to an open project repository.
pub fn active_project(cx: &App) -> Option<String> {
    let tree = bongos_work::WorkStore::global(cx)?.read(cx).snapshot()?;
    let id = bongos_work::focused(&tree, cx)?;
    let task = tree.task_by_id(&id)?;
    Some(
        bongos_work::project_repo_of(task, cx)?
            .location()
            .id
            .clone(),
    )
}

/// The ids of the open project repositories.
pub fn open_projects(cx: &App) -> Vec<String> {
    let mut ids: Vec<String> = bongos_work::OpenProjectRepos::listed(cx)
        .iter()
        .map(|loaded| loaded.repo().location().id.clone())
        .collect();
    ids.sort();
    ids.dedup();
    ids
}

type ProjectStep = fn(&mut Workspace, String, &mut Window, &mut Context<Workspace>);

/// Runs `then` with the project of the focused task, else with one picked among the open ones.
fn with_project(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: ProjectStep,
) {
    if let Some(project) = active_project(cx) {
        then(workspace, project, window, cx);
        return;
    }
    let projects = open_projects(cx);
    if projects.is_empty() {
        show_toast(workspace, NO_PROJECT.to_string(), cx);
        return;
    }
    let candidates = projects
        .into_iter()
        .map(|id| Candidate::new(id.clone(), id))
        .collect();
    let weak = cx.entity().downgrade();
    let session = Session::completing_read(HOST, "Project: ")
        .source(Source::Fixed(candidates))
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Candidate(value) = outcome else {
                return;
            };
            let Some(project) = value.downcast_ref::<String>() else {
                return;
            };
            let project = project.clone();
            weak.update(cx, |workspace, cx| then(workspace, project, window, cx))
                .ok();
        });
    open(workspace, session, window, cx);
}

/// Opens a picker of `entries`; the picked one is written by `change` on the main thread.
fn pick_and_change(
    workspace: &mut Workspace,
    prompt: String,
    entries: Vec<ConversationEntry>,
    project: String,
    change: fn(&Path, &str, &ConversationEntry) -> String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let candidates = entries
        .into_iter()
        .map(|entry| Candidate::new(entry.label.clone(), entry))
        .collect();
    let weak = cx.entity().downgrade();
    let session = Session::completing_read(HOST, prompt)
        .source(Source::Fixed(candidates))
        .on_confirm(move |outcome, _, cx| {
            let Outcome::Candidate(value) = outcome else {
                return;
            };
            let Some(entry) = value.downcast_ref::<ConversationEntry>() else {
                return;
            };
            let entry = entry.clone();
            weak.update(cx, |workspace, cx| {
                let dir = connection::installed_dir(cx);
                let message = change(&dir, &project, &entry);
                show_toast(workspace, message, cx);
            })
            .ok();
        });
    open(workspace, session, window, cx);
}

/// `slack: allow channel`: a conversation picked for the active task's project.
pub(crate) fn allow_channel(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_project(workspace, window, cx, pick_to_allow);
}

fn pick_to_allow(
    workspace: &mut Workspace,
    project: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(service) = SlackService::global(cx) else {
        offer_connect(workspace, window, cx);
        return;
    };
    let entries = conversation_entries(service, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let result = entries.await;
        workspace
            .update_in(cx, |workspace, window, cx| match result {
                Err(error) => show_error(workspace, error.to_string(), window, cx),
                Ok(entries) => pick_and_change(
                    workspace,
                    format!("Allow for {project}: "),
                    entries,
                    project,
                    allow_in,
                    window,
                    cx,
                ),
            })
            .ok();
    })
    .detach();
}

/// `slack: disallow channel`: one of the conversations allowed for the active task's project.
pub(crate) fn disallow_channel(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_project(workspace, window, cx, pick_to_disallow);
}

fn pick_to_disallow(
    workspace: &mut Workspace,
    project: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let dir = connection::installed_dir(cx);
    let list = load_in(&dir, &project);
    if list.is_empty() {
        show_toast(
            workspace,
            format!("No conversation is allowed for {project}"),
            cx,
        );
        return;
    }
    let known = SlackService::global(cx)
        .map(|service| {
            let service = service.read(cx);
            service
                .cached_conversations()
                .map(|list| picker_entries(list, &service.user_names()))
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let entries = allowed_entries(&list, &names_in(&dir, &project), &known);
    pick_and_change(
        workspace,
        format!("Disallow for {project}: "),
        entries,
        project,
        disallow_in,
        window,
        cx,
    );
}
