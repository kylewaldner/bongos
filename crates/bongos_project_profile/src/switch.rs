//! `project profile: switch` (D12): makes another profile of the project the active one on this
//! machine by setting the pointer, and nothing else.
//!
//! - It picks a slug among master's profiles and the ones installed here.
//! - It is refused while any lane of the project is running or waiting ("3 lanes are running;
//!   stop them first (lanes: stop)"): the active profile gives the lanes their values.
//! - It sets the pointer (one `write_atomic` file) and the `active` key the snapshot exporter
//!   reads, and says "not installed here" when the slug has no install record on this machine.
//!   It installs and uninstalls nothing.

use std::sync::Arc;

use bongos_project_repo::StateWriter;
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Context, Task, Window};
use workspace::Workspace;

use crate::exporter::{ACTIVE_KEY, KV_NAMESPACE};
use crate::installed_view::{location_of, uninstall_context};
use crate::lane_source::ProfileLaneSource;
use crate::store::{Store, is_slug};
use crate::uninstall::LaneCheck;

pub fn init(_cx: &mut App) {}

/// What a switch to a slug with no install record on this machine says (PRD 42).
pub const NOT_INSTALLED: &str = "not installed here";

/// "3 lanes are running; stop them first (lanes: stop)"; `None` when no lane runs.
pub fn lanes_running_text(lanes: usize) -> Option<String> {
    match lanes {
        0 => None,
        1 => Some("1 lane is running; stop it first (lanes: stop)".to_string()),
        lanes => Some(format!(
            "{lanes} lanes are running; stop them first (lanes: stop)"
        )),
    }
}

/// What a switch runs with.
pub struct SwitchContext {
    pub store: Store,
    pub project: String,
    pub lanes: LaneCheck,
    /// The project's state writer, for the `active` key the snapshot exporter reads.
    pub writer: Option<Arc<StateWriter>>,
    pub now: DateTime<Utc>,
}

/// Makes `slug` the active profile of the project: refused for a name that is not a slug and
/// while a lane runs; otherwise sets the pointer and answers what to tell the person. Blocks on
/// the file system: callers run it off the main thread.
pub fn run(cx: &SwitchContext, slug: &str) -> Result<String, String> {
    if !is_slug(slug) {
        return Err(format!("`{slug}` is not a profile name"));
    }
    let busy = cx
        .lanes
        .busy_lanes()
        .map_err(|error| format!("the lanes' state cannot be read: {error:#}"))?;
    if let Some(refusal) = lanes_running_text(busy) {
        return Err(refusal);
    }
    let installed = cx
        .store
        .read_manifest(&cx.project, slug)
        .map_err(|error| format!("{error:#}"))?
        .is_some();
    cx.store
        .write_pointer(&cx.project, slug, cx.now)
        .map_err(|error| format!("{error:#}"))?;
    export_active(cx, slug);
    Ok(if installed {
        format!("Project profile {slug} is active")
    } else {
        format!("Project profile {slug} is active; {NOT_INSTALLED}")
    })
}

/// Writes the active slug to the key the snapshot exporter reads. Names only.
fn export_active(cx: &SwitchContext, slug: &str) {
    let Some(writer) = &cx.writer else {
        return;
    };
    let written = writer.transact(|tx| {
        tx.kv(KV_NAMESPACE)
            .put(ACTIVE_KEY, toml::Value::String(slug.to_string()))
    });
    if let Err(error) = written {
        log::warn!(
            "project profile: the active profile of {} could not be recorded: {error:#}",
            cx.project
        );
    }
}

/// The switch of `project` to `slug` in this process, run off the main thread.
pub(crate) fn switch_in(
    source: &ProfileLaneSource,
    project: &str,
    slug: String,
    cx: &App,
) -> Task<Result<String, String>> {
    let base = uninstall_context(source, project, project, "", location_of(project, cx), cx);
    let context = SwitchContext {
        store: base.store,
        project: base.project,
        lanes: base.lanes,
        writer: base.writer,
        now: source.profiles().now(),
    };
    cx.background_spawn(async move { run(&context, &slug) })
}

/// `project profile: switch` for `project`: picks a slug among master's profiles and the ones
/// installed here, then switches to it and says how it went in a toast.
pub(crate) fn switch_command(
    source: ProfileLaneSource,
    project: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let repos = source.repos().clone();
    let store = source.profiles().store().clone();
    cx.spawn_in(window, async move |workspace, cx| {
        let commit = {
            let project = project.clone();
            cx.background_spawn(async move { repos.verified_commit(&project) })
                .await
        };
        let mut slugs: Vec<(String, Option<String>)> = Vec::new();
        if let Some(commit) = commit
            && let Ok(loading) = cx.update(|_, cx| source.load_commit(&project, &commit, cx))
            && let Some(at) = loading.await
        {
            for (slug, profile) in &at.profiles {
                slugs.push((slug.clone(), Some(profile.name.clone())));
            }
        }
        let (installed, active): (Vec<String>, Option<String>) = {
            let project = project.clone();
            cx.background_spawn(async move {
                let installed = store
                    .installed_in(&project)
                    .into_iter()
                    .map(|installed| installed.slug)
                    .collect();
                let active = store
                    .read_pointer(&project)
                    .ok()
                    .flatten()
                    .map(|pointer| pointer.active);
                (installed, active)
            })
            .await
        };
        for slug in &installed {
            if !slugs.iter().any(|(listed, _)| listed == slug) {
                slugs.push((slug.clone(), None));
            }
        }
        if slugs.is_empty() {
            workspace
                .update(cx, |workspace, cx| {
                    crate::actions::show_toast(
                        workspace,
                        "The project has no project profile to switch to",
                        cx,
                    )
                })
                .ok();
            return;
        }
        let labels: Vec<String> = slugs
            .iter()
            .map(|(slug, name)| {
                let mut label = match name {
                    Some(name) => format!("{name} ({slug})"),
                    None => format!("{slug} (not on master)"),
                };
                if active.as_deref() == Some(slug.as_str()) {
                    label.push_str(" (active)");
                }
                if !installed.contains(slug) {
                    label.push_str(&format!(" ({NOT_INSTALLED})"));
                }
                label
            })
            .collect();
        let slugs: Vec<String> = slugs.into_iter().map(|(slug, _)| slug).collect();
        workspace
            .update_in(cx, |workspace, window, cx| {
                bongos_work::pick(
                    workspace,
                    "Switch to which project profile",
                    labels,
                    0,
                    Box::new(move |index, _workspace, window, cx| {
                        let Some(slug) = slugs.get(index).cloned() else {
                            return;
                        };
                        let switching = switch_in(&source, &project, slug, cx);
                        cx.spawn_in(window, async move |workspace, cx| {
                            let message = match switching.await {
                                Ok(message) => message,
                                Err(why) => format!("Project profile not switched: {why}"),
                            };
                            workspace
                                .update(cx, |workspace, cx| {
                                    crate::actions::show_toast(workspace, &message, cx)
                                })
                                .ok();
                        })
                        .detach();
                    }),
                    window,
                    cx,
                );
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
#[path = "switch_tests.rs"]
mod tests;
