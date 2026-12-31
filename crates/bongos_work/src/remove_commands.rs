//! `project: remove`: shows what removing a registered project deletes and keeps in a read-only
//! buffer, asks with a list (a Cancel first, two boxes for the repository and the task files, then
//! Remove, and Remove and discard when every refusal may be overridden), and removes the project:
//! this window lets go of it first, then the engine deletes it, and a failure that left its state
//! as it was serves the project again.
//!
//! The listing and the removal run on a background task. A project is removed once at a time in
//! this window: a second `project: remove` on it is refused until the first has ended, however it
//! ended.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::anyhow;
use bongos_project_repo::{
    Git, Location, ProjectHooks, ProjectRepositorySettings, Refusal, RemoveFacts, RemovePlan,
    RemoveReport, RemoveRequest, RepositoryLocations, execute_removal, fingerprint, plan_removal,
    project_hooks, render_listing, render_report,
};
use bongos_project_repo_model::removal::tombstone_of;
use bongos_work_model::rules::Place;
use bongos_work_model::store::WorkTree;
use editor::Editor;
use gpui::{App, AppContext as _, Context, Global, Task, TaskExt as _, WeakEntity, Window};
use language::Capability;
use settings::Settings as _;
use util::ResultExt as _;
use workspace::Workspace;

use crate::actions::project;
use crate::close::{close_project_here, unsaved_under};
use crate::commands::{ready, show_toast};
use crate::focus::Focus;
use crate::modals;
use crate::projects_engine::locations_path;
use crate::text_views::open_read_only_text;
use crate::view::{COULD_NOT_OPEN, FOLDER_MISSING, NotOpened, REMOVAL_INTERRUPTED};
use crate::{WorkStore, reopen_project};

const CANCEL: usize = 0;
const DELETE_REPOSITORY: usize = 1;
const DELETE_FILES: usize = 2;
const REMOVE: usize = 3;
const REMOVE_AND_DISCARD: usize = 4;

pub fn register(workspace: &mut Workspace) {
    workspace.register_action(|w, _: &project::Remove, window, cx| remove(w, window, cx));
}

/// The projects (by id) a remove is running on in this window.
#[derive(Default)]
struct InFlight(Rc<RefCell<HashSet<String>>>);

impl Global for InFlight {}

/// The projects (by id) a remove is running on in this window, from its listing until it ended.
pub(crate) fn being_removed(cx: &App) -> HashSet<String> {
    cx.try_global::<InFlight>()
        .map(|in_flight| in_flight.0.borrow().clone())
        .unwrap_or_default()
}

/// The claim on a project for the length of its remove; dropping it, however the remove ended
/// (done, refused, failed, cancelled, or the list closed), lets the next one start.
struct RemovalGuard {
    id: String,
    set: Rc<RefCell<HashSet<String>>>,
}

impl RemovalGuard {
    /// `None` when a remove of the project is running already.
    fn take(id: &str, cx: &mut App) -> Option<Self> {
        let set = cx.default_global::<InFlight>().0.clone();
        if !set.borrow_mut().insert(id.to_string()) {
            return None;
        }
        Some(Self {
            id: id.to_string(),
            set,
        })
    }
}

impl Drop for RemovalGuard {
    fn drop(&mut self) {
        self.set.borrow_mut().remove(&self.id);
    }
}

/// A remove being asked: what was asked for, the plan shown for it, and the buffer showing it.
struct Removal {
    request: RemoveRequest,
    plan: RemovePlan,
    listing: WeakEntity<Editor>,
    _guard: RemovalGuard,
}

impl Removal {
    /// Whether the plan has refusals and a remove with `discard` goes ahead past every one.
    fn discard_offered(&self) -> bool {
        !self.plan.refusals.is_empty() && self.plan.refusals.iter().all(Refusal::overridable)
    }

    /// The rows of the list: Cancel first, the two boxes, Remove, and Remove and discard.
    fn rows(&self) -> Vec<String> {
        let answer = |on: bool| if on { "yes" } else { "no" };
        let mut rows = vec![
            "Cancel".to_string(),
            format!(
                "Delete repository: {}",
                answer(self.request.delete_repository)
            ),
            format!("Delete task files: {}", answer(self.request.delete_files)),
            "Remove".to_string(),
        ];
        if self.discard_offered() {
            rows.push("Remove and discard".to_string());
        }
        rows
    }
}

/// The folders of a project that a window may be showing something of.
fn project_paths(location: &Location) -> Vec<PathBuf> {
    vec![
        location.folder.clone(),
        location.repository.clone(),
        location.working_copies.clone(),
        location.files.clone(),
        location.state.clone(),
    ]
}

