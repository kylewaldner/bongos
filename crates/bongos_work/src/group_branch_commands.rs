//! The handlers of `task: own branch`, `task: update group branch`, `task: ship group` and
//! `task: open group pull request`. The four actions are hidden from the command palette and
//! refuse while `task_groups.branches` is off, and they sit under `C-c w g B`.
//!
//! The run record of a group (its phases and requests) is read and written through
//! [`GroupRecords`], the question whether the remote already has a branch name is asked through
//! [`RemoteBranches`], and a finish run is started directly through [`FinishStarter`] when one is
//! installed. [`install_seams`] replaces any of them (tests do); without one the project's own
//! group store, `git ls-remote` of the group's code repository, and no direct start are used.

use std::any::TypeId;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_project_repo::{AuthoritySettings, Git, is_valid_branch_name};
use bongos_work_engine::group_branch::GroupRepo;
use bongos_work_engine::group_forward::{
    GroupCall, GroupForwarder, GroupForwarders, GroupReply, GroupRequest,
};
use bongos_work_engine::group_settings::TaskGroupsSettings;
use bongos_work_engine::group_store::GroupStore;
use bongos_work_model::commands as model;
use bongos_work_model::groups::{
    self, GroupJob, GroupOp, GroupRecord, Phase, ProjectGroupDefaults, Transition,
    UserGroupDefaults,
};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{Extra, GroupBranch, LandingMode, Status};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Context, Global, Window};
use settings::Settings as _;
use workspace::Workspace;

use crate::actions::task;
use crate::commands::{keyboard_context, ready, show_toast, submit, with_task};
use crate::modals;
use crate::registry::{GroupRecordCache, RowChipsRegistry};
use crate::settings::DEFAULT_BRANCH_TEMPLATE;
use crate::task_at_point;
use crate::worktrees_engine::branch_name;
use crate::{RepositorySource, repositories_engine};

/// Every action type this module registers.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<task::OwnBranch>(),
        TypeId::of::<task::UpdateGroupBranch>(),
        TypeId::of::<task::ShipGroup>(),
        TypeId::of::<task::OpenGroupPullRequest>(),
    ]
}

/// What the actions say while `task_groups.branches` is off.
pub const OFF: &str = "Task group branches are off (task_groups.branches)";

/// Whether task groups may own a branch.
pub fn branches_enabled(cx: &App) -> bool {
    TaskGroupsSettings::try_get(cx).is_some_and(|settings| settings.branches)
}

/// Where the run records of groups are read and written.
pub trait GroupRecords: Send + Sync {
    /// The record of `group`; the default when it has none.
    fn read(&self, group: String) -> BoxFuture<'static, Result<GroupRecord>>;
    /// Applies `op` to the record of `group`, decided on the record as it is found, and writes
    /// what it answers.
    fn apply(&self, group: String, op: GroupOp) -> BoxFuture<'static, Result<Transition>>;
}

pub(crate) struct StoreRecords(pub(crate) Arc<GroupStore>);

impl GroupRecords for StoreRecords {
    fn read(&self, group: String) -> BoxFuture<'static, Result<GroupRecord>> {
        let store = self.0.clone();
        async move { store.read(&group).await }.boxed()
    }

    fn apply(&self, group: String, op: GroupOp) -> BoxFuture<'static, Result<Transition>> {
        let store = self.0.clone();
        async move { store.apply(&group, |record| op.decide(record)).await }.boxed()
    }
}

/// The records of a project whose state writer is in another process: every read and write is a
/// `groups` command to it. It fails while the process is down.
pub(crate) struct ForwardedRecords {
    pub(crate) project: String,
    pub(crate) forwarder: GroupForwarder,
}

