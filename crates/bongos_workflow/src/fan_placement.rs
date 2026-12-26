//! Placing a spreading fan-out elsewhere: the seam the runtime offers a spread to
//! ([`FanPlacement`]), what it hands over ([`FanSpec`]) and hears back ([`FanNews`]), and the
//! checks that keep a fan here before it is offered.
//!
//! Also the spread limit of the project's hosted settings, held where workflow validation can
//! read it without depending on the hosted crates. The hosted file's reader sets it; the
//! validation context carries it, and the runtime keeps a fan wider than it here.
//!
//! A fan is kept here (`FanKept`, its keys start as a plain fan-out's) when its branch node reads
//! anything a request cannot carry ([`static_check`]):
//! - a template name other than `item`, an `inputs.<name>` the run has a value for (frozen into
//!   [`FanSpec::inputs`]) or a `nodes.<node>.<field>` of a key upstream of the fan: a succeeded
//!   finish of that node whose branch encloses the fan's (frozen into [`FanSpec::upstream`]).
//!   So `run.*`, `task.*`, `branches.*`, an input with no value and a node not upstream all keep
//!   it;
//! - a checks node with `with.items_from`, which a detached job cannot resolve from the run's
//!   state;
//! - a program node (`script` or a `use` program), which is handed the whole state document of
//!   the run, unless `github_lanes.fan_out_checks` is on: then every resolved input is frozen
//!   into [`FanSpec::inputs`] and the results of the keys whose branch encloses the fan into
//!   [`FanSpec::results`], and its branch reads a document built from them
//!   ([`frozen_branch`], [`state_doc::build_branch`]);
//! - an environment wait (the node polls, is the `wait` program, or one of its keys waits), a
//!   pool (`needs`), a person's question (a gate, or the engine-owned question field), or a
//!   session resumed from an earlier try.
//!
//! Or when it is wider than the spread limit ([`size_check`]); with no limit there is no size
//! check.
//!
//! A list fan (a route with a `to` list and `spread`) has one node per listed branch
//! ([`FanSpec::nodes`]); each distinct node is checked and one kept node keeps the whole fan.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::RwLock;

use bongos_workflow_model::branch_files::BranchRole;
use bongos_workflow_model::definition::{Definition, Node, NodeKind};
use bongos_workflow_model::inputs::Input;
use bongos_workflow_model::state_doc::{self, FrozenBranch};
use bongos_workflow_model::template::references;
use bongos_workflow_model::{Failure, NodeKey, RunState, RunToml};
use serde_json::Value;

pub use bongos_workflow_model::SpreadLimit;

use crate::builtin_nodes::NodeSubject;
use crate::dispatch_agent::object_result;
use crate::lifecycle::{RUN_FILE, definition_copy_dir};
use crate::reports::QUESTION_FIELD;
use crate::runtime::RunBinding;

static SPREAD_LIMIT: RwLock<Option<SpreadLimit>> = RwLock::new(None);

/// Sets the widest spread fan-out a definition may declare; `None` lifts the limit.
pub fn set_spread_limit(limit: Option<SpreadLimit>) {
    let mut held = SPREAD_LIMIT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *held = limit;
}

