//! `project profile: switch`: the picker of the profile to switch to and the toast with how it went.

use bongos_project_profile::lane_source::ProfileLaneSource;
use bongos_project_profile::switch::{NOT_INSTALLED, switch_in};
use gpui::{AppContext as _, Context, Window};
use workspace::Workspace;

/// `project profile: switch` for `project`: picks a slug among master's profiles and the ones
/// installed here, then switches to it and says how it went in a toast.
pub fn switch_command(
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
