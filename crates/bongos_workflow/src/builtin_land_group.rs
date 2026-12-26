//! The shipped `land-group` program node: lands the run's task branch on its group's branch with
//! a merge commit ([`bongos_work::group_landing::land`]), on the remote, and writes the task's
//! result (`branch`, `merged`, landed on the group branch) once the merge is there.
//!
//! Its output `result` is `landed` (with the merge commit as `commit`) or `conflict` (nothing was
//! pushed), and `group_branch` names the group branch in both; a definition routes on it. A
//! landing that lost more races than it tolerates fails the try with the reason
//! `landing contended`; an unreachable remote, a failed landing check, a denied push and any other
//! failure fail it with the reason of the outcome ([`LandOutcome::failure_reason`]). A task branch
//! with nothing the group branch lacks fails the try `no progress`.
//!
//! `with` keys, all optional and all expanded (`{{inputs.x}}`, `{{nodes.n.f}}`) first:
//! `group_branch` (default the input from `task.group_branch.name`), `retries` (default the input
//! from `task.group_branch.landing_retries`, which is the group's own, else its project's, else
//! the `task_groups.landing_retries` setting) and `remote` (default `origin`).
//!
//! The landing checks of a leaf run through a [`LandingChecksRun`] the node is given
//! ([`LandGroupNode::with_checks`]), or one a [`ChecksSource`] chooses for the leaf once its
//! merged tree is there ([`LandGroupNode::with_checks_source`]); the default runs none. The
//! registered node chooses through the source the app installed ([`install_checks_source`]), and
//! runs none while there is none.

use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, PoisonError, RwLock};

use bongos_project_repo::Git;
use bongos_work::group_branch::GroupRepo;
use bongos_work::group_landing::{
    self, LandOutcome, LandRequest, LandSource, LandingChecksRun, LandingResultWriter,
};
use bongos_work_model::{TaskResult, Timestamp};
use bongos_workflow_model::{Failure, FailureReason, NodeKey};
use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};

use crate::builtin_group_update::{DEFAULT_RETRIES, follow_retries};
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::builtin_run::{Tries, binding, failure, invalid, node_with};
use crate::dispatch_program::expand_with;
use crate::runtime::{Finish, RunBinding};

/// The `use` name of the node.
pub const LAND_GROUP_USE: &str = "land-group";

/// The time a landed leaf's result records.
pub type Clock = Arc<dyn Fn() -> Timestamp + Send + Sync>;

/// Writes a landed leaf's result: the task id and its result.
pub type ResultSeam =
    Arc<dyn Fn(String, TaskResult) -> BoxFuture<'static, Result<(), String>> + Send + Sync>;

/// Landing checks that pass: the default, and a project's that declares none.
pub struct NoChecks;

impl LandingChecksRun for NoChecks {
    fn run<'a>(&'a self, _tree: &'a std::path::Path) -> BoxFuture<'a, Result<(), String>> {
        async { Ok(()) }.boxed()
    }
}

/// Chooses the landing checks of the leaf task (by id) whose merged tree is to be checked: its
/// project's, or [`NoChecks`] for a project that declares none. `Err` says why they cannot be
/// chosen (the project is not open here, its master cannot be read), and stops the landing.
pub type ChecksSource = Arc<
    dyn Fn(String) -> BoxFuture<'static, Result<Arc<dyn LandingChecksRun>, String>> + Send + Sync,
>;

/// The source the app installed, read by the registered node when a try starts.
static INSTALLED_SOURCE: RwLock<Option<ChecksSource>> = RwLock::new(None);

/// Makes the registered `land-group` node choose each leaf's landing checks through `source`.
pub fn install_checks_source(source: ChecksSource) {
    *INSTALLED_SOURCE
        .write()
        .unwrap_or_else(PoisonError::into_inner) = Some(source);
}

fn installed_source() -> Option<ChecksSource> {
    INSTALLED_SOURCE
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .clone()
}

/// Where a node's landing checks come from.
#[derive(Clone)]
pub(crate) enum ChecksChoice {
    Fixed(Arc<dyn LandingChecksRun>),
    Source(ChecksSource),
    /// The source installed when the try starts; none runs no checks.
    Installed,
}

/// The landing checks of the leaf `task` under `choice`, where `installed` is the installed
/// source.
pub(crate) fn choose_checks(
    choice: &ChecksChoice,
    installed: Option<ChecksSource>,
    task: &str,
) -> Arc<dyn LandingChecksRun> {
    let source = match choice {
        ChecksChoice::Fixed(checks) => return checks.clone(),
        ChecksChoice::Source(source) => source.clone(),
        ChecksChoice::Installed => match installed {
            Some(source) => source,
            None => return Arc::new(NoChecks),
        },
    };
    Arc::new(SourcedChecks {
        source,
        task: task.to_string(),
    })
}

/// The checks a source chooses for one leaf, chosen when the merged tree is there.
struct SourcedChecks {
    source: ChecksSource,
    task: String,
}