impl ForwardedRecords {
    fn ask(&self, group: String, call: GroupCall) -> BoxFuture<'static, Result<GroupReply>> {
        let request = GroupRequest {
            project: self.project.clone(),
            group,
            call,
        };
        let sent = serde_json::to_value(&request).context("writing a groups command");
        let forward = self.forwarder.clone();
        async move { GroupReply::from_value(forward(sent?).await?) }.boxed()
    }
}

impl GroupRecords for ForwardedRecords {
    fn read(&self, group: String) -> BoxFuture<'static, Result<GroupRecord>> {
        let asking = self.ask(group, GroupCall::Read);
        async move { asking.await?.into_record() }.boxed()
    }

    fn apply(&self, group: String, op: GroupOp) -> BoxFuture<'static, Result<Transition>> {
        let asking = self.ask(group, GroupCall::Apply { op });
        async move { asking.await?.into_transition() }.boxed()
    }
}

/// Where a command reaches the records of a group: the records, and whether they are asked of a
/// writer in another process (then this process starts no finish run itself).
struct Reach {
    records: Arc<dyn GroupRecords>,
    forwarded: bool,
}

/// Asks whether the remote of a group's code repository already has a branch.
pub trait RemoteBranches: Send + Sync {
    /// Whether the remote of the checkout `checkout` has the branch `name`.
    fn exists(&self, checkout: Option<PathBuf>, name: String) -> BoxFuture<'static, Result<bool>>;
}

/// `git ls-remote` of the `origin` of the checkout.
pub(crate) struct GitRemote;

impl RemoteBranches for GitRemote {
    fn exists(&self, checkout: Option<PathBuf>, name: String) -> BoxFuture<'static, Result<bool>> {
        async move {
            let checkout =
                checkout.context("the group has no code repository to check the name against")?;
            let git = Git::locate()?;
            let repo = GroupRepo::new(git, checkout, "origin");
            Ok(repo.branch_exists(&name).await?)
        }
        .boxed()
    }
}

/// What a [`FinishStarter`] did with a requested finish.
#[derive(Debug)]
pub enum FinishStarted {
    /// It left the request for the lanes (a dispatcher runs here, the records are not local, or
    /// the group has no finish workflow).
    Left,
    /// It started the finish run and recorded it.
    Started,
    /// It started the finish run `run` but could not write it into the record (`error`), which
    /// still holds the request.
    Unrecorded { run: String, error: String },
}

/// Starts a finish run of a group directly, where no dispatcher is running to take the request.
pub trait FinishStarter: Send + Sync {
    /// Starts the finish run of `group` (a task id) when no dispatcher runs here and its records
    /// are local; an error means no run started.
    fn start(&self, group: String) -> BoxFuture<'static, Result<FinishStarted>>;
}

/// What the four commands reach their records, remote and runs through. A missing part is the
/// default described in the module docs.
#[derive(Clone, Default)]
pub struct GroupBranchSeams {
    pub records: Option<Arc<dyn GroupRecords>>,
    pub remote: Option<Arc<dyn RemoteBranches>>,
    pub starter: Option<Arc<dyn FinishStarter>>,
}

impl Global for GroupBranchSeams {}

/// Installs `seams` for every window.
pub fn install_seams(seams: GroupBranchSeams, cx: &mut App) {
    cx.set_global(seams);
}

/// Installs what production runs the commands on: the real `git ls-remote` of the group's code
/// repository, `starter` where one can start a finish run, and the group store of the group's
/// project (a record seam is per project, so none is installed and each command opens its own).
pub fn install_production_seams(starter: Option<Arc<dyn FinishStarter>>, cx: &mut App) {
    install_seams(
        GroupBranchSeams {
            records: None,
            remote: Some(Arc::new(GitRemote)),
            starter,
        },
        cx,
    );
}

pub(crate) fn seams(cx: &App) -> GroupBranchSeams {
    cx.try_global::<GroupBranchSeams>()
        .cloned()
        .unwrap_or_default()
}