/// The widest spread fan-out a definition may declare, when there is a limit.
pub fn spread_limit() -> Option<SpreadLimit> {
    SPREAD_LIMIT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

/// Everything a placement needs to run the branches of one spreading fan-out instance without
/// the run's state.
#[derive(Debug, Clone, PartialEq)]
pub struct FanSpec {
    /// The run's id.
    pub run: String,
    /// The run's attempt: the number its attempt directory is named with, 1 when it has none.
    pub attempt: u32,
    pub workflow: String,
    /// `shipped`, `profile` or `project`, from the run's record; empty when it was not read.
    pub layer: String,
    /// The commit the attempt's definition was read from, from the run's record; `None` when
    /// the record names none or was not read.
    pub definition_commit: Option<String>,
    /// The fan-out instance: the key of the node whose route spreads.
    pub fan: NodeKey,
    /// The node each branch runs: the first key's node.
    pub node: String,
    /// The node of each branch, in branch order, one per key. A per-item fan repeats its one
    /// node; a spread list fan names each listed node.
    pub nodes: Vec<String>,
    /// The node of each side branch (`fan_out.beside`), which run after the item branches with
    /// no item; empty for a fan without sides.
    pub sides: Vec<String>,
    /// One item per branch (side branches carry none), in branch order.
    pub items: Vec<Value>,
    /// The branch keys, in branch order: the item keys, then one key per side.
    pub keys: Vec<NodeKey>,
    /// The run's resolved inputs the node reads, by name.
    pub inputs: BTreeMap<String, Value>,
    /// The results of the keys upstream of the fan the node reads, by key.
    pub upstream: BTreeMap<String, Value>,
    /// The results of the keys whose branch encloses the fan, by node, as the state document
    /// holds them ([`frozen_results`]); empty unless a program node of the fan reads them.
    pub results: BTreeMap<String, Value>,
    /// The run branch; empty for a run with no binding.
    pub branch: String,
    /// The task's id; empty for a run with no binding.
    pub task_id: String,
    /// The task's branch (the branch its checkout is on); empty for a run with no binding.
    pub task_branch: String,
    /// The task's primary repository (the first of its repositories), else its checkout's slug;
    /// for a run with no task the declared repository its tree is in ([`declared_repository_of`]);
    /// empty for a run with no binding.
    pub repository: String,
    /// The task's base branch (its `base`); empty when it names none or the run has no binding.
    pub base_branch: String,
    /// What each detached built-in node of the fan froze for its branches
    /// ([`crate::builtin_nodes::DetachedBuiltin::freeze`]), by node; a node that froze nothing
    /// is not here.
    pub frozen: BTreeMap<String, String>,
    /// The names of the files each node of the fan's branches declares, in declared order, by
    /// node; a node that lands no files for this fan is not here.
    pub files: BTreeMap<String, Vec<String>>,
    /// Who started the run, from its facts or its record; `None` when neither was read. A branch
    /// run elsewhere runs under it, so a heal run's branch is held to a heal run's rules.
    pub started_by: Option<bongos_workflow_model::record::StartedBy>,
}

/// What a placement did with a [`FanSpec`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placed {
    /// Its branches run elsewhere under this request.
    Request(String),
    /// It stays here, for this reason.
    Kept(String),
    /// It could not be placed now, for this reason, and waits: nothing is recorded and the
    /// spread is offered again at the next tick of the runtime. The placement answers it at once
    /// until its own next try is due, so the runtime's thread is not held at every tick, and
    /// bounds the wait itself.
    Wait(String),
    /// It could not be placed now and the run gives its task back instead of running the fan
    /// here, as [`FanNews::GiveBack`] does.
    GiveBack { class: String, reason: String },
}

/// What a placement heard of the branches it placed.
#[derive(Debug, Clone, PartialEq)]
pub enum FanNews {
    /// The placed `key` of `run` finished its try, with its typed result or its failure. The
    /// runtime runs no policy proof for a placed key: the placement side owns enforcement of the
    /// tool-call policy for the branches it placed, and reports a violation as a failure here.
    ///
    /// A succeeded finish with a `bundle` (the work a detached built-in left) is adopted first
    /// ([`crate::builtin_nodes::DetachedBuiltin::adopt`]): the result adopting returns is the
    /// key's result, a failed adoption fails the key, and the finish is appended only after.
    ///
    /// `files` are the declared files the branch reported, in slot order, each with its record's
    /// body: a succeeded key of a node that declares files lands them after any adoption and
    /// before its finish ([`crate::branch_files::land_hosted`]).
    Finished {
        run: String,
        key: NodeKey,
        outcome: Result<Value, Failure>,
        cost_usd: f64,
        elapsed_ms: u64,
        bundle: Option<String>,
        files: Vec<bongos_hosted::fan::FinishedFile>,
    },
    /// The placed `key` of `run` came back unfinished (`lost` when its placement was lost).
    Returned {
        run: String,
        key: NodeKey,
        reason: String,
        lost: bool,
    },
    /// The fan of `run` has waited `minutes` for its branches to be taken up.
    Waited {
        run: String,
        fan: NodeKey,
        minutes: u64,
    },
    /// The request `request` of `run` has waited `minutes` for a hosted job and still waits,
    /// under the wait policy `policy`; nothing changes for its keys.
    WaitedLong {
        run: String,
        request: String,
        minutes: u64,
        policy: String,
    },
    /// The request `request` of `run` is gone, and none of its branches ran there: the run
    /// gives its task back with `class` (the word of the hosted end class, such as `fan-waited`
    /// for a wait that does not count, or the class of a loss past its retries, which counts)
    /// for `reason`. The runtime holds the give-back ([`crate::runtime::Runtime::given_back`])
    /// until the run is cancelled by the job that gives it back, whose cancel ends the run as
    /// given back.
    GiveBack {
        run: String,
        request: String,
        class: String,
        reason: String,
    },
}

