//! The program node kind of the app runner: turns a node start into a [`ProgramNode`] (script of
//! the attempt's definition copy, caps, poll plan, state document, worktree, scratch, what it may
//! write, the host's record of its git and network list with `@remote` resolved) and hands it to
//! one [`ProgramRunner`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_confine::private_git::{self, RecoverOutcome};
use bongos_confine::safe_git::linked_git_dir_from_record;
use bongos_confine::{HostGit, TreeAccess, TreeGit};
use bongos_workflow_model::branch_files;
use bongos_workflow_model::record::{StartedBy, TodoRef};
use bongos_workflow_model::state_doc::{self, Paths, RunIdentity};
use bongos_workflow_model::unsandboxed::{AllowedBy, Mode, Permit};
use bongos_workflow_model::{Failure, FailureReason, NodeKey};

use crate::consent::Grant;
use crate::dispatch::{NodeKind, RunnerSnapshot};
use crate::dispatch_agent::node_worktree;
use crate::lifecycle::definition_copy_dir;
use crate::process::ProcessRecord;
use crate::run_view::try_dir;
use crate::runner_program::{
    Clock, Interpreter, PollPlan, ProgramCaps, ProgramNode, ProgramRunner, SandboxProbe,
};
use crate::runtime::{Finish, NodeStart, RunBinding, RunFacts};
use crate::worktrees::{Git, common_dir_of, repository_of};

/// `with` with every `{{name}}` in its text values replaced from `scope` (`inputs.<name>` and
/// `nodes.<node>.<field>`), so a node reads `with = { pr = "{{nodes.publish.pr}}" }` as the
/// pull request's URL. A name with no value is an error when `strict`; otherwise that text is
/// left as it was written.
pub(crate) fn expand_with(
    with: &toml::Table,
    scope: &bongos_workflow_model::template::Scope,
    strict: bool,
) -> Result<toml::Table, String> {
    fn value(
        item: &toml::Value,
        scope: &bongos_workflow_model::template::Scope,
        strict: bool,
    ) -> Result<toml::Value, String> {
        Ok(match item {
            toml::Value::String(text) if text.contains("{{") => {
                match bongos_workflow_model::template::render(text, scope) {
                    Ok(rendered) => toml::Value::String(rendered),
                    Err(error) if strict => return Err(error.to_string()),
                    Err(_) => item.clone(),
                }
            }
            toml::Value::Array(items) => toml::Value::Array(
                items
                    .iter()
                    .map(|item| value(item, scope, strict))
                    .collect::<Result<_, _>>()?,
            ),
            toml::Value::Table(table) => toml::Value::Table(
                table
                    .iter()
                    .map(|(key, item)| Ok((key.clone(), value(item, scope, strict)?)))
                    .collect::<Result<_, String>>()?,
            ),
            other => other.clone(),
        })
    }
    with.iter()
        .map(|(key, item)| Ok((key.clone(), value(item, scope, strict)?)))
        .collect()
}

/// The `settings` a program node reads: its `with`, expanded over the run's inputs and the
/// results of the nodes that finished ([`expand_with`], a name with no value left as written).
#[cfg(test)]
pub(crate) fn program_settings(
    with: &toml::Table,
    inputs: &[bongos_workflow_model::inputs::Input],
    state: &bongos_workflow_model::RunState,
) -> toml::Table {
    program_settings_in(with, inputs, state, None, None)
}

/// [`program_settings`] of a run whose directory is `run_dir`: with a documents view there, the
/// `documents.*` names are filled too; with its `attempt_dir`, the `files.*` names.
pub(crate) fn program_settings_in(
    with: &toml::Table,
    inputs: &[bongos_workflow_model::inputs::Input],
    state: &bongos_workflow_model::RunState,
    run_dir: Option<&std::path::Path>,
    attempt_dir: Option<&std::path::Path>,
) -> toml::Table {
    let mut scope = crate::task_link::prompt_scope(inputs);
    crate::dispatch_agent::add_results(&mut scope, state, attempt_dir);
    if let Some(run_dir) = run_dir {
        crate::documents_view::add_run_view_to_scope(&mut scope, run_dir);
    }
    expand_with(with, &scope, false).unwrap_or_else(|_| with.clone())
}