/// The facts of this machine for a remove, read from the record at `locations_path`.
fn facts_of(locations_path: &PathBuf, hooks: Arc<ProjectHooks>) -> anyhow::Result<RemoveFacts> {
    let locations = RepositoryLocations::load(locations_path)?;
    let git = Git::locate()?;
    Ok(RemoveFacts::machine(locations, git, hooks))
}

/// The plan of `request` as shown, made on a background task and fitted to this window: the
/// files of the project with unsaved changes in a buffer refuse it, and the holder of the
/// project's lock that is this process (the window's own writer) is not in the way of its own
/// remove, which lets the writer go first. It is planned as a discarding remove, so the listing
/// names what a discard loses and its fingerprint covers that; [`acted_on`] fits it to the remove
/// that is asked for.
fn plan_of(
    request: RemoveRequest,
    locations_path: PathBuf,
    oneoffs_title: String,
    cx: &App,
) -> Task<anyhow::Result<RemovePlan>> {
    let hooks = project_hooks(cx).unwrap_or_default();
    cx.spawn(async move |cx| {
        let id = request.project_id.clone();
        let path = locations_path.clone();
        let location = cx
            .background_executor()
            .spawn(
                async move { anyhow::Ok(RepositoryLocations::load(&path)?.location(&id).cloned()) },
            )
            .await?;
        let unsaved = match location {
            Some(location) => cx.update(|cx| unsaved_under(&project_paths(&location), cx)),
            None => Vec::new(),
        };
        cx.background_executor()
            .spawn(plan_with(
                request,
                locations_path,
                oneoffs_title,
                unsaved,
                hooks,
            ))
            .await
    })
}

/// The plan of [`plan_of`], made with the files of the project that have unsaved changes.
async fn plan_with(
    request: RemoveRequest,
    locations_path: PathBuf,
    oneoffs_title: String,
    unsaved: Vec<PathBuf>,
    hooks: Arc<ProjectHooks>,
) -> anyhow::Result<RemovePlan> {
    let mut facts = facts_of(&locations_path, hooks)?;
    facts.unsaved = unsaved;
    let request = RemoveRequest {
        discard: true,
        ..request
    };
    let mut plan = plan_removal(&request, &facts).await?;
    let me = std::process::id();
    plan.refusals.retain(
        |refusal| !matches!(refusal, Refusal::LiveHost { pid, window: false } if *pid == me),
    );
    plan.fingerprint = fingerprint(&plan.parts, &plan.refusals, &plan.lost);
    plan.oneoffs = plan.title.trim() == oneoffs_title;
    Ok(plan)
}

/// The shown `plan` fitted to the remove of `request`: a remove that does not discard loses
/// nothing, so its plan names nothing lost, as the engine plans it again.
fn acted_on(plan: &RemovePlan, request: &RemoveRequest) -> RemovePlan {
    let mut plan = plan.clone();
    if !request.discard {
        plan.lost.clear();
        plan.fingerprint = fingerprint(&plan.parts, &plan.refusals, &plan.lost);
    }
    plan
}

/// The files the unsaved-buffer refusals of `plan` name.
fn unsaved_of(plan: &RemovePlan) -> Vec<PathBuf> {
    plan.refusals
        .iter()
        .filter_map(|refusal| match refusal {
            Refusal::UnsavedBuffer(path) => Some(path.clone()),
            _ => None,
        })
        .collect()
}

fn oneoffs_title(cx: &App) -> String {
    ProjectRepositorySettings::try_get(cx)
        .map(|settings| settings.oneoffs_project.clone())
        .unwrap_or_default()
}

/// Replaces the text of the listing buffer.
fn set_listing(listing: &WeakEntity<Editor>, text: String, cx: &mut App) {
    let Some(listing) = listing.upgrade() else {
        return;
    };
    let Some(buffer) = listing.read(cx).buffer().read(cx).as_singleton() else {
        return;
    };
    buffer.update(cx, |buffer, cx| {
        buffer.set_capability(Capability::ReadWrite, cx);
        buffer.set_text(text, cx);
        buffer.set_capability(Capability::ReadOnly, cx);
    });
}

fn remove(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let focused = Focus::global(cx)
        .and_then(|focus| focus.read(cx).task_id().map(str::to_string))
        .and_then(|id| {
            Place::locate(&tree, &id).ok().and_then(|place| {
                place
                    .project
                    .and_then(|project| project.file.as_ref()?.id.clone())
            })
        });
    match focused {
        Some(id) => start(id, workspace, window, cx),
        None => pick_project(window, cx),
    }
}