/// Where the runtime places a spreading fan-out ([`crate::runtime::Runtime::set_fan_placement`]).
/// Every call comes on the runtime's thread.
pub trait FanPlacement: Send {
    /// Places the branches of `spec`; a placement that cannot is [`Placed::Kept`].
    fn place(&mut self, spec: FanSpec) -> Placed;
    /// What happened since the last call, without waiting. A [`FanNews::Finished`] is taken as
    /// proven: the placement side owns policy enforcement for placed branches.
    fn news(&mut self) -> Vec<FanNews>;
    /// The run was cancelled, or ended after placing branches (a join that takes its first
    /// branch ends the rest): whatever of it is placed is given up. Called once per run.
    fn cancel(&mut self, run: &str);
    /// A run loaded from disk (the engine restarted) has keys still placed under `fan`'s
    /// request: the placement takes the request up again and tells its news as before, or
    /// returns the keys it cannot follow. Called once per such fan, before its run's next step.
    /// A placement that cannot adopt leaves the keys placed.
    fn adopt(&mut self, fan: Adopt) {
        let _ = fan;
    }
    /// The width of an auto fan-out of `run` (its task's `repository`) the placement chooses,
    /// between `min_width` and `max_width`: the free slots, never less than `min_width` (the
    /// request then waits for its minimum as any placement does). `None` when the placement
    /// does not choose: the fan then runs at its local width. Called once per fan; the runtime
    /// keeps the answer in the log.
    fn auto_width(
        &mut self,
        run: &str,
        repository: &str,
        min_width: u32,
        max_width: u32,
    ) -> Option<u32> {
        let _ = (run, repository, min_width, max_width);
        None
    }
}

/// The width of an auto fan: the `free` slots, between `min_width` and `max_width`.
pub fn clamp_width(free: u32, min_width: u32, max_width: u32) -> u32 {
    free.max(min_width).min(max_width.max(min_width))
}

/// A fan a run placed before the engine restarted, whose keys are still placed there.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Adopt {
    pub run: String,
    /// As in [`FanSpec::attempt`].
    pub attempt: u32,
    /// The request the fan was placed under.
    pub request: String,
    /// The fan-out instance.
    pub fan: NodeKey,
    /// The node each branch runs.
    pub node: String,
    /// The branch keys the fan placed, in branch order (finished ones among them).
    pub keys: Vec<NodeKey>,
    /// As in [`FanSpec::branch`].
    pub branch: String,
    /// As in [`FanSpec::repository`].
    pub repository: String,
}

/// The fans of run `id` whose keys are still placed, as [`FanPlacement::adopt`] is handed them.
pub(crate) fn adoptions(
    id: &str,
    events: &[bongos_workflow_model::Event],
    binding: Option<&RunBinding>,
    state: &RunState,
) -> Vec<Adopt> {
    if state.is_over() {
        return Vec::new();
    }
    events
        .iter()
        .filter_map(|event| match event {
            bongos_workflow_model::Event::FanPlaced { fan, request, keys } => {
                Some((fan, request, keys))
            }
            _ => None,
        })
        .filter(|(_, request, keys)| {
            keys.iter()
                .any(|key| state.placed.get(key) == Some(*request))
        })
        .map(|(fan, request, keys)| Adopt {
            run: id.to_string(),
            attempt: attempt_of(binding),
            request: request.clone(),
            fan: fan.clone(),
            node: keys.first().map(|key| key.node.clone()).unwrap_or_default(),
            keys: keys.clone(),
            branch: binding
                .map(|binding| binding.worktree.branch.clone())
                .unwrap_or_default(),
            // A fan placed under a repository is adopted under the same one: the binding keeps
            // what placement read.
            repository: binding
                .and_then(|binding| repository_of(binding).ok())
                .unwrap_or_default(),
        })
        .collect()
}

