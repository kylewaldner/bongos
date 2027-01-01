//! The window-free half of the one-offs project (see `oneoffs`): finding it, making and opening
//! it for a one-off asked for without a window, and opening a project repository for this process
//! (every project of the record at startup, and each one made, added or converted while the app
//! runs). `oneoffs` re-exports everything here.
//!
//! A project opened here is registered with [`register_project_repo_following`], which registers
//! the built-in row chips through the hook `init` installs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use anyhow::Context as _;
use bongos_project_repo::{
    CreateRequest, Git, GitError, LoadedProject, Location, ProjectRepo, ProjectRepositorySettings,
    RepositoryLocations, StateEvent, StateHandle, definition_files_at,
};
use bongos_work_model::layout;
use bongos_work_model::store::{Project, WorkTree};
use gpui::{App, AppContext as _, AsyncApp, Global, Task};
use settings::Settings as _;
use util::ResultExt as _;

use crate::opening::{
    OpenCheck, OpenedProject, ProjectOpenCheck, ProjectOpener, ProjectOpening, open_as_writer,
};
use crate::project_repos::{
    forget_open_repo, open_repos, register_project_repo_following, seam_name, serve_now,
};
use crate::projects_engine::{create_request, locations_path};
use crate::registry_engine::{DefinitionWriters, ProjectSources};

/// Held while the one-offs project is looked up or made, so two one-offs asked for at once make
/// one project.
static ENSURING: LazyLock<futures::lock::Mutex<()>> =
    LazyLock::new(|| futures::lock::Mutex::new(()));

/// The project of `tree` that holds the one-offs: the project repository titled `title`.
#[doc(hidden)]
pub fn oneoffs_project<'a>(tree: &'a WorkTree, title: &str) -> Option<&'a Project> {
    tree.projects.iter().find(|project| {
        project.task.definition.is_some()
            && project
                .file
                .as_ref()
                .is_some_and(|file| file.title.trim() == title.trim())
    })
}

/// Why a new one-off is refused while project repositories are on: old-format one-offs in
/// `tree` are not converted yet. Converting them makes the one-offs project, so making it first
/// would leave them unconvertible.
#[doc(hidden)]
pub fn old_oneoffs_block(
    tree: &WorkTree,
    locations: Option<&RepositoryLocations>,
) -> Option<String> {
    let has_old = !tree.activities.is_empty();
    let dir = layout::oneoffs_dir(&tree.root);
    let converted = locations.is_some_and(|locations| locations.converted_from(&dir).is_some());
    (has_old && !converted).then(|| {
        format!(
            "the old one-offs in {} are not converted yet; convert them first with \
             project: convert, then make new one-offs",
            dir.display()
        )
    })
}

/// The location of the one-offs project `request` describes: the one the record at
/// `locations_path` already has in `request.folder`, else a project made now. Whether it was made.
#[doc(hidden)]
pub async fn ensure_oneoffs_project(
    request: CreateRequest,
    locations_path: &Path,
    find_git: impl FnOnce() -> Result<Git, GitError>,
) -> anyhow::Result<(Location, bool)> {
    let _held = ENSURING.lock().await;
    let mut locations = RepositoryLocations::load(locations_path)?;
    if let Some(known) = locations
        .locations()
        .iter()
        .find(|location| location.folder == request.folder)
    {
        return Ok((known.clone(), false));
    }
    let title = request.title.clone();
    let repo = ProjectRepo::create_with(request, &mut locations, find_git)
        .await
        .with_context(|| format!("making the project {title} for one-offs"))?;
    Ok((repo.location().clone(), true))
}

/// The top group id of the one-offs project titled `title` in `tree`, for a write that files a
/// one-off there.
pub fn oneoffs_project_top<'a>(tree: &'a WorkTree, title: &str) -> Option<&'a str> {
    oneoffs_project(tree, title).and_then(|project| project.task.id())
}

