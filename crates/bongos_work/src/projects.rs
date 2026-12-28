//! The handlers of the `project` actions: `new`, `set up`, `archive`, `unarchive` and
//! `open folder`, and [`create_quick`], which makes a project with every answer left at its
//! default. What needs no window (the create request, the locations record, old-format
//! creation) is in `projects_engine` and re-exported here.

use std::path::PathBuf;

use anyhow::anyhow;
use bongos_project_repo::{ProjectRepo, ProjectRepositorySettings, RepositoryLocations};
use bongos_work_model::commands::{self as model, NewProject};
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::rules::Place;
use bongos_work_model::slug::slugify;
use bongos_work_model::store::{Project, WorkTree};
use futures::StreamExt as _;
use gpui::{AppContext as _, AsyncApp, Context, Task, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::actions::project;
use crate::commands::{queue, ready, show_toast, submit, with_project};
use crate::focus::Focus;
use crate::modals::{self, Then};
use crate::{WorkStore, WorkStoreEvent};
// Every path into the engine items (`crate::projects::locations_path`, ...) keeps working.
pub use crate::projects_engine::*;

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &project::New, window, cx| new_project(w, window, cx))
        .register_action(|w, _: &project::SetUp, window, cx| set_up(w, window, cx))
        .register_action(|w, _: &project::Archive, window, cx| archive(w, true, window, cx))
        .register_action(|w, _: &project::Unarchive, window, cx| archive(w, false, window, cx))
        .register_action(|w, _: &project::OpenFolder, window, cx| open_folder(w, window, cx));
    crate::remove_commands::register(workspace);
}

/// A project as the Work tree shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    pub slug: String,
    pub title: String,
    /// `<the project's top group directory>/notes`. The path is known; the folder is made by the
    /// first note written there, so it may not exist yet.
    pub notes_dir: PathBuf,
}

impl ProjectRef {
    fn of(project: &Project) -> Self {
        Self {
            slug: project.slug.clone(),
            title: project
                .file
                .as_ref()
                .map_or_else(|| project.slug.clone(), |file| file.title.clone()),
            notes_dir: project.task.dir.join(NOTES_DIR),
        }
    }
}

/// The answers to the questions `project: new` asks after the name. It asks none yet; a question
/// added later adds its field here, its hint in [`RestAnswers::of`] and its write where the
/// answers are applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RestAnswers {}

impl RestAnswers {
    /// The current answers of `project`, the hints `project: set up` asks with.
    fn of(_project: &Project) -> Self {
        Self::default()
    }

    fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// Asks the questions of `project: new` that come after the name, each with its hint from
/// `hints`, then calls `then` with the project and the answers given (only those).
fn ask_rest(
    project: ProjectRef,
    _hints: RestAnswers,
    then: Then<(ProjectRef, RestAnswers)>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    then((project, RestAnswers::default()), workspace, window, cx)
}

fn new_project(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    new_project_then(
        Box::new(|project, workspace, window, cx| {
            // The project view, when installed, shows the project that was made.
            if let Some(land) = crate::focus::project_landing(cx) {
                let workspace = cx.entity();
                window.defer(cx, move |window, cx| {
                    land(&project.slug, &workspace, window, cx)
                });
            } else if ProjectRepositorySettings::get_global(cx).enabled {
                show_toast(workspace, format!("Created project {}", project.title), cx);
            }
        }),
        workspace,
        window,
        cx,
    );
}

/// `project: new`: asks for the name, creates the project, asks the rest, then calls `on_done`
/// with the project once the Work tree shows it. A cancelled question calls nothing; a failure
/// shows a toast and calls nothing.
pub fn new_project_then(
    on_done: Then<ProjectRef>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if ready(workspace, cx).is_none() {
        return;
    }
    modals::ask(
        workspace,
        "Name of the new project",
        "",
        false,
        Box::new(move |title, workspace, window, cx| {
            let created = create(title, false, workspace, window, cx);
            cx.spawn_in(window, async move |workspace, cx| {
                let created = created.await;
                workspace
                    .update_in(cx, |workspace, window, cx| match created {
                        Ok(project) => ask_rest(
                            project,
                            RestAnswers::default(),
                            // A new project has no answers to write yet beyond its name.
                            Box::new(move |(project, _), workspace, window, cx| {
                                on_done(project, workspace, window, cx)
                            }),
                            workspace,
                            window,
                            cx,
                        ),
                        // The project repository was made and opened, so say so even when the
                        // tree did not show it (Work turned off meanwhile, or a slow tree).
                        Err(CreateFailure::NotShown { title, .. })
                            if ProjectRepositorySettings::get_global(cx).enabled =>
                        {
                            show_toast(workspace, format!("Created project {}", title.trim()), cx)
                        }
                        Err(failure) => show_toast(workspace, failure.to_string(), cx),
                    })
                    .ok();
            })
            .detach();
        }),
        window,
        cx,
    );
}

/// Creates the project titled `title` with every answer at its default, on the path `project:
/// new` takes, and resolves once the Work tree shows the project, so its notes directory path is
/// known (the folder itself is made by the first note written). Refused when a project's title or slug already names it, before anything is made or
/// by the create itself when the name is taken in between. A failed create leaves nothing.
pub fn create_quick(
    title: String,
    workspace: &mut Workspace,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> Task<anyhow::Result<ProjectRef>> {
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    let Some(tree) = tree else {
        return Task::ready(Err(anyhow!("the Work tree is not loaded")));
    };
    if let Some(taken) = name_taken(&tree, &title) {
        return Task::ready(Err(anyhow!(taken)));
    }
    let created = create(title, true, workspace, window, cx);
    cx.background_spawn(async move { created.await.map_err(|failure| anyhow!(failure)) })
}

/// Why `title` cannot name a new project: a project's title is the same, ignoring case, or its
/// slug is the one `title` makes.
fn name_taken(tree: &WorkTree, title: &str) -> Option<String> {
    let title = title.trim();
    let slug = slugify(title).to_lowercase();
    let title_lower = title.to_lowercase();
    tree.projects
        .iter()
        .find(|project| {
            project.slug.to_lowercase() == slug
                || project
                    .file
                    .as_ref()
                    .is_some_and(|file| file.title.trim().to_lowercase() == title_lower)
        })
        .map(|project| format!("a project named {title} already exists ({})", project.slug))
}

/// Why a project was not made, or was made and not opened.
#[derive(Debug)]
enum CreateFailure {
    NotCreated(String),
    NotOpened { title: String, error: String },
    NotShown { title: String, error: String },
}

impl std::fmt::Display for CreateFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotCreated(error) => write!(f, "{error}"),
            Self::NotOpened { title, error } => {
                write!(f, "Created project {title}, but opening it failed: {error}")
            }
            Self::NotShown { title, error } => write!(
                f,
                "Created project {title}, but the Work tree does not show it: {error}"
            ),
        }
    }
}

impl std::error::Error for CreateFailure {}

