//! Landing checks other features register: the checks that judge a change, the amending
//! checks that may write into it before it lands, the kinds a project's `[[landing.checks]]`
//! entries are parsed by, the folders under `definitions/` check 1 knows, and the live sources
//! that make a task started (some fetched before the checks run). Each registry is a global the app fills from the features' `init`;
//! a landing started with an app reads them, and a project can add its own for one process.

use std::path::Path;
use std::sync::Arc;

use bongos_project_repo_model::Diagnostic;
use bongos_project_repo_model::checks::{
    AmendOutcome, CheckOutcome, CheckPhase, LiveSource, Stamp,
};
use bongos_project_repo_model::{ChangeMeta, ChangeSummary, DefinitionTree, Problem, RelPath};
use bongos_work_model::ProjectFile;
use bongos_workflow_model::NamedHook;
use futures::future::BoxFuture;
use gpui::{App, Global};

use crate::create::ProjectRepo;
use crate::git::{CommitId, TreeId};

/// What a landing check reads. `root` is the materialized tree under check, read-only, and stays
/// valid until the check's `run` future completes; `master_root` is the tree of master the change
/// is based on, materialized the same way (a `script` check runs master's copy of its script).
pub struct CheckInput<'a> {
    pub project: &'a ProjectFile,
    pub master: CommitId,
    pub tree: TreeId,
    pub root: &'a Path,
    pub master_root: &'a Path,
    pub summary: &'a ChangeSummary,
    pub meta: &'a ChangeMeta,
    /// The definition rules of the landing (with the workflow validation hooks): one set for
    /// every check of the run, however the installed rules change meanwhile.
    pub rules: &'a crate::DefinitionRuleSet,
    pub live: &'a bongos_project_repo_model::checks::LiveFacts,
    /// What a check that bounds its own run (a `script` check) waits on.
    pub(crate) timer: crate::landing_queue::Timer,
    /// Every path the change touches, from the repository root.
    pub(crate) changed: &'a [crate::builtin_checks::ChangedFile],
    /// The document write recorded for the change, when it is one.
    pub(crate) document: Option<&'a crate::document_checks::DocumentWrite>,
    /// The record append recorded for the change, when it is one.
    pub(crate) record: Option<&'a crate::record_checks::RecordAppend>,
    /// The git and repository a check that reads commits (a document or record check) reads.
    pub(crate) git: &'a crate::git::Git,
    pub(crate) repository: &'a Path,
}

/// A check a landing runs on the change's tree.
pub trait LandingCheck: Send + Sync + 'static {
    fn name(&self) -> &str;

    fn phase(&self) -> CheckPhase;

    fn applies(&self, _summary: &ChangeSummary) -> bool {
        true
    }

    /// What its result is stored under besides the tree; a different stamp reruns it.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        Stamp::tree(input.tree.0.clone())
    }

    /// Whether a stored pass or fail stands after a rebase that moved master only in files the
    /// change does not touch (a workflow check's judgment; the setting
    /// `project_repository.judgment_survives_unrelated` turns it off). A no verdict never does.
    fn survives_unrelated(&self) -> bool {
        false
    }

    fn run(&self, input: CheckInput) -> BoxFuture<'static, CheckOutcome>;
}

/// A check that may write into the change before it lands (such as a rebalancer). Only Rust
/// code registers one; no `[[landing.checks]]` entry can become one. The landing engine commits
/// what it writes, inside the bounds of an amendment, as an amend commit on the change's branch.
pub trait AmendingCheck: Send + Sync + 'static {
    fn name(&self) -> &str;

    fn applies(&self, _summary: &ChangeSummary) -> bool {
        true
    }

    /// Recomputed in the queue: a difference sends the change back to have it run again.
    fn stamp(&self, input: &CheckInput) -> Stamp {
        Stamp::tree(input.tree.0.clone())
    }

    /// Files under `definitions/` it may write besides task files.
    fn stamp_paths(&self) -> Vec<RelPath> {
        Vec::new()
    }

    /// Looks at the change in `input` and may change the files of the checkout at `writable`.
    fn amend(&self, input: CheckInput, writable: &Path) -> BoxFuture<'static, AmendOutcome>;
}

/// Parses the value a `[[landing.checks]]` entry's `run` table holds under the kind's name.
pub type CheckKindParser =
    Arc<dyn Fn(&toml::Value) -> Result<Arc<dyn LandingCheck>, String> + Send + Sync>;