/// Asks which of the projects in the record to remove: each by its title while the Work tree
/// shows it, else (a stale or interrupted entry) by its id.
fn pick_project(window: &mut Window, cx: &mut Context<Workspace>) {
    let path = locations_path(cx);
    let tree = WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
    let open_ids = open_ids_of(tree.as_deref());
    let removing = being_removed(cx);
    let loading = cx.background_spawn(async move {
        let locations = RepositoryLocations::load(path)?;
        let not_opened = not_opened_of(&locations, &open_ids, &removing);
        Ok::<_, bongos_project_repo::LocationError>((locations, not_opened))
    });
    cx.spawn_in(window, async move |workspace, cx| {
        let loaded = loading.await;
        workspace
            .update_in(cx, |workspace, window, cx| {
                let (locations, not_opened) = match loaded {
                    Ok(loaded) => loaded,
                    Err(error) => {
                        show_toast(workspace, format!("Remove: {error}"), cx);
                        return;
                    }
                };
                let (ids, labels): (Vec<String>, Vec<String>) = locations
                    .locations()
                    .iter()
                    .map(|location| {
                        let title = tree.as_ref().and_then(|tree| {
                            tree.projects.iter().find_map(|project| {
                                let file = project.file.as_ref()?;
                                (file.id.as_deref() == Some(location.id.as_str()))
                                    .then(|| file.title.clone())
                            })
                        });
                        let mark = not_opened
                            .iter()
                            .find(|entry| entry.id == location.id)
                            .map(|entry| entry.mark);
                        let label = match (title, mark) {
                            (Some(title), _) => format!("{title} ({})", location.id),
                            (None, Some(mark)) => format!("{} ({mark})", location.id),
                            (None, None) => location.id.clone(),
                        };
                        (location.id.clone(), label)
                    })
                    .unzip();
                if ids.is_empty() {
                    show_toast(workspace, "There is no project".to_string(), cx);
                    return;
                }
                modals::pick(
                    workspace,
                    "Remove which project?",
                    labels,
                    0,
                    Box::new(move |index, workspace, window, cx| {
                        start(ids[index].clone(), workspace, window, cx)
                    }),
                    window,
                    cx,
                );
            })
            .log_err();
    })
    .detach();
}

/// The projects of the record that none of the open projects of `open_ids` stands for and that no
/// remove is running on, each with why it is not open: a removal tombstone is present, the
/// recorded folder is gone, or nothing else explains it. Reads the file system.
pub(crate) fn not_opened_of(
    locations: &RepositoryLocations,
    open_ids: &HashSet<String>,
    removing: &HashSet<String>,
) -> Vec<NotOpened> {
    locations
        .locations()
        .iter()
        .filter(|location| !open_ids.contains(&location.id) && !removing.contains(&location.id))
        .map(|location| {
            let mark = if tombstone_of(&location.state).symlink_metadata().is_ok() {
                REMOVAL_INTERRUPTED
            } else if !location.folder.exists() {
                FOLDER_MISSING
            } else {
                COULD_NOT_OPEN
            };
            NotOpened {
                id: location.id.clone(),
                folder: location.folder.display().to_string(),
                mark,
            }
        })
        .collect()
}

/// The ids of the projects the Work tree `tree` shows.
pub(crate) fn open_ids_of(tree: Option<&WorkTree>) -> HashSet<String> {
    tree.map(|tree| {
        tree.projects
            .iter()
            .filter_map(|project| project.file.as_ref()?.id.clone())
            .collect()
    })
    .unwrap_or_default()
}

/// Makes the plan for the project `id` and shows it, unless a remove of it is running.
pub fn start(
    id: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(guard) = RemovalGuard::take(&id, cx) else {
        show_toast(
            workspace,
            format!("Project {id} is already being removed"),
            cx,
        );
        return;
    };
    let request = RemoveRequest {
        project_id: id,
        ..RemoveRequest::default()
    };
    let planning = plan_of(request.clone(), locations_path(cx), oneoffs_title(cx), cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let planned = planning.await;
        workspace
            .update_in(cx, |workspace, window, cx| match planned {
                Ok(plan) => {
                    let title = format!("Remove {}", plan.title);
                    let text = render_listing(&plan);
                    open_read_only_text(
                        workspace,
                        title,
                        text,
                        move |workspace, window, cx| {
                            let Some(listing) = workspace.active_item_as::<Editor>(cx) else {
                                return;
                            };
                            let removal = Removal {
                                request,
                                plan,
                                listing: listing.downgrade(),
                                _guard: guard,
                            };
                            ask(removal, CANCEL, workspace, window, cx);
                        },
                        window,
                        cx,
                    );
                }
                Err(error) => show_toast(workspace, format!("Remove: {error:#}"), cx),
            })
            .log_err();
    })
    .detach();
}