/// `BONGOS_FILES` of a program node: the attempt's files folder when the run's definition
/// declares `files` (which checking allows only with `workflows.branch_files` on); `None` for a
/// detached branch job, which runs away from its run's attempt.
pub(crate) fn program_files_dir(
    definition: &bongos_workflow_model::Definition,
    binding: &RunBinding,
) -> Option<PathBuf> {
    (branch_files::declares_files(definition) && !binding.setup.detached)
        .then(|| crate::branch_files::files_dir(&binding.attempt_dir))
}

/// The network entry that stands for the host of the task repository's push remote.
pub(crate) const REMOTE_ENTRY: &str = "@remote";

/// The failure text when `@remote` has no remote to take hosts from.
pub(crate) const NO_ORIGIN: &str = "the task repository has no origin remote to take hosts from";

/// Runs program nodes through one [`ProgramRunner`], built from the snapshot's interpreter.
#[derive(Default)]
pub(crate) struct ProgramNodes {
    runner: Option<ProgramRunner>,
    /// A clock and a sandbox probe for the runner, in place of the system's; tests set them.
    clock: Option<Arc<dyn Clock>>,
    probe: Option<SandboxProbe>,
    /// Where the declared repositories are read from.
    wiring: Arc<crate::extensions::EngineWiring>,
}