/// What a [`FolderValidator`] runs over one file of its folder: the file's path relative to
/// `definitions/`, its text and the rule set it runs in. It leaves each finding's `rule` empty;
/// the set stamps the folder's name.
pub type FolderValidatorFn =
    Arc<dyn Fn(&Path, &str, &crate::DefinitionRuleSet) -> Vec<Diagnostic> + Send + Sync>;

/// Validates the files of a registered definition folder, known by its name.
#[derive(Clone)]
pub struct FolderValidator {
    pub name: &'static str,
    pub validate: FolderValidatorFn,
}

impl FolderValidator {
    pub fn new(
        name: &'static str,
        validate: impl Fn(&Path, &str, &crate::DefinitionRuleSet) -> Vec<Diagnostic>
        + Send
        + Sync
        + 'static,
    ) -> Self {
        Self {
            name,
            validate: Arc::new(validate),
        }
    }

    /// A validator of a function that gives problems, named by the function's type: the path of
    /// a function item (or of the closure), so one function always gives the same name.
    pub fn from_problems<F>(validator: F) -> Self
    where
        F: Fn(&Path, &str) -> Vec<Problem> + Send + Sync + 'static,
    {
        Self::new(
            std::any::type_name_of_val(&validator),
            move |path, text, _| {
                validator(path, text)
                    .iter()
                    .map(Diagnostic::from_problem)
                    .collect()
            },
        )
    }
}

/// Whether a todo's workflow resolves in the user's or the shipped workflows (the project's own
/// `workflows/` folder is read from the tree).
pub type WorkflowResolver = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// A live source whose facts are read before the checks run, as plain values, so no check waits
/// on a read that may go to a remote authority. The read is part of the landing: its failure
/// fails the landing, and nothing lands.
pub trait LivePrefetch: Send + Sync + 'static {
    /// Reads the facts the checks of a change whose new tree is `new` need, in `repo`.
    fn fetch(
        &self,
        repo: &ProjectRepo,
        new: &DefinitionTree,
    ) -> BoxFuture<'static, anyhow::Result<Arc<dyn LiveSource>>>;
}

/// Everything registered for landings.
#[derive(Clone, Default)]
pub struct CheckRegistry {
    pub(crate) checks: Vec<Arc<dyn LandingCheck>>,
    pub(crate) amending: Vec<Arc<dyn AmendingCheck>>,
    pub(crate) live: Vec<Arc<dyn LiveSource>>,
    pub(crate) prefetch: Vec<Arc<dyn LivePrefetch>>,
    pub(crate) approval_hooks: Vec<Arc<dyn crate::approval::ApprovalHook>>,
}

impl CheckRegistry {
    /// `self` with what `more` registered added.
    pub(crate) fn merged(mut self, more: &CheckRegistry) -> Self {
        self.checks.extend(more.checks.iter().cloned());
        self.amending.extend(more.amending.iter().cloned());
        self.live.extend(more.live.iter().cloned());
        self.prefetch.extend(more.prefetch.iter().cloned());
        self.approval_hooks
            .extend(more.approval_hooks.iter().cloned());
        self
    }

    /// The names of the landing checks held.
    pub fn check_names(&self) -> impl Iterator<Item = &str> {
        self.checks.iter().map(|check| check.name())
    }

    /// The names of the amending checks held.
    pub fn amending_names(&self) -> impl Iterator<Item = &str> {
        self.amending.iter().map(|check| check.name())
    }

    /// Adds the names of the checks and amending checks held to `rules`.
    fn add_names_to(&self, rules: &mut crate::DefinitionRuleSet) {
        for check in &self.checks {
            rules.add_check_name(check.name());
        }
        for check in &self.amending {
            rules.add_amending(check.name(), &check.stamp_paths());
        }
    }
}

/// What a project copied from the app: the registered checks and the installed rules.
#[derive(Default)]
pub(crate) struct Registered {
    checks: CheckRegistry,
    rules: Arc<crate::DefinitionRuleSet>,
}

impl Registered {
    /// `checks` with the installed `rules` given (none when copied without an app).
    pub(crate) fn of(checks: CheckRegistry, rules: Option<Arc<crate::DefinitionRuleSet>>) -> Self {
        Self {
            rules: rules.unwrap_or_default(),
            checks,
        }
    }
}

/// The checks and definition rules one landing runs all its check runs with, read when it
/// starts ([`ProjectRepo::landing_rules`]).
#[derive(Clone)]
pub(crate) struct LandingRules {
    pub(crate) registry: CheckRegistry,
    pub(crate) rules: Arc<crate::DefinitionRuleSet>,
}