/// The records of the group `id`: the installed ones, else its project's group store, else (a
/// local project whose writer is in another process) that process.
fn records_for(tree: &WorkTree, id: &str, cx: &App) -> Result<Reach, String> {
    if let Some(records) = seams(cx).records {
        return Ok(Reach {
            records,
            forwarded: false,
        });
    }
    let task = tree
        .task_by_id(id)
        .ok_or_else(|| "that task is gone".to_string())?;
    let repo = bongos_work_engine::project_repos::project_repo_of(task, cx)
        .ok_or_else(|| "the group's project is not in a repository that is open".to_string())?;
    // A window opens the project's authority system only when something asks for it; the group
    // store reads which one holds the records. A local project opens none.
    let local = repo
        .authority_record()
        .is_ok_and(|record| record.system == bongos_project_repo_model::authority::LOCAL);
    if local && let Some(forwarder) = GroupForwarders::get(&repo.location().id, cx) {
        return Ok(Reach {
            records: Arc::new(ForwardedRecords {
                project: repo.location().id.clone(),
                forwarder,
            }),
            forwarded: true,
        });
    }
    if repo.opened_authority().is_none() && !local {
        let settings = AuthoritySettings::get_global(cx).clone();
        let engine = bongos_work_engine::this_engine().map_err(|error| format!("{error:#}"))?;
        repo.authority(engine, &settings)
            .map_err(|error| format!("{error:#}"))?;
    }
    let store = GroupStore::for_project(&repo, cx.background_executor().clone())
        .map_err(|error| format!("{error:#}"))?;
    Ok(Reach {
        records: Arc::new(StoreRecords(Arc::new(store))),
        forwarded: false,
    })
}

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &task::OwnBranch, window, cx| {
            if guarded(w, cx) {
                own_branch(w, window, cx)
            }
        })
        .register_action(|w, _: &task::UpdateGroupBranch, window, cx| {
            if guarded(w, cx) {
                update_group_branch(w, window, cx)
            }
        })
        .register_action(|w, _: &task::ShipGroup, window, cx| {
            if guarded(w, cx) {
                ship_group(w, window, cx)
            }
        })
        .register_action(|w, _: &task::OpenGroupPullRequest, window, cx| {
            if guarded(w, cx) {
                open_group_pull_request(w, window, cx)
            }
        });
}

/// Whether the action may go on; otherwise a toast says why.
fn guarded(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    if branches_enabled(cx) {
        return true;
    }
    show_toast(workspace, OFF.to_string(), cx);
    false
}

/// The group at point, else the one the person picks among the tasks that pass `keep`.
fn with_group(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    placeholder: &'static str,
    none: &'static str,
    keep: fn(&Task) -> bool,
    then: modals::Then<String>,
) {
    if let Some(id) = task_at_point(workspace, window, cx) {
        return then(id, workspace, window, cx);
    }
    with_task(
        workspace,
        window,
        cx,
        placeholder,
        none,
        move |task, _| keep(task),
        then,
    );
}

fn is_group_branch(task: &Task) -> bool {
    groups::is_branch_group(task)
}

fn say(workspace: &gpui::WeakEntity<Workspace>, message: String, cx: &mut gpui::AsyncApp) {
    workspace
        .update(cx, |workspace, cx| show_toast(workspace, message, cx))
        .ok();
}

/// `task: own branch`.
fn own_branch(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_group(
        workspace,
        window,
        cx,
        "Own a branch for which group?",
        "There is no task",
        |_| true,
        Box::new(|id, workspace, window, cx| ask_branch_name(id, workspace, window, cx)),
    );
}