/// Creates the project titled `title` the way `project: new` does: in a project repository
/// while `project_repository.enabled`, else in the old format. With `refuse_taken`, the old
/// format write refuses a name a project took since it was checked (a project repository's
/// create refuses a folder that exists).
fn create(
    title: String,
    refuse_taken: bool,
    workspace: &mut Workspace,
    window: &Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<ProjectRef, CreateFailure>> {
    if ProjectRepositorySettings::get_global(cx).enabled {
        return create_repository_project(title, cx);
    }
    let shown_title = title.trim().to_string();
    let write = queue(workspace, window, cx, move |tree, ctx| {
        if refuse_taken && let Some(taken) = name_taken(tree, &title) {
            return Err(taken);
        }
        model::project_new(
            tree,
            ctx,
            NewProject {
                title: title.clone(),
                ..NewProject::default()
            },
        )
    });
    let Some(write) = write else {
        return Task::ready(Err(CreateFailure::NotCreated(
            crate::WriteError::Off.to_string(),
        )));
    };
    cx.spawn(async move |_, cx| {
        let change = write
            .await
            .map_err(|error| CreateFailure::NotCreated(error.to_string()))?;
        let dir = change.dir;
        wait_for_project(cx, move |project| project.task.dir == dir)
            .await
            .map_err(|error| CreateFailure::NotShown {
                title: shown_title,
                error: format!("{error:#}"),
            })
    })
}

/// `project: new` while `project_repository.enabled`: makes the project folder with its
/// repository instead of an old-format project, then opens it.
fn create_repository_project(
    title: String,
    cx: &mut Context<Workspace>,
) -> Task<Result<ProjectRef, CreateFailure>> {
    let settings = ProjectRepositorySettings::get_global(cx).clone();
    let request = create_request(&settings, &title, Vec::new());
    let locations_path = locations_path(cx);
    let created = cx.background_spawn(async move {
        let mut locations = RepositoryLocations::load(locations_path)?;
        let repo = ProjectRepo::create(request, &mut locations).await?;
        anyhow::Ok(repo.location().clone())
    });
    cx.spawn(async move |_, cx| {
        let location = created
            .await
            .map_err(|error| CreateFailure::NotCreated(error.to_string()))?;
        let id = location.id.clone();
        crate::oneoffs::open_location(location, cx)
            .await
            .map_err(|error| CreateFailure::NotOpened {
                title: title.clone(),
                error: format!("{error:#}"),
            })?;
        wait_for_project(cx, move |project| {
            project.file.as_ref().and_then(|file| file.id.as_deref()) == Some(id.as_str())
        })
        .await
        .map_err(|error| CreateFailure::NotShown {
            title,
            error: format!("{error:#}"),
        })
    })
}

/// How long [`wait_for_project`] waits at most. It only guards against a hang: the wait ends on
/// its own when the project shows or the Work tree goes away.
const WAIT_HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(30);

/// Resolves with the first project of the Work tree that `matches`, once the tree shows one.
/// Fails when Work is turned off meanwhile (the tree is gone) or the project has not shown after
/// [`WAIT_HANG_GUARD`].
pub(crate) async fn wait_for_project(
    cx: &mut AsyncApp,
    matches: impl Fn(&Project) -> bool + 'static,
) -> anyhow::Result<ProjectRef> {
    use futures::FutureExt as _;
    let store = cx
        .update(|cx| WorkStore::global(cx))
        .ok_or_else(|| anyhow!("Work is off"))?;
    let (sender, mut changed) = futures::channel::mpsc::unbounded();
    let _subscription = cx.update(|cx| {
        cx.subscribe(&store, move |_, event: &WorkStoreEvent, _| {
            if matches!(event, WorkStoreEvent::Changed) {
                sender.unbounded_send(()).ok();
            }
        })
    });
    let mut guard = cx.background_executor().timer(WAIT_HANG_GUARD).fuse();
    loop {
        let tree = store.read_with(cx, |store, _| store.snapshot());
        let Some(tree) = tree else {
            anyhow::bail!("Work is off");
        };
        if let Some(found) = tree.projects.iter().find(|project| matches(project)) {
            return Ok(ProjectRef::of(found));
        }
        futures::select_biased! {
            next = changed.next() => {
                if next.is_none() {
                    anyhow::bail!("the Work tree stopped before it showed the project");
                }
            }
            _ = guard => anyhow::bail!("the Work tree did not show the project in time"),
        }
    }
}

/// `project: set up`: asks the rest of `project: new`'s questions about the focused project, or
/// one picked, and writes only the answers given, as an edit of that project.
fn set_up(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let focused = Focus::global(cx)
        .and_then(|focus| focus.read(cx).task_id().map(str::to_string))
        .and_then(|id| {
            Place::locate(&tree, &id)
                .ok()
                .and_then(|place| place.project.map(|project| project.slug.clone()))
        });
    match focused {
        Some(slug) => set_up_project(slug, workspace, window, cx),
        None => with_project(
            workspace,
            window,
            cx,
            "Set up which project?",
            "There is no project",
            |_| true,
            Box::new(set_up_project),
        ),
    }
}

fn set_up_project(
    slug: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let Some(project) = tree.projects.iter().find(|project| project.slug == slug) else {
        show_toast(workspace, format!("No project is named {slug}"), cx);
        return;
    };
    let hints = RestAnswers::of(project);
    ask_rest(
        ProjectRef::of(project),
        hints,
        Box::new(|(project, answers), workspace, _, cx| {
            if answers.is_empty() {
                show_toast(
                    workspace,
                    format!("Project {} has nothing more to set up", project.title),
                    cx,
                );
            }
        }),
        workspace,
        window,
        cx,
    );
}

fn archive(
    workspace: &mut Workspace,
    archive: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (placeholder, none) = if archive {
        ("Archive which project?", "There is no project to archive")
    } else {
        ("Unarchive which project?", "There is no archived project")
    };
    with_project(
        workspace,
        window,
        cx,
        placeholder,
        none,
        move |project| {
            project
                .file
                .as_ref()
                .is_some_and(|file| file.archived != archive)
        },
        Box::new(move |slug, workspace, window, cx| {
            submit(workspace, window, cx, move |tree, ctx| {
                if archive {
                    model::project_archive(tree, ctx, &slug)
                } else {
                    model::project_unarchive(tree, ctx, &slug)
                }
            })
        }),
    );
}

/// `project: attach repository`: adds `name` to the project `slug`.
pub fn attach_repository(
    workspace: &mut Workspace,
    slug: String,
    name: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let name = name.trim().to_string();
    submit(workspace, window, cx, move |tree, ctx| {
        model::project_attach_repository(tree, ctx, &slug, &name)
    });
}

/// `project: detach repository`: asks first (the default answer cancels), then removes `name`
/// from the project `slug`. Tasks keep their worktrees and no file is deleted.
pub fn detach_repository(
    workspace: &mut Workspace,
    slug: String,
    name: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let name = name.trim().to_string();
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let Some(project) = tree.projects.iter().find(|project| project.slug == slug) else {
        show_toast(workspace, format!("No project is named {slug}"), cx);
        return;
    };
    let title = project
        .file
        .as_ref()
        .map_or(slug.as_str(), |file| file.title.as_str());
    let (worktrees, inherited) = repository_task_counts(project, &name);
    let text = detach_confirm_text(title, &name, worktrees, inherited);
    modals::pick(
        workspace,
        text,
        vec!["Remove".to_string(), "Cancel".to_string()],
        1,
        Box::new(move |choice, workspace, window, cx| {
            if choice == 0 {
                submit(workspace, window, cx, move |tree, ctx| {
                    model::project_detach_repository(tree, ctx, &slug, &name)
                });
            }
        }),
        window,
        cx,
    );
}

/// For the tasks under `project` (its top group included): how many name the repository `name`
/// themselves (`repository` or `repositories`) and have a worktree set, and how many have no
/// repository of their own and so inherit it from the project, which must list it.
pub fn repository_task_counts(project: &Project, name: &str) -> (usize, usize) {
    let listed = project
        .file
        .as_ref()
        .is_some_and(|file| file.repositories.iter().any(|existing| existing == name));
    let mut worktrees = 0;
    let mut inherited = 0;
    for task in project.task.walk() {
        let Some(file) = &task.file else {
            continue;
        };
        let own = file.repository.is_some() || !file.repositories.is_empty();
        let names = if own {
            file.repository.as_deref() == Some(name)
                || file.repositories.iter().any(|existing| existing == name)
        } else {
            if listed {
                inherited += 1;
            }
            listed
        };
        if names && file.worktree.is_some() {
            worktrees += 1;
        }
    }
    (worktrees, inherited)
}

fn count_tasks(count: usize) -> String {
    if count == 1 {
        "1 task".to_string()
    } else {
        format!("{count} tasks")
    }
}

/// The question asked before a repository is detached. `worktrees` tasks keep their worktrees
/// there; `inherited` tasks take the repository from the project.
pub fn detach_confirm_text(title: &str, name: &str, worktrees: usize, inherited: usize) -> String {
    let mut text = format!("Remove {name} from {title}?");
    match worktrees {
        0 => {}
        1 => text.push_str(" 1 task has a worktree there; it keeps it."),
        count => text.push_str(&format!(
            " {} have worktrees there; they keep them.",
            count_tasks(count)
        )),
    }
    match inherited {
        0 => {}
        1 => text.push_str(" 1 task inherits it from the project."),
        count => text.push_str(&format!(
            " {} inherit it from the project.",
            count_tasks(count)
        )),
    }
    text.push_str(" Files are not deleted.");
    text
}

fn open_folder(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_project(
        workspace,
        window,
        cx,
        "Open the folder of which project?",
        "There is no project",
        |_| true,
        Box::new(|slug, workspace, _, cx| {
            let Some(dir) = ready(workspace, cx).and_then(|tree| {
                tree.projects
                    .iter()
                    .find(|project| project.slug == slug)
                    .map(|project| project.task.dir.clone())
            }) else {
                return;
            };
            let added = workspace.project().update(cx, |project, cx| {
                project.find_or_create_worktree(dir, true, cx)
            });
            cx.spawn(async move |workspace, cx| {
                if let Err(error) = added.await {
                    workspace
                        .update(cx, |workspace, cx| {
                            show_toast(workspace, format!("Could not open the folder: {error}"), cx)
                        })
                        .ok();
                }
            })
            .detach();
        }),
    );
}