/// The number the run's attempt directory is named with, 1 when it has none.
fn attempt_of(binding: Option<&RunBinding>) -> u32 {
    binding
        .and_then(|binding| binding.attempt_dir.file_name()?.to_str()?.parse().ok())
        .unwrap_or(1)
}

/// The code repository the run's hosted branches clone: for a run with no task, the declared
/// repository its binding resolved ([`RunSetup::project_repository`]), or why there is none, so
/// its fan stays here; for a task run its primary repository (the first of its repositories),
/// else its checkout's slug.
///
/// [`RunSetup::project_repository`]: crate::runtime::RunSetup::project_repository
pub(crate) fn repository_of(binding: &RunBinding) -> Result<String, String> {
    if let Some(resolved) = &binding.setup.project_repository {
        return resolved.clone();
    }
    Ok(binding
        .setup
        .repositories
        .first()
        .cloned()
        .unwrap_or_else(|| binding.checkout.slug.clone()))
}

/// Why the fan of a run with no task stays here when no declared repository matches its tree.
pub const NO_DECLARED_REPOSITORY: &str = "no declared repository matches the run's tree";

/// The declared code repository a run with no task in `tree` works in, which its hosted
/// branches clone: for a repository tree, the entry of `checkouts` (`work.repositories`, each
/// name with its expanded path) whose path is the tree's `repo`; else, and for any tree with no
/// `repo`, the project's only repository of `declared` when it declares exactly one. With no
/// match the reason is [`NO_DECLARED_REPOSITORY`], never the project's slug; a repository tree
/// of a project that declares several, none at its path, is refused naming the path.
pub(crate) fn declared_repository_of(
    tree: Option<&bongos_workflow_model::record::RunTreeRecord>,
    declared: &[String],
    checkouts: &[(String, std::path::PathBuf)],
) -> Result<String, String> {
    use bongos_workflow_model::record::RunTreeRecord;
    let single = || match declared {
        [only] => Ok(only.clone()),
        _ => Err(NO_DECLARED_REPOSITORY.to_string()),
    };
    let Some(RunTreeRecord::Repository { repo, .. }) = tree else {
        return single();
    };
    let wanted = crate::lifecycle::resolved(repo);
    if let Some((name, _)) = checkouts
        .iter()
        .find(|(_, path)| path == repo || crate::lifecycle::resolved(path) == wanted)
    {
        return Ok(name.clone());
    }
    if declared.len() > 1 {
        return Err(format!(
            "the run's repository {} is none of the project's declared repositories ({})",
            repo.display(),
            declared.join(", ")
        ));
    }
    single()
}

/// The base branch of the run's task: the `base` of its file as the work tree joined it, else
/// of the `task.toml` in its directory; empty when it names none or the file is not read. A run
/// with no task has the base its start named, in its checkout's branch.
fn base_branch_of(binding: &RunBinding) -> String {
    if binding.setup.project_repository.is_some() {
        return binding.checkout.branch.clone().unwrap_or_default();
    }
    let base = match &binding.setup.task_source {
        Some(source) => source.file.base.clone(),
        None => {
            bongos_work_model::read_task(&bongos_work_model::layout::task_file(&binding.task_dir))
                .ok()
                .and_then(|file| file.base)
        }
    };
    base.unwrap_or_default()
}

impl FanSpec {
    /// What the branch `key` of this fan reads in place of the run's state, built from the
    /// values frozen into the spec, as the runtime builds it for a branch it runs itself.
    pub fn frozen_branch(&self, key: &NodeKey) -> FrozenBranch {
        FrozenBranch {
            run: self.run.clone(),
            workflow: self.workflow.clone(),
            task_id: self.task_id.clone(),
            branch: self.task_branch.clone(),
            run_branch: self.branch.clone(),
            label: branch_words(&self.fan, key),
            results: self.results.clone(),
        }
    }
}

/// The results of the keys whose branch encloses the spread `fan`, by node, each as the JSON the
/// state document holds ([`state_doc::results_of`]).
pub fn frozen_results(state: &RunState, fan: &NodeKey) -> BTreeMap<String, Value> {
    state_doc::results_of(state, |key| fan.branch.starts_with(&key.branch))
        .into_iter()
        .map(|(node, results)| {
            let value = serde_json::to_value(results).expect("node results always serialize");
            (node, value)
        })
        .collect()
}