/// Opens the list for `removal` with the row `selected` highlighted. Each answer opens a new list
/// when it changes the plan.
fn ask(
    removal: Removal,
    selected: usize,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let placeholder = format!("Remove {}?", removal.plan.title);
    let rows = removal.rows();
    modals::pick(
        workspace,
        placeholder,
        rows,
        selected,
        Box::new(move |choice, workspace, window, cx| {
            chosen(removal, choice, workspace, window, cx)
        }),
        window,
        cx,
    );
}

fn chosen(
    mut removal: Removal,
    choice: usize,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match choice {
        DELETE_REPOSITORY | DELETE_FILES => {
            if choice == DELETE_REPOSITORY {
                removal.request.delete_repository = !removal.request.delete_repository;
            } else {
                removal.request.delete_files = !removal.request.delete_files;
            }
            let planning = plan_of(
                removal.request.clone(),
                locations_path(cx),
                oneoffs_title(cx),
                cx,
            );
            cx.spawn_in(window, async move |workspace, cx| {
                let planned = planning.await;
                workspace
                    .update_in(cx, |workspace, window, cx| match planned {
                        Ok(plan) => {
                            set_listing(&removal.listing, render_listing(&plan), cx);
                            removal.plan = plan;
                            ask(removal, choice, workspace, window, cx);
                        }
                        Err(error) => show_toast(workspace, format!("Remove: {error:#}"), cx),
                    })
                    .log_err();
            })
            .detach();
        }
        REMOVE => {
            if let Some(refusal) = removal.plan.refusals.first() {
                let message = format!(
                    "Not removed: {} {}",
                    refusal.describe(),
                    refusal.how_to_clear()
                );
                show_toast(workspace, message, cx);
                return;
            }
            run(removal, window, cx);
        }
        REMOVE_AND_DISCARD if removal.discard_offered() => {
            removal.request.discard = true;
            run(removal, window, cx);
        }
        _ => {}
    }
}

/// What a removal came to.
struct Outcome {
    report: RemoveReport,
    /// This run changed nothing on disk (it renamed no state folder aside and deleted nothing):
    /// the project is as it was.
    untouched: bool,
}

/// What `run` answers when the project is no longer as the listing showed it.
const CHANGED: &str = "Project changed since the listing; look at it again";

/// Plans `removal` again, shows the plan in its listing and asks again, after `message`.
fn ask_again(
    mut removal: Removal,
    message: String,
    workspace: &WeakEntity<Workspace>,
    cx: &mut gpui::AsyncWindowContext,
) {
    removal.request.discard = false;
    let planning = workspace.update(cx, |workspace, cx| {
        show_toast(workspace, message, cx);
        plan_of(
            removal.request.clone(),
            locations_path(cx),
            oneoffs_title(cx),
            cx,
        )
    });
    let Ok(planning) = planning else {
        return;
    };
    let workspace = workspace.clone();
    cx.spawn(async move |cx| {
        let planned = planning.await;
        workspace
            .update_in(cx, |workspace, window, cx| match planned {
                Ok(plan) => {
                    set_listing(&removal.listing, render_listing(&plan), cx);
                    removal.plan = plan;
                    ask(removal, CANCEL, workspace, window, cx);
                }
                Err(error) => show_toast(workspace, format!("Remove: {error:#}"), cx),
            })
            .log_err();
    })
    .detach();
}

