//! What an uninstall runs with and which profile it is about, with no window in it: the context
//! built from this process's project profile state, the target prepared off the main thread, and
//! the choice of which installed profile of a project to uninstall.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use bongos_project_repo::{Location, RepositoryLocations};
use gpui::App;
use settings::Settings as _;

use crate::install::stamp;
use crate::install_review::UninstallTarget;
use crate::lane_source::ProfileLaneSource;
use crate::profile_settings::ProjectProfileSettings;
use crate::store::Store;
use crate::uninstall::{LaneCheck, UninstallContext, no_manifest_text, plan_here, review_text};

/// Where `project` is on this machine, from the record of project locations.
pub fn location_of(project: &str, cx: &App) -> Option<Location> {
    cx.try_global::<RepositoryLocations>()
        .and_then(|locations| locations.location(project).cloned())
}

/// What an uninstall of `slug` of `project` runs with, in this window's process.
pub fn uninstall_context(
    source: &ProfileLaneSource,
    project: &str,
    project_name: &str,
    slug: &str,
    location: Option<Location>,
    cx: &App,
) -> UninstallContext {
    // The default of `project_profile.command_timeout_seconds` when the settings are not
    // registered.
    let command_timeout = ProjectProfileSettings::try_get(cx)
        .map_or(Duration::from_secs(3600), |settings| {
            settings.command_timeout
        });
    let repos = source.repos().clone();
    let profiles = source.profiles().clone();
    let writer = repos.writer(project);
    let host_project = project.to_string();
    UninstallContext {
        store: profiles.store().clone(),
        project: project.to_string(),
        project_name: project_name.to_string(),
        slug: slug.to_string(),
        runner: source.scheduler(),
        command_timeout,
        lanes: LaneCheck {
            writer: writer.clone(),
            location,
            host_live: Arc::new(move |host| repos.host_live(&host_project, host)),
        },
        writer,
        now: Arc::new(move || profiles.now()),
    }
}

/// Makes the uninstall view's target for `context` off the main thread: the plan as the machine
/// is now and its text, or the text with no install record.
pub fn prepare_uninstall(
    context: UninstallContext,
    master_paths: BTreeSet<String>,
    profiles: crate::profiles::ProjectProfiles,
) -> UninstallTarget {
    let now = stamp((context.now)());
    let planned = plan_here(&context.store, &context.project, &context.slug, &now);
    let (lines, text) = match planned {
        Ok(Some(lines)) => {
            let text = review_text(&context.project_name, &context.slug, &lines);
            (Some(lines), text)
        }
        Ok(None) => (
            None,
            no_manifest_text(&context.project_name, Some(&context.slug), &master_paths),
        ),
        Err(error) => {
            let text = format!(
                "Uninstall project profile {} of project {}\n\nThe install record cannot be \
                 read: {error:#}\nNothing was removed.\n\nKeys: q: close\n",
                context.slug, context.project_name
            );
            (None, text)
        }
    };
    UninstallTarget {
        context: Arc::new(context),
        lines,
        text,
        profiles,
    }
}

/// Which profile of a project an uninstall is about.
pub struct Chosen {
    /// The slug: an installed one (the given one, else the active one, else the first), else the
    /// pointer's.
    pub slug: Option<String>,
    /// The project name its manifest records; `None` with no manifest.
    pub manifest_name: Option<String>,
}

pub fn choose(store: &Store, project: &str, slug: Option<String>) -> Chosen {
    let installed = store.installed_in(project);
    let pointer = store
        .read_pointer(project)
        .ok()
        .flatten()
        .map(|pointer| pointer.active);
    let wanted = slug.or_else(|| {
        pointer
            .clone()
            .filter(|active| installed.iter().any(|installed| &installed.slug == active))
    });
    let found = match &wanted {
        Some(wanted) => installed.iter().find(|installed| &installed.slug == wanted),
        None => installed.first(),
    };
    match found {
        Some(installed) => Chosen {
            slug: Some(installed.slug.clone()),
            manifest_name: Some(
                installed
                    .manifest
                    .as_ref()
                    .map(|manifest| manifest.project_name.clone())
                    .unwrap_or_else(|_| project.to_string()),
            ),
        },
        None => Chosen {
            slug: wanted.or(pointer),
            manifest_name: None,
        },
    }
}
