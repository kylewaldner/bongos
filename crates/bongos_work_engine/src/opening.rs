//! How this process opens a project's state: by default it takes the project's writer, but the
//! app may install an opener that attaches to another process's writer instead (a second window
//! of the same project), and a hook that runs once the project is served.

use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use bongos_definitions_check_model::DefinitionFiles;
use bongos_project_repo::{
    LoadedProject, Location, ProjectHooks, ProjectRepositorySettings, StateEvent, StateReader,
    StateSink, StateStore, StateWriter,
};
use bongos_project_repo_model::checks::SizeLimits;
use futures::channel::mpsc;
use gpui::{App, Global};
use settings::Settings as _;

/// A project's state as an opener opened it.
pub enum OpenedProject {
    /// This process holds the project's writer.
    Writer(Arc<StateWriter>),
    /// Another process holds it: reads go to `reader`, writes through `sink`, and `changes`
    /// carries what the writer reports as changed.
    Client {
        reader: StateReader,
        sink: Arc<dyn StateSink>,
        changes: Option<mpsc::UnboundedReceiver<StateEvent>>,
    },
}

/// Opens the state of the project at a location. Runs on a background thread.
pub type ProjectOpener = Arc<dyn Fn(&Location) -> Result<OpenedProject> + Send + Sync>;

/// Runs once a project's repository is served in this process, with how it was opened.
pub type ProjectServed = Rc<dyn Fn(&Arc<LoadedProject>, &mut App)>;

/// Runs when this process closes a served project, with its id, before its writer is released:
/// what [`ProjectServed`] set up for it is taken down here.
pub type ProjectClosed = Rc<dyn Fn(&str, &mut App)>;

/// The app's way of opening and then serving a project's state.
#[derive(Clone)]
pub struct ProjectOpening {
    pub opener: ProjectOpener,
    pub served: Option<ProjectServed>,
    pub closed: Option<ProjectClosed>,
}

impl Global for ProjectOpening {}

impl ProjectOpening {
    /// Makes this the way every project opens from now on.
    pub fn install(opener: ProjectOpener, served: Option<ProjectServed>, cx: &mut App) {
        cx.set_global(Self {
            opener,
            served,
            closed: None,
        });
    }

    /// Makes `closed` run whenever a project served here is closed. Call after [`Self::install`].
    pub fn install_closed(closed: ProjectClosed, cx: &mut App) {
        if let Some(opening) = cx.try_global::<Self>().cloned() {
            cx.set_global(Self {
                closed: Some(closed),
                ..opening
            });
        }
    }

    /// Runs the installed closed hook for the project `id`, if there is one.
    pub fn closed(id: &str, cx: &mut App) {
        let closed = cx
            .try_global::<Self>()
            .and_then(|opening| opening.closed.clone());
        if let Some(closed) = closed {
            closed(id, cx);
        }
    }

    pub fn opener(cx: &App) -> Option<ProjectOpener> {
        cx.try_global::<Self>()
            .map(|opening| opening.opener.clone())
    }

    pub fn served(loaded: &Arc<LoadedProject>, cx: &mut App) {
        let served = cx
            .try_global::<Self>()
            .and_then(|opening| opening.served.clone());
        if let Some(served) = served {
            served(loaded, cx);
        }
    }
}

/// Judges the files of `definitions/` at the commit a project shows as it opens: `Err` with the
/// reason refuses the open. Runs on a background thread.
pub type ProjectOpenCheckFn = Arc<dyn Fn(&DefinitionFiles) -> Result<(), String> + Send + Sync>;

/// A check an open runs, with the size limits the files it reads are held to.
#[derive(Clone)]
pub struct OpenCheck {
    pub check: ProjectOpenCheckFn,
    pub limits: SizeLimits,
}

/// The app's check of a project's definitions at open, when one is installed. With none, a
/// project opens as it always did.
#[derive(Clone)]
pub struct ProjectOpenCheck(pub ProjectOpenCheckFn);

impl Global for ProjectOpenCheck {}

impl ProjectOpenCheck {
    /// Makes `check` run on every project that opens from now on.
    pub fn install(check: ProjectOpenCheckFn, cx: &mut App) {
        cx.set_global(Self(check));
    }

    /// Takes the installed check away: projects open without one again.
    pub fn remove(cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.remove_global::<Self>();
        }
    }

    /// The installed check with the size limits of the project repository settings.
    pub fn get(cx: &App) -> Option<OpenCheck> {
        let check = cx.try_global::<Self>()?.0.clone();
        let limits = match ProjectRepositorySettings::try_get(cx) {
            Some(settings) => SizeLimits {
                text_file_limit_bytes: settings.text_file_limit_bytes,
                image_limit_bytes: settings.image_limit_bytes,
            },
            None => SizeLimits::default(),
        };
        Some(OpenCheck { check, limits })
    }
}

/// Opens `location` as the process's writer, running the state apply hooks of `hooks`.
pub fn open_as_writer(location: &Location, hooks: &ProjectHooks) -> Result<OpenedProject> {
    Ok(OpenedProject::Writer(Arc::new(
        StateStore::open_writer_with_hooks(location, &hooks.state_apply_hooks)?,
    )))
}