/// Lets this window go of the project, removes it, and says how that went. A discarding remove
/// first plans again and goes ahead only when the plan is the one shown, so it never loses work
/// the listing did not name; a buffer with unsaved changes that the listing did not name stops
/// any remove before the window closes it. A removal that failed before it changed anything
/// serves the project again.
fn run(removal: Removal, window: &mut Window, cx: &mut Context<Workspace>) {
    let path = locations_path(cx);
    let oneoffs = oneoffs_title(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let mut removal = removal;
        if removal.request.discard {
            let planning = cx.update(|_, cx| {
                plan_of(removal.request.clone(), path.clone(), oneoffs.clone(), cx)
            });
            let planned = match planning {
                Ok(planning) => planning.await,
                Err(error) => Err(anyhow!("{error:#}")),
            };
            match planned {
                Ok(fresh) if fresh.fingerprint == removal.plan.fingerprint => {
                    removal.plan = fresh;
                }
                Ok(_) => {
                    ask_again(removal, CHANGED.to_string(), &workspace, cx);
                    return;
                }
                Err(error) => {
                    say(&workspace, format!("Remove: {error:#}"), cx);
                    return;
                }
            }
            if let Some(refusal) = removal
                .plan
                .refusals
                .iter()
                .find(|refusal| !refusal.overridable())
            {
                let message = format!(
                    "Not removed: {} {}",
                    refusal.describe(),
                    refusal.how_to_clear()
                );
                say(&workspace, message, cx);
                return;
            }
        }
        let paths = project_paths(&removal.plan.location);
        let shown_unsaved = if removal.request.discard {
            unsaved_of(&removal.plan)
        } else {
            Vec::new()
        };
        // The unsaved buffers are looked at again where the window closes them, with nothing
        // in between; outside an update of this window, which would hide it from both.
        let closing = gpui::AsyncApp::update(cx, |cx| {
            let unsaved = unsaved_under(&paths, cx);
            if unsaved != shown_unsaved {
                return None;
            }
            let id = removal.plan.location.id.clone();
            Some((unsaved, close_project_here(id, paths.clone(), cx)))
        });
        let Some((unsaved, closing)) = closing else {
            ask_again(removal, CHANGED.to_string(), &workspace, cx);
            return;
        };
        let Removal {
            request,
            plan,
            listing,
            _guard,
        } = removal;
        let title = plan.title.clone();
        let closed = match closing.await {
            Ok(closed) => closed,
            Err(error) => {
                say(
                    &workspace,
                    format!("Could not close project {title} here: {error:#}"),
                    cx,
                );
                return;
            }
        };
        let plan = acted_on(&plan, &request);
        let location = plan.location.clone();
        let hooks = gpui::AsyncApp::update(cx, |cx| project_hooks(cx)).unwrap_or_default();
        let outcome = cx
            .background_executor()
            .spawn(async move {
                let mut facts = match facts_of(&path, hooks) {
                    Ok(facts) => facts,
                    Err(error) => {
                        return Outcome {
                            report: RemoveReport {
                                error: Some(format!("{error:#}")),
                                ..RemoveReport::default()
                            },
                            untouched: true,
                        };
                    }
                };
                facts.unsaved = unsaved;
                let state = &location.state;
                let tombstone = tombstone_of(state);
                let tombstone_before = tombstone.symlink_metadata().is_ok();
                let report = execute_removal(&request, &plan, &mut facts).await;
                // A tombstone left by an earlier remove that did not finish is not this run's:
                // this run renames the state folder aside only when there is none.
                let renamed = !tombstone_before && tombstone.symlink_metadata().is_ok();
                let untouched =
                    state.symlink_metadata().is_ok() && !renamed && report.deleted.is_empty();
                Outcome { report, untouched }
            })
            .await;
        workspace
            .update(cx, |workspace, cx| {
                set_listing(&listing, render_report(&title, &outcome.report), cx);
                let finished = outcome.report.removed && outcome.report.error.is_none();
                if finished {
                    show_toast(workspace, removed_message(&title, &outcome.report), cx);
                    return;
                }
                let error = outcome
                    .report
                    .error
                    .clone()
                    .unwrap_or_else(|| "the registration was not forgotten".to_string());
                let mut message = format!("Could not remove project {title}: {error}");
                match closed.location {
                    Some(location) if outcome.untouched && !outcome.report.removed => {
                        reopen_project(location, cx).detach_and_log_err(cx);
                        message.push_str("; the project was kept");
                    }
                    _ => message.push_str("; run project: remove again to finish"),
                }
                show_toast(workspace, message, cx);
            })
            .log_err();
    })
    .detach();
}

/// Shows `message` as a toast on the workspace.
fn say(workspace: &WeakEntity<Workspace>, message: String, cx: &mut gpui::AsyncWindowContext) {
    workspace
        .update(cx, |workspace, cx| show_toast(workspace, message, cx))
        .log_err();
}

/// The toast after a project was removed, naming what was kept.
fn removed_message(title: &str, report: &RemoveReport) -> String {
    let mut message = format!("Removed project {title}");
    if !report.kept.is_empty() {
        let kept: Vec<String> = report
            .kept
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        message.push_str(&format!("; kept {}", kept.join(", ")));
    }
    message
}