/// The branch `key` of the spread `fan` in words: `branch 3 of 'shard'`, by the index in its key.
fn branch_words(fan: &NodeKey, key: &NodeKey) -> String {
    let index = key.branch.last().map_or(0, |(_, index)| *index);
    format!("branch {index} of '{}'", fan.node)
}

/// What the branch `key` of the spread `fan` of run `run` reads in place of the run's state: the
/// run's identity from `binding` (empty without one) and [`frozen_results`] of `state`. The
/// spec's [`FanSpec::frozen_branch`] holds the same values.
pub fn frozen_branch(
    run: &str,
    workflow: &str,
    binding: Option<&RunBinding>,
    state: &RunState,
    fan: &NodeKey,
    key: &NodeKey,
) -> FrozenBranch {
    FrozenBranch {
        run: run.to_string(),
        workflow: binding.map_or_else(|| workflow.to_string(), |binding| binding.workflow.clone()),
        task_id: binding
            .map(|binding| binding.task_id.clone())
            .unwrap_or_default(),
        branch: binding
            .and_then(|binding| binding.checkout.branch.clone())
            .unwrap_or_default(),
        run_branch: binding
            .map(|binding| binding.worktree.branch.clone())
            .unwrap_or_default(),
        label: branch_words(fan, key),
        results: frozen_results(state, fan),
    }
}

/// The spreading fan-out instance `key` is a branch of: a fan the log placed or kept whose node
/// and branch the last level of `key`'s branch names. `None` for any other key.
pub fn spread_fan_of(state: &RunState, key: &NodeKey) -> Option<NodeKey> {
    let ((fan_node, _), outer) = key.branch.split_last()?;
    state
        .fans_handled
        .iter()
        .rev()
        .find(|fan| fan.node == *fan_node && fan.branch == outer)
        .cloned()
}

/// What a placement is handed for the spread `fan` (branch keys `keys`) of run `run`, or why it
/// stays here ([`static_check`]). The node's prompt file is read from the attempt's copy of the
/// definition; the layer and the definition commit from the run's record. A run with no binding
/// has no inputs, branch or repository, and a node of it with a prompt file stays here. With
/// `fan_out_checks` (`github_lanes.fan_out_checks`) a program node is not kept for being one.
pub(crate) fn spec_for(
    run: &str,
    definition: &Definition,
    binding: Option<&RunBinding>,
    state: &RunState,
    fan: &NodeKey,
    keys: &[NodeKey],
    fan_out_checks: bool,
) -> Result<FanSpec, String> {
    // The side keys come last: a fan with `beside` has one key per side node after its items.
    let (fan_node, sides) = sides_of(definition, fan);
    let sides = if sides.len() <= keys.len() {
        sides
    } else {
        Vec::new()
    };
    let item_keys = &keys[..keys.len() - sides.len()];
    let name = match item_keys.first() {
        Some(key) => key.node.clone(),
        None => fan_node
            .filter(|_| !sides.is_empty())
            .ok_or("the spread has no branch")?,
    };
    let nodes: Vec<String> = item_keys.iter().map(|key| key.node.clone()).collect();
    // A list fan (its branches run different nodes) has the node names, from the keys the
    // branches run under, as its items; a per-item fan has the items of its result.
    let items = if nodes.iter().all(|listed| *listed == name) {
        items_of(definition, state, fan)
    } else {
        nodes.iter().cloned().map(Value::String).collect()
    };
    let inputs = binding.map_or(&[][..], |binding| binding.inputs.as_slice());
    // Each distinct node is checked on its own; one kept node keeps the whole fan.
    let mut frozen = Frozen::default();
    let mut checked: Vec<&str> = Vec::new();
    let mut reads_results = false;
    for listed in nodes.iter().chain(&sides) {
        if checked.contains(&listed.as_str()) {
            continue;
        }
        checked.push(listed);
        let node = definition
            .node(listed)
            .ok_or_else(|| format!("the definition has no node '{listed}'"))?;
        let prompt = match &node.prompt {
            None => None,
            Some(file) => {
                let unread =
                    |why: String| format!("the prompt of node '{listed}' cannot be read: {why}");
                let binding =
                    binding.ok_or_else(|| unread("the run has no binding".to_string()))?;
                let path =
                    definition_copy_dir(&binding.attempt_dir, state.definition_rev.unwrap_or(0))
                        .join(&file.value);
                let text = std::fs::read_to_string(&path)
                    .map_err(|error| unread(format!("{}: {error}", path.display())))?;
                Some(text)
            }
        };
        let one = check(
            node,
            state,
            fan,
            keys,
            inputs,
            prompt.as_deref(),
            fan_out_checks,
        )?;
        frozen.inputs.extend(one.inputs);
        frozen.upstream.extend(one.upstream);
        reads_results |= node.kind.value == NodeKind::Program;
    }
    let branch = frozen_branch(
        run,
        &definition.name,
        binding,
        state,
        fan,
        keys.first().ok_or("the spread has no branch")?,
    );
    let record = binding
        .and_then(|binding| std::fs::read_to_string(binding.run_dir.join(RUN_FILE)).ok())
        .and_then(|text| RunToml::parse(&text).ok());
    let attempt = attempt_of(binding);
    let repository = binding.map(repository_of).transpose()?.unwrap_or_default();
    let files = declared_files(definition, &fan.node, &checked);
    Ok(FanSpec {
        run: run.to_string(),
        attempt,
        workflow: branch.workflow,
        layer: record
            .as_ref()
            .map(|record| record.layer.clone())
            .unwrap_or_default(),
        definition_commit: record
            .as_ref()
            .and_then(|record| record.current_attempt())
            .and_then(|attempt| attempt.definition_commit.clone()),
        fan: fan.clone(),
        node: name,
        nodes,
        sides,
        items,
        keys: keys.to_vec(),
        inputs: frozen.inputs,
        upstream: frozen.upstream,
        results: if reads_results {
            branch.results
        } else {
            BTreeMap::new()
        },
        branch: branch.run_branch,
        task_id: branch.task_id,
        task_branch: branch.branch,
        repository,
        base_branch: binding.map(base_branch_of).unwrap_or_default(),
        frozen: BTreeMap::new(),
        files,
        started_by: binding
            .and_then(|binding| binding.setup.facts.started_by)
            .or_else(|| record.as_ref().map(|record| record.started_by)),
    })
}