impl LandingChecksRun for SourcedChecks {
    fn run<'a>(&'a self, tree: &'a std::path::Path) -> BoxFuture<'a, Result<(), String>> {
        async move {
            let checks = (self.source)(self.task.clone()).await?;
            checks.run(tree).await
        }
        .boxed()
    }
}

struct SeamWriter(ResultSeam);

impl LandingResultWriter for SeamWriter {
    fn write<'a>(&'a self, task: &'a str, result: TaskResult) -> BoxFuture<'a, Result<(), String>> {
        (self.0)(task.to_string(), result)
    }
}

/// Registers the `land-group` built-in in the global registry. Results are written through the
/// work store; the default retry bound follows the `task_groups.landing_retries` setting; the
/// landing checks are chosen through the installed source ([`install_checks_source`]).
pub fn register(cx: &mut gpui::App) {
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => {
            log::warn!("workflows: no git for the land-group built-in: {error}");
            return;
        }
    };
    let mut node = LandGroupNode::new(git, store_writer(cx), Arc::new(bongos_work_model::now));
    node.checks = ChecksChoice::Installed;
    follow_retries(node.retries.clone(), cx);
    BuiltinNodes::register(LAND_GROUP_USE, Arc::new(node), cx);
}

/// A [`ResultSeam`] that queues [`group_landing::landed_command`] on the work store, as the pull
/// request watch writes its verdicts. The write runs on the foreground; the seam is awaited from
/// the node's thread.
fn store_writer(cx: &mut gpui::App) -> ResultSeam {
    use bongos_work::WorkStore;
    use bongos_work_model::commands::Context;
    type Request = (
        String,
        TaskResult,
        futures::channel::oneshot::Sender<Result<(), String>>,
    );
    let (sender, mut requests) = futures::channel::mpsc::unbounded::<Request>();
    cx.spawn(async move |cx| {
        while let Some((task, result, reply)) = requests.next().await {
            let write = cx.update(|cx| {
                let store =
                    WorkStore::global(cx).ok_or_else(|| "there is no work store".to_string())?;
                let ctx = Context::new(group_landing::AUTHOR, bongos_work_model::now());
                let command = group_landing::landed_command(task, result);
                Ok::<_, String>(store.update(cx, |store, cx| store.write(ctx, command, cx)))
            });
            let written = match write {
                Ok(write) => write.await.map(|_| ()).map_err(|error| error.to_string()),
                Err(message) => Err(message),
            };
            reply.send(written).ok();
        }
    })
    .detach();
    Arc::new(move |task, result| {
        let sender = sender.clone();
        async move {
            let (reply, answer) = futures::channel::oneshot::channel();
            sender
                .unbounded_send((task, result, reply))
                .map_err(|_| "the work store is gone".to_string())?;
            answer
                .await
                .map_err(|_| "the work store dropped the write".to_string())?
        }
        .boxed()
    })
}

/// What a try needs, read at its start.
struct Plan {
    repo: GroupRepo,
    task: String,
    branch: String,
    group_branch: String,
    retries: u32,
    scratch: std::path::PathBuf,
}

/// The `land-group` built-in.
pub struct LandGroupNode {
    git: Git,
    writer: ResultSeam,
    checks: ChecksChoice,
    now: Clock,
    /// The retry bound of a group that names none.
    retries: Arc<AtomicU32>,
    tries: Tries,
}

impl LandGroupNode {
    pub fn new(git: Git, writer: ResultSeam, now: Clock) -> Self {
        Self {
            git,
            writer,
            checks: ChecksChoice::Fixed(Arc::new(NoChecks)),
            now,
            retries: Arc::new(AtomicU32::new(DEFAULT_RETRIES)),
            tries: Tries::default(),
        }
    }

    /// The landing checks a leaf's merged tree must pass, instead of none.
    pub fn with_checks(mut self, checks: Arc<dyn LandingChecksRun>) -> Self {
        self.checks = ChecksChoice::Fixed(checks);
        self
    }

    /// The landing checks `source` chooses for each leaf, instead of none.
    pub fn with_checks_source(mut self, source: ChecksSource) -> Self {
        self.checks = ChecksChoice::Source(source);
        self
    }

    /// The retry bound of a group that names none, instead of the setting.
    pub fn with_default_retries(self, retries: u32) -> Self {
        self.retries.store(retries, Ordering::SeqCst);
        self
    }

    #[cfg(test)]
    pub(crate) fn wait_finished(&self, count: usize) -> Vec<Finish> {
        self.tries.wait_for(count)
    }