fn ask_branch_name(
    id: String,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let Some(task) = tree.task_by_id(&id) else {
        return;
    };
    let slug = task.slug.clone();
    // The refusals of the model come before any question.
    let ctx = keyboard_context(window, cx);
    if let Err(refusal) = model::set_group_branch(&tree, &ctx, &id, new_table(&slug)) {
        return show_toast(workspace, refusal, cx);
    }
    let repositories = RepositorySource::all(cx);
    let template = repositories_engine::resolve_repository(&tree, &id, &repositories)
        .map_or(DEFAULT_BRANCH_TEMPLATE.to_string(), |repository| {
            repository.branch_template.clone()
        });
    let initial = branch_name(&template, &slug, None);
    let defaults = group_defaults(&tree, task, cx);
    modals::ask(
        workspace,
        "Group branch name",
        &initial,
        false,
        Box::new(move |name, workspace, window, cx| {
            ask_landing(id, name, defaults, workspace, window, cx)
        }),
        window,
        cx,
    );
}

fn new_table(name: &str) -> GroupBranch {
    GroupBranch {
        name: name.to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }
}

/// How the group would land with no word of its own (its project's, else the user's), and the
/// project's own defaults, whose workflow names a new table carries.
fn group_defaults(tree: &WorkTree, task: &Task, cx: &App) -> (LandingMode, ProjectGroupDefaults) {
    let project = tree
        .projects
        .iter()
        .find(|project| project.task.walk().iter().any(|t| t.dir == task.dir))
        .and_then(|project| project.file.as_ref())
        .and_then(|file| groups::project_defaults(file).ok())
        .unwrap_or_default();
    let user = TaskGroupsSettings::try_get(cx)
        .map(UserGroupDefaults::from)
        .unwrap_or(UserGroupDefaults {
            landing: LandingMode::Direct,
            retries: 0,
            behind: 0,
        });
    let landing = groups::policy(&new_table("x"), &project, &user).landing;
    (landing, project)
}

const MODES: [(&str, LandingMode); 2] = [
    ("pull-request", LandingMode::PullRequest),
    ("direct", LandingMode::Direct),
];

fn ask_landing(
    id: String,
    name: String,
    (default, project): (LandingMode, ProjectGroupDefaults),
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !is_valid_branch_name(&name) {
        return show_toast(workspace, format!("{name} is not a branch name"), cx);
    }
    let selected = MODES
        .iter()
        .position(|(_, mode)| *mode == default)
        .unwrap_or(0);
    modals::pick(
        workspace,
        format!("How {name} lands (default {})", MODES[selected].0),
        MODES.iter().map(|(label, _)| label.to_string()).collect(),
        selected,
        Box::new(move |index, workspace, window, cx| {
            let landing = MODES[index].1;
            check_name_then_write(
                id,
                name,
                (landing != default).then_some(landing),
                project,
                workspace,
                window,
                cx,
            )
        }),
        window,
        cx,
    );
}

/// Refuses a name the remote has, else writes the table.
fn check_name_then_write(
    id: String,
    name: String,
    landing: Option<LandingMode>,
    project: ProjectGroupDefaults,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = ready(workspace, cx) else {
        return;
    };
    let repositories = RepositorySource::all(cx);
    let checkout = bongos_work_engine::code_root::code_root(&tree, &id, &repositories);
    let remote: Arc<dyn RemoteBranches> = seams(cx).remote.unwrap_or_else(|| Arc::new(GitRemote));
    let asking = {
        let name = name.clone();
        cx.background_spawn(async move { remote.exists(checkout, name).await })
    };
    cx.spawn_in(window, async move |workspace, cx| match asking.await {
        Ok(true) => say(&workspace, format!("branch name {name} is taken"), cx),
        Err(error) => say(&workspace, format!("{error:#}"), cx),
        Ok(false) => {
            workspace
                .update_in(cx, |workspace, window, cx| {
                    let table = GroupBranch {
                        landing,
                        design_workflow: project.design_workflow,
                        finish_workflow: project.finish_workflow,
                        ..new_table(&name)
                    };
                    submit(workspace, window, cx, move |tree, ctx| {
                        model::set_group_branch(tree, ctx, &id, table.clone())
                    });
                })
                .ok();
        }
    })
    .detach();
}