/// The names of the files each of `nodes` declares, in declared order, by node: only a node that
/// lands files for the fan of `fan_node` ([`crate::branch_files::land_key`]), so a branch job
/// writes a file record for no other.
fn declared_files(
    definition: &Definition,
    fan_node: &str,
    nodes: &[&str],
) -> BTreeMap<String, Vec<String>> {
    let roles = bongos_workflow_model::branch_files::roles(definition);
    nodes
        .iter()
        .filter_map(|name| {
            let node = definition.node(name)?;
            let (BranchRole::Item { fan } | BranchRole::Once { fan }) = roles.get(*name)?;
            (fan == fan_node && !node.files.is_empty()).then(|| {
                let names = node.files.iter().map(|file| file.name.clone()).collect();
                (name.to_string(), names)
            })
        })
        .collect()
}

/// What a spread's branch node reads, frozen for its request.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Frozen {
    pub inputs: BTreeMap<String, Value>,
    pub upstream: BTreeMap<String, Value>,
}

/// Why the spread `fan` with branch `keys` (of the one node `node`) stays here, else what its
/// node reads, frozen: `inputs` are the run's resolved inputs and `prompt` the text of the
/// node's prompt file, when it has one. A program node always stays here.
pub fn static_check(
    node: &Node,
    state: &RunState,
    fan: &NodeKey,
    keys: &[NodeKey],
    inputs: &[Input],
    prompt: Option<&str>,
) -> Result<Frozen, String> {
    check(node, state, fan, keys, inputs, prompt, false)
}