    fn plan(&self, start: &BuiltinStart<'_>) -> Result<Plan, Failure> {
        let key = start.key;
        let binding: &RunBinding = binding(start)?;
        let mut scope = crate::task_link::prompt_scope(&binding.inputs);
        crate::dispatch_agent::add_results(
            &mut scope,
            start.state,
            start.binding.map(|binding| binding.attempt_dir.as_path()),
        );
        let with = expand_with(node_with(start)?, &scope, true)
            .map_err(|error| invalid(key, format!("`with` cannot be expanded: {error}")))?;
        let option = |name: &str| -> Result<Option<String>, Failure> {
            match with.get(name) {
                None => Ok(None),
                Some(value) => value
                    .as_str()
                    .map(|text| Some(text.trim().to_string()).filter(|text| !text.is_empty()))
                    .ok_or_else(|| invalid(key, format!("`with.{name}` must be text"))),
            }
        };
        let input = |source: &str| {
            binding
                .inputs
                .iter()
                .find(|input| input.source == source)
                .and_then(|input| input.value.as_ref())
                .map(|value| value.to_text().trim().to_string())
                .filter(|text| !text.is_empty())
        };
        let group_branch = option("group_branch")?
            .or_else(|| input("task.group_branch.name"))
            .ok_or_else(|| {
                invalid(
                    key,
                    "the task is in no branch group and `with.group_branch` names none",
                )
            })?;
        let retries = match with.get("retries") {
            Some(value) => match value.as_integer() {
                Some(number) => u32::try_from(number)
                    .map_err(|_| invalid(key, "`with.retries` must be a whole number"))?,
                None => value
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .parse()
                    .map_err(|_| invalid(key, "`with.retries` must be a whole number"))?,
            },
            None => match input("task.group_branch.landing_retries") {
                Some(text) => text.parse().map_err(|_| {
                    invalid(
                        key,
                        format!("the input `task.group_branch.landing_retries` is not a number: {text:?}"),
                    )
                })?,
                None => self.retries.load(Ordering::SeqCst),
            },
        };
        let remote = option("remote")?.unwrap_or_else(|| "origin".to_string());
        let (Some(directory), Some(branch)) = (
            binding.checkout.worktree.clone(),
            binding.checkout.branch.clone(),
        ) else {
            return Err(failure(
                FailureReason::WorktreeUnavailable,
                key,
                "the task has no worktree or branch to land",
            ));
        };
        let scratch = start.scratch().ok_or_else(|| {
            failure(
                FailureReason::WorktreeUnavailable,
                key,
                "the run has no directory to land in",
            )
        })?;
        Ok(Plan {
            repo: GroupRepo::new(self.git.clone(), directory, remote),
            task: binding.task_id.clone(),
            branch,
            group_branch,
            retries,
            scratch,
        })
    }
}

/// The try's result or failure for `outcome`.
pub(crate) fn finish_value(
    key: &NodeKey,
    outcome: &LandOutcome,
    group_branch: &str,
) -> Result<Value, Failure> {
    match outcome {
        LandOutcome::Landed { commit, .. } => {
            Ok(json!({ "result": "landed", "group_branch": group_branch, "commit": commit }))
        }
        LandOutcome::Conflict { .. } => {
            Ok(json!({ "result": "conflict", "group_branch": group_branch }))
        }
        LandOutcome::Halted(message) => Err(failure(
            FailureReason::LandingContended,
            key,
            message.clone(),
        )),
        LandOutcome::NothingToLand(message) => {
            Err(failure(FailureReason::NoProgress, key, message.clone()))
        }
        other => Err(failure(
            other
                .failure_reason()
                .unwrap_or(FailureReason::WorktreeUnavailable),
            key,
            other.to_string(),
        )),
    }
}

fn run(
    plan: &Plan,
    checks: &dyn LandingChecksRun,
    writer: &SeamWriter,
    now: &Clock,
    key: &NodeKey,
) -> Result<Value, Failure> {
    let outcome = block_on(group_landing::land(LandRequest {
        repo: &plan.repo,
        source: LandSource::Leaf {
            task: plan.task.clone(),
            branch: plan.branch.clone(),
        },
        group_branch: &plan.group_branch,
        retries: plan.retries,
        checks,
        writer,
        run_directory: &plan.scratch,
        now: now(),
    }));
    finish_value(key, &outcome, &plan.group_branch)
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    futures::executor::block_on(future)
}

impl BuiltinNode for LandGroupNode {
    fn start(&self, start: BuiltinStart<'_>) -> Result<(), Failure> {
        let plan = self.plan(&start)?;
        let installed = match self.checks {
            ChecksChoice::Installed => installed_source(),
            _ => None,
        };
        let checks = choose_checks(&self.checks, installed, &plan.task);
        let writer = SeamWriter(self.writer.clone());
        let now = self.now.clone();
        let key = start.key.clone();
        let id = (start.run.to_string(), key.clone(), start.try_number);
        self.tries.spawn(id, move |_, _| {
            run(&plan, checks.as_ref(), &writer, &now, &key)
        })
    }

    fn poll(&self) -> Vec<Finish> {
        self.tries.poll()
    }

    fn stop(&self, tries: &[(String, NodeKey)]) {
        self.tries.stop(tries);
    }
}