/// Where a one-off asked for without a window (the MCP server's `create_task`) goes: `None` while
/// project repositories are off (the old `oneoffs/` folder), else the title of the one-offs
/// project, which is made and opened first when `tree` does not have it yet. Refused while old
/// one-offs wait for conversion, as `task: new one-off` is.
pub fn ensure_oneoffs_project_headless(
    tree: &WorkTree,
    cx: &mut App,
) -> Task<anyhow::Result<Option<String>>> {
    let Some(settings) = ProjectRepositorySettings::try_get(cx)
        .filter(|settings| settings.enabled)
        .cloned()
    else {
        return Task::ready(Ok(None));
    };
    let locations_path = locations_path(cx);
    let locations = RepositoryLocations::load(&locations_path).log_err();
    if let Some(block) = old_oneoffs_block(tree, locations.as_ref()) {
        return Task::ready(Err(anyhow::anyhow!("new one-off: {block}")));
    }
    let title = settings.oneoffs_project.clone();
    if oneoffs_project(tree, &title).is_some() {
        return Task::ready(Ok(Some(title)));
    }
    let request = create_request(&settings, &title, Vec::new());
    cx.spawn(async move |cx| {
        let (location, _) = cx
            .background_spawn(async move {
                ensure_oneoffs_project(request, &locations_path, Git::locate).await
            })
            .await?;
        open_location(location, cx)
            .await
            .with_context(|| format!("opening the project {title} for one-offs"))?;
        Ok(Some(title))
    })
}

/// The registration of every project repository this process serves, by project id: dropping
/// one ends its refresh, its watch of master and its backups.
#[derive(Default)]
struct OpenedOneoffs(HashMap<String, Task<()>>);

impl Global for OpenedOneoffs {}

/// Opens the project repository at `location` for this process: its state writer, its definitions.
/// With a `check`, the files of `definitions/` at the commit it shows are read from git and
/// judged by it once loaded; a refusal ends the open with its reason, and the state store is let
/// go with the half-opened project.
#[doc(hidden)]
pub async fn load_location(
    location: Location,
    backup: bongos_project_repo::BackupOptions,
    opener: Option<ProjectOpener>,
    check: Option<OpenCheck>,
    hooks: Arc<bongos_project_repo::ProjectHooks>,
) -> anyhow::Result<Opened> {
    let git = Git::locate()?;
    let opened = match opener {
        Some(opener) => opener(&location)?,
        None => open_as_writer(&location, &hooks)?,
    };
    let checked_with = check.map(|check| (check, git.clone(), location.repository.clone()));
    let (repo, changes) = match opened {
        OpenedProject::Writer(writer) => (
            ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer)),
            None,
        ),
        OpenedProject::Client {
            reader,
            sink,
            changes,
        } => {
            let repo =
                ProjectRepo::new(location, git).with_state(StateHandle::Reader(Arc::new(reader)));
            repo.replace_sink(sink);
            (repo, changes)
        }
    };
    repo.set_backup_options(backup);
    let loaded = LoadedProject::new(repo);
    loaded.load().await?;
    if let Some((check, git, repository)) = checked_with {
        let commit = loaded
            .commit()
            .context("the project loaded no commit to check")?;
        let files = definition_files_at(&git, &repository, &commit.0, &check.limits).await?;
        (check.check)(&files).map_err(|refusal| anyhow::anyhow!(refusal))?;
    }
    anyhow::Ok(Opened { loaded, changes })
}

/// A project opened and loaded, with the changes another process's writer reports.
#[doc(hidden)]
pub struct Opened {
    loaded: Arc<LoadedProject>,
    changes: Option<futures::channel::mpsc::UnboundedReceiver<StateEvent>>,
}

/// Opens the project repository at `location` and serves it in the Work view, unless this
/// process already has it open. A project made, added or converted while the app runs, and every
/// project of the record at startup, goes through here.
#[doc(hidden)]
pub async fn open_location(location: Location, cx: &mut AsyncApp) -> anyhow::Result<()> {
    let open = cx.update(|cx| {
        open_repos(cx)
            .iter()
            .any(|loaded| loaded.repo().location().id == location.id)
    });
    if open {
        return Ok(());
    }
    let backup = cx.update(|cx| ProjectRepositorySettings::get_global(cx).backup_options());
    let opener = cx.update(|cx| ProjectOpening::opener(cx));
    let check = cx.update(|cx| ProjectOpenCheck::get(cx));
    let hooks = cx.update(|cx| bongos_project_repo::project_hooks(cx).unwrap_or_default());
    let id = location.id.clone();
    let loaded = cx
        .background_spawn(
            async move { load_location(location, backup, opener, check, hooks).await },
        )
        .await?;
    // Another open of this location may have been served while this one loaded.
    cx.update(|cx| {
        let served = open_repos(cx)
            .iter()
            .any(|opened| opened.repo().location().id == id);
        if !served {
            serve(loaded, cx);
        }
    });
    Ok(())
}