/// [`static_check`], where with `programs` a program node is not kept for being one: it reads
/// every resolved input (frozen, `null` when valueless) and the results [`frozen_results`] gives.
fn check(
    node: &Node,
    state: &RunState,
    fan: &NodeKey,
    keys: &[NodeKey],
    inputs: &[Input],
    prompt: Option<&str>,
    programs: bool,
) -> Result<Frozen, String> {
    let name = &node.name;
    if node.polls.is_some() || node.program() == Some("wait") {
        return Err(format!("node '{name}' waits on its environment"));
    }
    if let Some(key) = keys
        .iter()
        .find(|key| state.env_waits.contains_key(&Some((*key).clone())))
    {
        return Err(format!("{key} waits on its environment"));
    }
    if node.is_checks() && node.with.contains_key("items_from") {
        return Err(format!(
            "node '{name}' reads its items from an earlier node's result"
        ));
    }
    let program = node.kind.value == NodeKind::Program;
    if program && !programs {
        return Err(format!(
            "node '{name}' is a program node and reads the engine state"
        ));
    }
    if node.needs.is_some() {
        return Err(format!("node '{name}' waits for a pool"));
    }
    if node.gate.is_some() {
        return Err(format!("node '{name}' asks a person at its gate"));
    }
    if node.output.iter().any(|field| field.name == QUESTION_FIELD) {
        return Err(format!("node '{name}' may ask a person a question"));
    }
    if let Some(key) = keys.iter().find(|key| {
        state.questions.contains_key(*key)
            || state.replies.contains_key(*key)
            || state.resume_due(key).is_some()
    }) {
        return Err(format!("{key} resumes a session from an earlier try"));
    }
    let mut names = Vec::new();
    if let Some(prompt) = prompt {
        let found = references(prompt)
            .map_err(|error| format!("the prompt of node '{name}' cannot be read: {error}"))?;
        names.extend(found.into_iter().map(|reference| reference.name));
    }
    for value in node.with.values() {
        with_names(value, &mut names)
            .map_err(|error| format!("the `with` of node '{name}' cannot be read: {error}"))?;
    }
    let mut frozen = Frozen::default();
    for read in names {
        freeze(&read, state, fan, inputs, &mut frozen)
            .map_err(|why| format!("node '{name}' reads {read}, {why}"))?;
    }
    if program {
        frozen.inputs.extend(state_doc::input_values(inputs));
    }
    Ok(frozen)
}