impl ProgramNodes {
    pub(crate) fn with_wiring(wiring: Arc<crate::extensions::EngineWiring>) -> Self {
        Self {
            wiring,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_clock_and_probe(clock: Arc<dyn Clock>, probe: SandboxProbe) -> Self {
        Self {
            runner: None,
            clock: Some(clock),
            probe: Some(probe),
            wiring: Arc::default(),
        }
    }

    /// Makes the nodes read `wiring`, as a test that declares repositories does.
    #[cfg(test)]
    pub(crate) fn set_wiring(&mut self, wiring: Arc<crate::extensions::EngineWiring>) {
        self.wiring = wiring;
    }

    /// The runner for `interpreter`; a runner with tries in flight or sleeping is kept, and
    /// replaced once it is idle and the interpreter changed.
    fn runner_for(
        &mut self,
        interpreter: Interpreter,
        snapshot: &RunnerSnapshot,
    ) -> &mut ProgramRunner {
        let stale = self.runner.as_ref().is_none_or(|runner| {
            runner.interpreter() != &interpreter
                && runner.in_flight().is_empty()
                && runner.sleeping().is_empty()
        });
        if stale {
            let mut runner = ProgramRunner::new(interpreter, snapshot.base_env.clone());
            if let Some(clock) = &self.clock {
                runner = runner.with_clock(clock.clone());
            }
            if let Some(probe) = &self.probe {
                runner = runner.with_sandbox_probe(probe.clone());
            }
            self.runner = Some(runner);
        }
        self.runner.get_or_insert_with(|| unreachable!())
    }
}

impl NodeKind for ProgramNodes {
    fn start(
        &mut self,
        node: &NodeStart<'_>,
        binding: &RunBinding,
        inputs: &RunnerSnapshot,
    ) -> Result<ProcessRecord, Failure> {
        let key = node.key;
        let fail = |reason, detail: String| Failure::new(reason, Some(key.clone()), detail);
        if let Some(detail) = binding.setup.refused_env() {
            return Err(fail(FailureReason::PolicyUnenforced, detail));
        }
        // Exactly one token of each repository, the one the node's statements choose; a token
        // the run does not hold fails the node before anything starts.
        let tokens =
            crate::token_policy::node_edits_for(binding, node.definition, &key.node, &self.wiring)
                .map_err(|refusal| refusal.failure(key))?;
        let interpreter = match &inputs.interpreter {
            Some(Ok(interpreter)) => interpreter.clone(),
            Some(Err(failure)) => {
                return Err(Failure::new(
                    failure.reason,
                    Some(key.clone()),
                    failure.detail.clone(),
                ));
            }
            None => {
                return Err(fail(
                    FailureReason::ProgramInterpreterMissing,
                    "the Python interpreter was not checked yet".to_string(),
                ));
            }
        };
        let definition_node = node.definition.node(&key.node).ok_or_else(|| {
            fail(
                FailureReason::NodeOutputInvalid,
                format!("the definition has no node '{}'", key.node),
            )
        })?;
        let script = definition_node.script.as_ref().ok_or_else(|| {
            fail(
                FailureReason::NodeOutputInvalid,
                format!("node '{}' has no script", key.node),
            )
        })?;
        let script =
            definition_copy_dir(&binding.attempt_dir, node.state.definition_rev.unwrap_or(0))
                .join(&script.value);
        let mut permissions = definition_node.permissions.clone().unwrap_or_default();
        if permissions
            .network
            .iter()
            .any(|entry| entry == REMOTE_ENTRY)
        {
            let hosts = match inputs.remote_hosts.get(node.run) {
                Some(hosts) => hosts.clone(),
                None => task_remote_hosts(&Git::new("git"), binding, &self.wiring.declared())
                    .map_err(|detail| fail(FailureReason::PermissionDenied, detail))?,
            };
            permissions.network = expand_remote(&permissions.network, &hosts);
        }
        let test_mode = binding.setup.facts.test_mode;
        if test_mode {
            confine_for_test_mode(&mut permissions);
        }
        let worktree = node_worktree(key, binding)
            .map_err(|detail| fail(FailureReason::WorktreeUnavailable, detail))?;
        let scratch = scratch_dir(binding, key, node.try_number);
        // The run's tree of each repository; the primary's is the node's own worktree.
        let trees: Vec<(String, PathBuf)> = binding
            .setup
            .trees
            .iter()
            .enumerate()
            .map(|(index, tree)| {
                let path = if index == 0 {
                    worktree.clone()
                } else {
                    tree.path.clone()
                };
                (tree.repo.clone(), path)
            })
            .collect();
        let settings = program_settings_in(
            &definition_node.with,
            &binding.inputs,
            node.state,
            Some(&binding.run_dir),
            Some(&binding.attempt_dir),
        );
        let files_dir = program_files_dir(node.definition, binding);
        let paths = Paths {
            worktree: worktree.clone(),
            scratch: scratch.clone(),
            trees: trees.iter().cloned().collect(),
            files_dir: files_dir
                .clone()
                .filter(|_| node.frozen.is_none() && !node.state.files_landed.is_empty()),
        };
        // A branch of a spread fan-out reads what was frozen for it, not the run's state.
        let state = match node.frozen {
            Some(frozen) => state_doc::build_branch(
                &state_doc::input_values(&binding.inputs),
                frozen,
                &settings,
                paths,
            ),
            None => state_doc::build(
                &binding.inputs,
                node.state,
                RunIdentity {
                    id: node.run.to_string(),
                    workflow: binding.workflow.clone(),
                    todo: binding.setup.project.is_none().then(|| todo_of(binding)),
                    task_id: binding.task_id.clone(),
                    task_dir: binding.task_dir.clone(),
                    branch: binding.checkout.branch.clone().unwrap_or_default(),
                    run_branch: binding.worktree.branch.clone(),
                },
                &settings,
                paths,
            ),
        };
        let try_dir = try_dir(&binding.attempt_dir, key, node.try_number);
        let (mut host_git, tree_git) = host_git(binding, &worktree)
            .map_err(|detail| fail(FailureReason::WorktreeUnavailable, detail))?;
        host_git.protected = self.wiring.protected();
        let mode = inputs.unsandboxed_mode(node.run);
        let program_node = ProgramNode {
            permit: program_permit(&binding.setup.facts, mode, node.grant.as_ref()),
            mode,
            // Only the OS sandbox keeps a snapshot read-only, and a project's files folder, which
            // holds every run's records, read-only around a run's work directory. `branchless()`
            // is `snapshot || work_dir`, so it covers every tree that needs the sandbox.
            // A test-mode run's programs run in the sandbox or not at all.
            needs_sandbox: binding.setup.branchless() || test_mode,
            script,
            output: definition_node.output.clone(),
            // The program node's schema also offers the engine-owned `bongos_failure`, and
            // `bongos_prerequisite` while unattended runs are on.
            schema: Arc::new(
                definition_node
                    .schema
                    .with_engine_fields_for(true, inputs.prerequisite)
                    .map_err(|detail| fail(FailureReason::NodeOutputInvalid, detail))?,
            ),
            failure_reasons: node
                .definition
                .failure_reasons
                .iter()
                .map(|decl| (decl.name.clone(), decl.class))
                .collect(),
            permissions,
            caps: ProgramCaps::resolve(definition_node, &inputs.programs),
            polls: definition_node
                .polls
                .as_ref()
                .map(|polls| PollPlan::resolve(polls, &inputs.programs)),
            state,
            // The lane's named directories are the only ones a program writes besides its tree and
            // scratch.
            declared_dirs: binding.setup.writable_dirs(),
            read_roots: crate::documents_view::run_read_roots(&binding.run_dir),
            tree_access: tree_access(binding),
            tree_git,
            host_git,
            worktree,
            scratch,
            node_result: try_dir.join("node-result.json"),
            try_dir,
            task_id: binding.task_id.clone(),
            task_dir: binding.task_dir.clone(),
            trees,
            git_credential: crate::repo_access::credential_for(
                &self.wiring.declared(),
                &binding.setup.repositories,
                &tokens.edits,
                &tokens.chosen,
                &|| task_remote_url(&Git::new("git"), binding),
                &|| task_origin_url_configured(&Git::new("git"), binding),
            ),
            env: tokens.edits,
            branch_label: node.frozen.map(|frozen| frozen.label.clone()),
            files_dir,
        };
        self.runner_for(interpreter, inputs)
            .start(node.run, key, node.try_number, program_node)
    }

    fn poll(&mut self) -> Vec<Finish> {
        self.runner
            .as_mut()
            .map(ProgramRunner::poll)
            .unwrap_or_default()
    }

    fn stop(&mut self, tries: &[(String, NodeKey)]) {
        if let Some(runner) = &mut self.runner {
            runner.stop(tries);
        }
    }
}

/// What a program node of a test-mode run may do: no network, whatever it declares, so the
/// sandbox blocks every connection and the shim denies it.
pub(crate) fn confine_for_test_mode(
    permissions: &mut bongos_workflow_model::definition::Permissions,
) {
    permissions.network.clear();
}

/// The run's word on a program starting without the OS sandbox, from its facts, the effective
/// mode and the run's grant in the consent store. An unattended run, a heal run, a test-mode run
/// and a run whose record was not read never run unsandboxed (`Refuse`), whatever the store holds: nobody is
/// there to answer, and a healer must not reach past the sandbox. Any other run is allowed by a
/// person's grant, else under `allow` by the setting, else asks.
pub(crate) fn program_permit(facts: &RunFacts, mode: Mode, grant: Option<&Grant>) -> Permit {
    match (facts.started_by, grant) {
        (None | Some(StartedBy::Healer), _) => Permit::Refuse,
        _ if facts.unattended || facts.test_mode => Permit::Refuse,
        (Some(_), Some(grant)) => Permit::Allowed(grant.allowed_by()),
        (Some(_), None) if mode == Mode::Allow => Permit::Allowed(AllowedBy::Setting),
        (Some(_), None) => Permit::Ask,
    }
}

fn todo_of(binding: &RunBinding) -> TodoRef {
    TodoRef {
        index: 0,
        name: binding
            .inputs
            .iter()
            .find(|input| input.source == "todo.name")
            .and_then(|input| input.value.as_ref())
            .map(|value| value.to_text())
            .unwrap_or_default(),
    }
}

/// What the host trusts about the node's repository, read from host-owned records and never from
/// the tree, and the git the node gets in `worktree`. The common git directory comes from the
/// run worktree's git directory in the run's record. The worktree's own linked git directory is,
/// for the run worktree, that recorded git directory; for a branch worktree, the entry under
/// `<common>/worktrees/` whose `gitdir` file names the worktree's `.git` (files git and the host
/// write, never the tree). A pass that died with the app leaves the worktree on its private git:
/// that is recovered first ([`private_git::recover`]; the dead pass's commits are dropped), and a
/// live job holding the worktree refuses the start with [`private_git::BUSY`]. Then the tree's
/// `.git` must name the recorded linked git directory ([`linked_git_dir_from_record`]). A run or
/// branch worktree gets [`TreeGit::Private`]; a worktree with no `.git` gets [`TreeGit::None`]; a
/// `.git` that is not that linked worktree of the run's repository (a directory, a pointer
/// elsewhere) refuses the start. The run's record directory is the records directory no writable
/// root may hold.
pub(crate) fn host_git(
    binding: &RunBinding,
    worktree: &Path,
) -> Result<(HostGit, TreeGit), String> {
    let records_dir = binding.run_dir.exists().then(|| binding.run_dir.clone());
    if binding.setup.branchless() {
        // A snapshot or a work directory is no repository of the run's and has no recorded git
        // directory: a `.git` in it (or one it sits inside) is masked read-only, never the job's.
        let tree_git = if std::fs::symlink_metadata(worktree.join(".git")).is_ok() {
            TreeGit::ReadOnly
        } else {
            TreeGit::None
        };
        let host = HostGit {
            git_dirs: Vec::new(),
            records_dir,
            ..HostGit::default()
        };
        return Ok((host, tree_git));
    }
    let common = common_dir_of(&binding.worktree.git_dir);
    if std::fs::symlink_metadata(worktree.join(".git")).is_err() {
        let host = HostGit {
            git_dirs: common.into_iter().collect(),
            records_dir,
            ..HostGit::default()
        };
        return Ok((host, TreeGit::None));
    }
    let common = common?;
    let untrusted = |detail: String| {
        format!("the git directory of the node's worktree is not trusted: {detail}")
    };
    let recorded = if worktree == binding.worktree.path {
        Some(binding.worktree.git_dir.clone())
    } else {
        branch_git_dir(&common, worktree)
    };
    if let Some(recorded) = &recorded {
        match private_git::recover(recorded) {
            Ok(RecoverOutcome::InUse) => {
                return Err(format!("{}: {}", private_git::BUSY, worktree.display()));
            }
            Ok(RecoverOutcome::Recovered) => log::info!(
                "workflows: switched {} back to shared git after a pass that is gone",
                worktree.display()
            ),
            Ok(RecoverOutcome::NoMarker) => {}
            Err(error) => {
                return Err(format!(
                    "could not recover {} from a pass that is gone: {error:#}",
                    worktree.display()
                ));
            }
        }
    }
    let linked = linked_git_dir_from_record(worktree, &common)
        .map_err(|error| untrusted(format!("{error:#}")))?;
    let recorded = recorded
        .and_then(|recorded| recorded.canonicalize().ok())
        .ok_or_else(|| {
            untrusted(format!(
                "no git directory is recorded for {}",
                worktree.display()
            ))
        })?;
    if linked != recorded {
        return Err(untrusted(format!(
            "its .git names {}, not the recorded {}",
            linked.display(),
            recorded.display()
        )));
    }
    let host = HostGit {
        git_dirs: vec![common, linked],
        records_dir,
        ..HostGit::default()
    };
    Ok((host, TreeGit::Private))
}

/// How the node may use its tree: a snapshot is read and never written; every other tree (a run,
/// branch or lane tree, a work directory) is writable.
pub(crate) fn tree_access(binding: &RunBinding) -> TreeAccess {
    if binding.setup.snapshot {
        TreeAccess::ReadOnly
    } else {
        TreeAccess::Writable
    }
}

/// The linked git directory of the branch worktree `worktree`: the directory directly under
/// `<common>/worktrees/` whose `gitdir` file names `<worktree>/.git`. Only host-owned files are
/// read; `None` when no entry names it.
fn branch_git_dir(common: &Path, worktree: &Path) -> Option<PathBuf> {
    let regular = std::fs::symlink_metadata(worktree.join(".git"))
        .is_ok_and(|metadata| metadata.file_type().is_file());
    if !regular {
        return None;
    }
    let gitlink = worktree.canonicalize().ok()?.join(".git");
    let entries = std::fs::read_dir(common.join("worktrees")).ok()?;
    entries.flatten().map(|entry| entry.path()).find(|dir| {
        let is_dir = std::fs::symlink_metadata(dir).is_ok_and(|metadata| metadata.is_dir());
        is_dir
            && std::fs::read_to_string(dir.join("gitdir")).is_ok_and(|text| {
                dir.join(text.trim_end_matches(['\n', '\r']))
                    .canonicalize()
                    .is_ok_and(|named| named == gitlink)
            })
    })
}

/// The node's scratch directory, beside the run's worktrees and outside the record.
pub(crate) fn scratch_dir(binding: &RunBinding, key: &NodeKey, try_number: u32) -> PathBuf {
    binding
        .worktree
        .run_dir
        .join(crate::worktrees::SCRATCH_DIR)
        .join(&key.node)
        .join(key.branch_label())
        .join(format!("{}-{try_number}", key.pass))
}

/// The hosts of the task repository's remote, or [`NO_ORIGIN`]: those of the URL `declared` gives
/// the task's repository (under GitHub authority the branch is pushed there, whatever `origin`, which
/// git's `insteadOf` may rewrite, says), else those of `origin`'s push URL.
pub(crate) fn task_remote_hosts(
    git: &Git,
    binding: &RunBinding,
    declared: &[crate::repo_access::RepoAccess],
) -> Result<Vec<String>, String> {
    let remote = || task_remote_url(git, binding);
    crate::repo_access::task_access(declared, &binding.setup.repositories, &remote)
        .and_then(|access| remote_hosts(&access.url))
        .or_else(|| remote().as_deref().and_then(remote_hosts))
        .ok_or_else(|| NO_ORIGIN.to_string())
}

/// The push URL of the task repository's `origin` remote, if it has one. The repository comes
/// from the run's recorded git directory; no tree is asked.
pub(crate) fn task_remote_url(git: &Git, binding: &RunBinding) -> Option<String> {
    let root = repository_of(&binding.worktree.git_dir).ok()?;
    futures::executor::block_on(git.run(&root, &["remote", "get-url", "--push", "origin"])).ok()
}

/// Whether the task repository's configuration has a `remote.origin.url` value. The repository
/// comes from the run's recorded git directory, as in [`task_remote_url`].
pub(crate) fn task_origin_url_configured(git: &Git, binding: &RunBinding) -> bool {
    let Ok(root) = repository_of(&binding.worktree.git_dir) else {
        return false;
    };
    futures::executor::block_on(git.run(&root, &["config", "--get-all", "remote.origin.url"]))
        .is_ok_and(|urls| !urls.is_empty())
}

/// The host of a remote URL and its subdomain pattern: `https://github.com/o/r.git`,
/// `git@github.com:o/r.git` and `ssh://git@github.com:22/o/r.git` all give
/// `["github.com", "*.github.com"]`. `None` for a URL with no host (a local path).
pub(crate) fn remote_hosts(url: &str) -> Option<Vec<String>> {
    let url = url.trim();
    let authority = match url.split_once("://") {
        Some((scheme, rest)) => {
            if scheme.eq_ignore_ascii_case("file") {
                return None;
            }
            rest.split(['/', '?', '#']).next()?
        }
        None => {
            // scp-like: `[user@]host:path`; a path with a slash before any colon is local.
            let (head, _) = url.split_once(':')?;
            if head.contains('/') {
                return None;
            }
            head
        }
    };
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    let host = if let Some(rest) = host.strip_prefix('[') {
        rest.split_once(']')?.0
    } else if url.contains("://") {
        host.split(':').next()?
    } else {
        host
    };
    let host = host.trim().to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    Some(vec![host.clone(), format!("*.{host}")])
}

/// `network` with `@remote` replaced by `hosts`.
pub(crate) fn expand_remote(network: &[String], hosts: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for entry in network {
        if entry == REMOTE_ENTRY {
            out.extend(hosts.iter().cloned());
        } else {
            out.push(entry.clone());
        }
    }
    out
}

#[cfg(test)]
#[path = "dispatch_program_tests.rs"]
mod tests;