/// Adds `hook` to `hooks` unless a hook of its name is there already; whether it was added.
pub(crate) fn add_named(hooks: &mut Vec<NamedHook>, hook: NamedHook) -> bool {
    if hooks.iter().any(|known| known.name == hook.name) {
        return false;
    }
    hooks.push(hook);
    true
}

#[derive(Default)]
struct GlobalCheckRegistry(CheckRegistry);

impl Global for GlobalCheckRegistry {}

fn global_mut(cx: &mut App) -> &mut CheckRegistry {
    &mut cx.default_global::<GlobalCheckRegistry>().0
}

/// The checks registered in the app.
pub fn registered_checks(cx: &App) -> CheckRegistry {
    cx.try_global::<GlobalCheckRegistry>()
        .map(|global| global.0.clone())
        .unwrap_or_default()
}

pub(crate) fn register_approval_hook(hook: Arc<dyn crate::approval::ApprovalHook>, cx: &mut App) {
    global_mut(cx).approval_hooks.push(hook);
}

/// The registry of landing checks and amending checks.
pub struct LandingChecks;

impl LandingChecks {
    pub fn register(check: Arc<dyn LandingCheck>, cx: &mut App) {
        global_mut(cx).checks.push(check);
    }

    pub fn register_amending(check: Arc<dyn AmendingCheck>, cx: &mut App) {
        global_mut(cx).amending.push(check);
    }
}

/// The sources of "started" besides the state store (active runs, claims, lane ownership).
pub struct LiveSources;

impl LiveSources {
    pub fn register(source: Arc<dyn LiveSource>, cx: &mut App) {
        global_mut(cx).live.push(source);
    }
}

impl ProjectRepo {
    /// Makes this project's landings use the checks registered in the app (besides those added
    /// to the project itself).
    pub fn use_registered_checks(&self, cx: &App) {
        let rules = crate::installed_rules(cx);
        let registered = Registered {
            checks: registered_checks(cx),
            rules,
        };
        *self.engine.registered.lock() = registered;
        self.use_installed_hooks(cx);
    }

    /// The checks a landing of this project runs now.
    pub(crate) fn check_registry(&self) -> CheckRegistry {
        let registered = self.engine.registered.lock().checks.clone();
        let local = self.engine.local.lock().clone();
        registered.merged(&local)
    }

    /// The checks a landing of this project runs now, with the definition rules installed in
    /// the app when it last copied them (and this project's own added). Both are read in one
    /// go, once per landing, so every check run of the landing holds the rules of one build,
    /// whatever is installed or copied meanwhile.
    pub(crate) fn landing_rules(&self) -> LandingRules {
        let (registered, rules) = {
            let registered = self.engine.registered.lock();
            (registered.checks.clone(), registered.rules.clone())
        };
        let local = self.engine.local.lock().clone();
        let local_rules = self.engine.local_rules.lock().clone();
        let rules = if local.checks.is_empty()
            && local.amending.is_empty()
            && local_rules == crate::DefinitionRuleSet::default()
        {
            rules
        } else {
            let mut rules = (*rules).clone();
            rules.add_rules_of(&local_rules);
            local.add_names_to(&mut rules);
            Arc::new(rules)
        };
        LandingRules {
            registry: registered.merged(&local),
            rules,
        }
    }

    /// Adds a landing check to this project's landings only.
    pub fn add_landing_check(&self, check: Arc<dyn LandingCheck>) {
        self.engine.local.lock().checks.push(check);
    }

    /// Adds an amending check to this project's landings only.
    pub fn add_amending_check(&self, check: Arc<dyn AmendingCheck>) {
        self.engine.local.lock().amending.push(check);
    }

    /// Adds definition rules (folders, check kinds with a plain `fn` parser) to this project's
    /// landings only: `add` runs over the project's own rule set.
    #[cfg(any(test, feature = "test-support"))]
    pub fn add_definition_rules(&self, add: impl FnOnce(&mut crate::DefinitionRuleSet)) {
        add(&mut self.engine.local_rules.lock());
    }

    /// Adds an approval hook to this project's landings only.
    pub fn add_approval_hook(&self, hook: Arc<dyn crate::approval::ApprovalHook>) {
        self.engine.local.lock().approval_hooks.push(hook);
    }

    /// Adds a live source to this project's landings only.
    pub fn add_live_source(&self, source: Arc<dyn LiveSource>) {
        self.engine.local.lock().live.push(source);
    }

    /// Adds a live source read before the checks run to this project's landings only.
    pub fn add_live_prefetch(&self, prefetch: Arc<dyn LivePrefetch>) {
        self.engine.local.lock().prefetch.push(prefetch);
    }
}