/// Opens every project repository of the record at `locations_path`, once at startup while
/// project repositories are on. One that cannot be opened is logged and left out.
#[doc(hidden)]
pub async fn open_known_projects(locations_path: PathBuf, cx: &mut AsyncApp) {
    if !cx.update(|cx| ProjectRepositorySettings::get_global(cx).enabled) {
        return;
    }
    let locations = cx
        .background_spawn(async move { RepositoryLocations::load(locations_path) })
        .await
        .log_err();
    for location in locations.iter().flat_map(|locations| locations.locations()) {
        open_location(location.clone(), cx).await.log_err();
    }
}

/// Serves `loaded` in the Work view at once and keeps it registered.
#[doc(hidden)]
pub fn serve(opened: Opened, cx: &mut App) {
    let Opened { loaded, changes } = opened;
    // Before anything reads the project: the served hook of [`ProjectOpening`] opens the
    // project's authority system, which is found in the hooks the engine installed, not in the
    // empty ones a repository starts with.
    loaded.repo().use_installed_hooks(cx);
    serve_now(&loaded, cx);
    ProjectOpening::served(&loaded, cx);
    let id = loaded.repo().location().id.clone();
    let registration = register_project_repo_following(loaded, changes, cx);
    cx.default_global::<OpenedOneoffs>()
        .0
        .insert(id, registration);
}

/// What [`close_project`] did: the location of the project it stopped serving, to reopen it with
/// [`reopen_project`]; `None` when the project was not open here, and nothing changed.
#[derive(Clone, Debug)]
pub struct Closed {
    pub location: Option<Location>,
}

/// Stops serving the project `id` in this process, in memory only (a restart opens it again from
/// the record). In order: its source and writer leave the seams, so the Work view and every write
/// lose it; its registration is dropped, which ends its refresh, its watch of master and its
/// backups; it leaves the open repositories; the closed hook of [`ProjectOpening`] takes down
/// what serving set up; a backup beat already running finishes; only then is its state writer
/// released, so nothing
/// of this process still writes when `host.lock` is unlocked. A landing or a write still in
/// flight is refused by the released writer. A project that is not open is left alone.
pub fn close_project(id: &str, cx: &mut App) -> Task<anyhow::Result<Closed>> {
    let Some(loaded) = open_repos(cx)
        .into_iter()
        .find(|loaded| loaded.repo().location().id == id)
    else {
        return Task::ready(Ok(Closed { location: None }));
    };
    let name = seam_name(&loaded);
    ProjectSources::remove(&name, cx);
    DefinitionWriters::remove(&name, cx);
    drop(cx.default_global::<OpenedOneoffs>().0.remove(id));
    forget_open_repo(id, cx);
    // What serving set up (an engine host announcing this process, the checks' access) goes
    // before the writer is released, so nothing here still claims the project after.
    ProjectOpening::closed(id, cx);
    let repo = loaded.repo().clone();
    drop(loaded);
    // Stopped here too, as the registration's own stop may only run once its task is dropped.
    repo.stop_backups();
    cx.background_spawn(async move {
        // A beat of the backup timer already running finishes before the writer goes.
        repo.backup_tick_finished().await;
        if let Some(writer) = repo.state().and_then(|state| state.writer()) {
            writer.release();
        }
        Ok(Closed {
            location: Some(repo.location().clone()),
        })
    })
}

/// Serves the project at `location` again after [`close_project`], through [`open_location`]. A
/// failure is logged and returned; the project stays in the record, not opened.
pub fn reopen_project(location: Location, cx: &mut App) -> Task<anyhow::Result<()>> {
    cx.spawn(async move |cx| {
        let id = location.id.clone();
        let opened = open_location(location, cx)
            .await
            .with_context(|| format!("reopening the project {id}"));
        if let Err(error) = &opened {
            log::error!("{error:#}");
        }
        opened
    })
}

#[cfg(test)]
#[path = "oneoffs_engine_tests.rs"]
mod tests;