/// Every template name in the text values of a `with` value.
fn with_names(
    value: &toml::Value,
    names: &mut Vec<String>,
) -> Result<(), bongos_workflow_model::TemplateError> {
    match value {
        toml::Value::String(text) => {
            names.extend(
                references(text)?
                    .into_iter()
                    .map(|reference| reference.name),
            );
        }
        toml::Value::Array(items) => {
            for item in items {
                with_names(item, names)?;
            }
        }
        toml::Value::Table(table) => {
            for item in table.values() {
                with_names(item, names)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Adds what the template name `read` takes to `frozen`, or says why a request cannot carry it.
fn freeze(
    read: &str,
    state: &RunState,
    fan: &NodeKey,
    inputs: &[Input],
    frozen: &mut Frozen,
) -> Result<(), String> {
    if read == "item" {
        return Ok(());
    }
    if read.starts_with("files.") {
        // A landed file is in this run's attempt directory, which no placed branch can read.
        return Err("a file landed in this run's directory".to_string());
    }
    if let Some(input) = read.strip_prefix("inputs.") {
        let value = inputs
            .iter()
            .find(|candidate| candidate.name == input)
            .and_then(|candidate| candidate.value.as_ref())
            .ok_or("which has no value to freeze into the request")?;
        let value = serde_json::to_value(value).map_err(|error| error.to_string())?;
        frozen.inputs.insert(input.to_string(), value);
        return Ok(());
    }
    if let Some(rest) = read.strip_prefix("nodes.") {
        let node = rest.split('.').next().unwrap_or_default();
        // What a local rendering reads (`add_results`): the fields of every succeeded object
        // result of the node in any branch, a later one over an earlier. The last such finish
        // must be one enclosing the fan.
        let mut merged = serde_json::Map::new();
        let mut last = None;
        for finished in &state.finished {
            if finished.key.node != node {
                continue;
            }
            let Some(fields) = object_result(finished) else {
                continue;
            };
            merged.extend(
                fields
                    .iter()
                    .map(|(field, value)| (field.clone(), value.clone())),
            );
            last = Some(finished);
        }
        let Some(finished) = last.filter(|finished| fan.branch.starts_with(&finished.key.branch))
        else {
            return Err("a result of no key upstream of the fan".to_string());
        };
        frozen
            .upstream
            .insert(finished.key.to_string(), Value::Object(merged));
        return Ok(());
    }
    Err("which is not frozen into the request".to_string())
}

/// Freezes what the branches of a detached built-in node need before they are placed: given the
/// node's program (its `use`), the run and its task, the node and its `with`, the answer of that
/// program's [`crate::builtin_nodes::DetachedBuiltin::freeze`].
pub type Freeze<'a> =
    dyn FnMut(&str, &NodeSubject, &str, &toml::Table) -> Result<Option<String>, String> + 'a;

/// A [`Freeze`] for a runtime ticked with no app to freeze in: a node running one of the
/// `detached` built-ins cannot be frozen, so its fan stays here rather than being placed with
/// nothing frozen; a node running any other program freezes nothing.
pub fn freeze_without_app(
    detached: &BTreeSet<String>,
) -> impl FnMut(&str, &NodeSubject, &str, &toml::Table) -> Result<Option<String>, String> + '_ {
    move |program, _subject, _node, _with| {
        if detached.contains(program) {
            Err(format!(
                "'{program}' is a detached built-in and there is no app to freeze it in"
            ))
        } else {
            Ok(None)
        }
    }
}

/// What the nodes of `spec` that run a built-in by `use` froze for their branches, by node:
/// `freeze` is asked once per distinct such node. A node that cannot be frozen keeps the fan
/// here, for the reason this gives.
pub fn frozen_of(
    definition: &Definition,
    spec: &FanSpec,
    freeze: &mut Freeze,
) -> Result<BTreeMap<String, String>, String> {
    let subject = NodeSubject {
        run: spec.run.clone(),
        task: Some(spec.task_id.clone()).filter(|task| !task.is_empty()),
    };
    let mut frozen = BTreeMap::new();
    let mut asked: Vec<&str> = Vec::new();
    for name in spec.nodes.iter().chain(&spec.sides) {
        if asked.contains(&name.as_str()) {
            continue;
        }
        asked.push(name);
        let Some(node) = definition.node(name) else {
            continue;
        };
        let Some(program) = node.program() else {
            continue;
        };
        match freeze(program, &subject, name, &node.with) {
            Ok(Some(text)) => {
                frozen.insert(name.clone(), text);
            }
            Ok(None) => {}
            Err(why) => {
                return Err(format!(
                    "node '{name}' cannot be frozen for its branches: {why}"
                ));
            }
        }
    }
    Ok(frozen)
}

/// Why `count` branches stay here under `limit`: wider than the limit names its setting. With no
/// limit there is no size check.
pub fn size_check(count: usize, limit: Option<&SpreadLimit>) -> Result<(), String> {
    match limit {
        Some(limit) if count > limit.max_branches as usize => Err(format!(
            "wider than {} ({count} branches, the limit is {})",
            limit.setting, limit.max_branches
        )),
        _ => Ok(()),
    }
}

/// The `to` node and the side nodes (`beside`) of the spreading `fan_out` route of `fan`'s node.
fn sides_of(definition: &Definition, fan: &NodeKey) -> (Option<String>, Vec<String>) {
    definition
        .node(&fan.node)
        .into_iter()
        .flat_map(|node| &node.routes)
        .filter_map(|route| route.fan_out.as_ref())
        .find(|fan_out| fan_out.spread)
        .map_or((None, Vec::new()), |fan_out| {
            (Some(fan_out.to.clone()), fan_out.beside.clone())
        })
}

/// The items the fan `fan` spreads, in branch order: the list its last succeeded result holds
/// under the `over` of its spreading route.
pub fn items_of(definition: &Definition, state: &RunState, fan: &NodeKey) -> Vec<Value> {
    if let Some(width) = state.fan_widths.get(fan) {
        return bongos_workflow_model::scheduler::auto_fan_values(*width);
    }
    let Some(result) = state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.key == *fan && finished.succeeded())
        .find_map(|finished| finished.result.as_ref())
    else {
        return Vec::new();
    };
    definition
        .node(&fan.node)
        .into_iter()
        .flat_map(|node| &node.routes)
        .filter_map(|route| route.fan_out.as_ref())
        .filter(|fan_out| fan_out.spread)
        .find_map(|fan_out| match result.get(&fan_out.over) {
            Some(Value::Array(items)) => Some(items.clone()),
            _ => None,
        })
        .unwrap_or_default()
}