/// `task: update group branch`.
fn update_group_branch(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_group(
        workspace,
        window,
        cx,
        "Update the branch of which group?",
        "No group owns a branch",
        is_group_branch,
        Box::new(|id, workspace, _, cx| {
            let Some((tree, reach)) = records_of(&id, workspace, cx) else {
                return;
            };
            let slug = slug_of(&tree, &id);
            let applying = reach
                .records
                .apply(id.clone(), GroupOp::update_requested_now());
            cx.spawn(async move |workspace, cx| {
                let message = match applying.await {
                    Ok(Ok(record)) => {
                        publish(&id, record, cx);
                        format!("update requested for the branch of {slug}")
                    }
                    Ok(Err(refusal)) => refusal.to_string(),
                    Err(error) => format!("{error:#}"),
                };
                say(&workspace, message, cx);
            })
            .detach();
        }),
    );
}

fn records_of(
    id: &str,
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<(Arc<WorkTree>, Reach)> {
    let tree = ready(workspace, cx)?;
    match records_for(&tree, id, cx) {
        Ok(reach) => Some((tree, reach)),
        Err(message) => {
            show_toast(workspace, message, cx);
            None
        }
    }
}

/// Shows `record` as the record of the group `id` on its row, so a write that went to another
/// process is on screen without waiting for the next refresh.
fn publish(id: &str, record: GroupRecord, cx: &mut gpui::AsyncApp) {
    cx.update(|cx| {
        GroupRecordCache::put(id, record, cx);
        RowChipsRegistry::changed(cx);
    });
}

fn slug_of(tree: &WorkTree, id: &str) -> String {
    tree.task_by_id(id)
        .map_or_else(|| id.to_string(), |task| task.slug.clone())
}

/// The first child under `group` that is not done, landed or cancelled.
fn open_child(group: &Task) -> Option<&Task> {
    group.walk().into_iter().skip(1).find(|child| {
        child.file.as_ref().is_some_and(|file| {
            file.status == Status::Open
                && !file
                    .result
                    .as_ref()
                    .is_some_and(|result| result.landed().is_some())
        })
    })
}

/// `task: ship group`.
fn ship_group(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_group(
        workspace,
        window,
        cx,
        "Ship which group?",
        "No group owns a branch",
        is_group_branch,
        Box::new(|id, workspace, _, cx| {
            let Some((tree, reach)) = records_of(&id, workspace, cx) else {
                return;
            };
            let Some(group) = tree.task_by_id(&id) else {
                return;
            };
            let slug = group.slug.clone();
            let open = open_child(group).map(|child| child.slug.clone());
            // A finish run is started where the records are written: a window that asks another
            // process for them leaves the request there.
            let starter = if reach.forwarded {
                None
            } else {
                seams(cx).starter
            };
            let reading = reach.records.read(id.clone());
            let records = reach.records;
            cx.spawn(async move |workspace, cx| {
                let message = ship(&id, &slug, open, reading, records, starter, cx).await;
                say(&workspace, message, cx);
            })
            .detach();
        }),
    );
}

fn failed(record: &GroupRecord, job: GroupJob) -> bool {
    matches!(record.phase(job), Phase::Failed { .. })
}

/// Decides and does what `task: ship group` does; what it says.
async fn ship(
    id: &str,
    slug: &str,
    open: Option<String>,
    reading: BoxFuture<'static, Result<GroupRecord>>,
    records: Arc<dyn GroupRecords>,
    starter: Option<Arc<dyn FinishStarter>>,
    cx: &mut gpui::AsyncApp,
) -> String {
    let record = match reading.await {
        Ok(record) => record,
        Err(error) => return format!("{error:#}"),
    };
    if failed(&record, GroupJob::Design) {
        let retaken = records
            .apply(
                id.to_string(),
                GroupOp::Retake {
                    job: GroupJob::Design,
                },
            )
            .await;
        return match retaken {
            Ok(Ok(record)) => {
                publish(id, record, cx);
                format!("retaking the failed design of {slug}")
            }
            Ok(Err(refusal)) => refusal.to_string(),
            Err(error) => format!("{error:#}"),
        };
    }
    if let Some(child) = open {
        return format!("{child} is open");
    }
    let retaking = failed(&record, GroupJob::Finish);
    let applied = records.apply(id.to_string(), GroupOp::RetakeOrFinish).await;
    match applied {
        Ok(Ok(record)) => publish(id, record, cx),
        Ok(Err(refusal)) => return refusal.to_string(),
        Err(error) => return format!("{error:#}"),
    }
    let mut said = String::new();
    if retaking {
        said.push_str(&format!("retaking the failed finish of {slug}; "));
    }
    let started = match starter {
        Some(starter) => starter.start(id.to_string()).await,
        None => Ok(FinishStarted::Left),
    };
    match started {
        Ok(FinishStarted::Started) => said.push_str("finish started"),
        Ok(FinishStarted::Left) => said.push_str("finish requested; the next free lane takes it"),
        Ok(FinishStarted::Unrecorded { run, error }) => {
            // The run goes on, but the record still asks for a finish: take the request back so
            // no lane starts a second one.
            let withdrawn = records.apply(id.to_string(), GroupOp::WithdrawFinish).await;
            said.push_str(&format!(
                "finish run {run} started, but its record was not written ({error})"
            ));
            match withdrawn {
                Ok(Ok(record)) => {
                    publish(id, record, cx);
                    said.push_str("; the request was taken back")
                }
                Ok(Err(refusal)) => said.push_str(&format!(
                    "; the request could not be taken back ({refusal}), so a lane may start \
                     the finish again"
                )),
                Err(error) => said.push_str(&format!(
                    "; the request could not be taken back ({error:#}), so a lane may start \
                     the finish again"
                )),
            }
        }
        Err(error) => said.push_str(&format!(
            "finish requested; the next free lane takes it ({error:#})"
        )),
    }
    said
}

/// What a group is doing, for the sentence that says why it has no pull request.
fn phase_word(record: &GroupRecord) -> &'static str {
    match (&record.design, &record.finish) {
        (_, Phase::Failed { .. }) => "finish failed",
        (_, Phase::Running { .. }) => "finishing",
        (_, Phase::Done { .. }) => "finished",
        (Phase::Failed { .. }, _) => "design failed",
        (Phase::Running { .. }, _) => "designing",
        (Phase::Done { .. }, _) if record.finish_requested => "waiting for a finish",
        (Phase::Done { .. }, _) => "designed",
        (Phase::NotRun, Phase::NotRun) => "not designed yet",
    }
}

/// `task: open group pull request`.
fn open_group_pull_request(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_group(
        workspace,
        window,
        cx,
        "Open the pull request of which group?",
        "No group owns a branch",
        is_group_branch,
        Box::new(|id, workspace, _, cx| {
            let Some(tree) = ready(workspace, cx) else {
                return;
            };
            let Some(group) = tree.task_by_id(&id) else {
                return;
            };
            let url = group
                .file
                .as_ref()
                .and_then(|file| file.result.as_ref())
                .and_then(|result| result.url.clone());
            if let Some(url) = url {
                return cx.open_url(&url);
            }
            let slug = group.slug.clone();
            let reach = match records_for(&tree, &id, cx) {
                Ok(reach) => reach,
                Err(message) => return show_toast(workspace, message, cx),
            };
            let reading = reach.records.read(id);
            cx.spawn(async move |workspace, cx| {
                let message = match reading.await {
                    Ok(record) => format!("no pull request yet: {slug} is {}", phase_word(&record)),
                    Err(error) => format!("{error:#}"),
                };
                say(&workspace, message, cx);
            })
            .detach();
        }),
    );
}
