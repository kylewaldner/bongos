//! Landing checks other features register: the checks that judge a change, the amending
//! checks that may write into it before it lands, the kinds a project's `[[landing.checks]]`
//! entries are parsed by, the folders under `definitions/` check 1 knows, and the live sources
//! that make a task started (some fetched before the checks run). Each registry is a global the app fills from the features' `init`;
//! a landing started with an app reads them, and a project can add its own for one process.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use bongos_project_repo_model::Diagnostic;
use bongos_project_repo_model::checks::{
    AmendOutcome, CheckOutcome, CheckPhase, LiveSource, Stamp,
};
use bongos_project_repo_model::{ChangeMeta, ChangeSummary, DefinitionTree, Problem, RelPath};
use bongos_work_model::ProjectFile;
use bongos_workflow_model::{Definition, DefinitionSource, NamedHook};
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
pub type CheckKindParser = fn(&toml::Value) -> Result<Arc<dyn LandingCheck>, String>;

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
    pub(crate) kinds: BTreeMap<String, CheckKindParser>,
    pub(crate) folders: Vec<(String, FolderValidator)>,
    pub(crate) live: Vec<Arc<dyn LiveSource>>,
    pub(crate) prefetch: Vec<Arc<dyn LivePrefetch>>,
    pub(crate) workflows: Option<WorkflowResolver>,
    pub(crate) hooks: Vec<NamedHook>,
    pub(crate) approval_hooks: Vec<Arc<dyn crate::approval::ApprovalHook>>,
}

impl CheckRegistry {
    /// `self` with what `more` registered added; a kind or resolver of `more` wins.
    pub(crate) fn merged(mut self, more: &CheckRegistry) -> Self {
        self.checks.extend(more.checks.iter().cloned());
        self.amending.extend(more.amending.iter().cloned());
        self.kinds.extend(
            more.kinds
                .iter()
                .map(|(name, parse)| (name.clone(), *parse)),
        );
        self.folders.extend(more.folders.iter().cloned());
        for hook in &more.hooks {
            add_named(&mut self.hooks, hook.clone());
        }
        self.live.extend(more.live.iter().cloned());
        self.prefetch.extend(more.prefetch.iter().cloned());
        self.approval_hooks
            .extend(more.approval_hooks.iter().cloned());
        if more.workflows.is_some() {
            self.workflows = more.workflows.clone();
        }
        self
    }

    /// Whether it holds any definition rule ([`CheckRegistry::definition_rule_set`]).
    fn has_rules(&self) -> bool {
        !(self.checks.is_empty()
            && self.amending.is_empty()
            && self.kinds.is_empty()
            && self.folders.is_empty()
            && self.workflows.is_none()
            && self.hooks.is_empty())
    }
}

/// What a project copied from the app: the registered checks and the installed rules.
#[derive(Default)]
pub(crate) struct Registered {
    checks: CheckRegistry,
    rules: Arc<crate::DefinitionRuleSet>,
}

impl Registered {
    /// `checks` with the rules they hold, as copied without an app.
    pub(crate) fn of(checks: CheckRegistry) -> Self {
        Self {
            rules: Arc::new(checks.definition_rule_set()),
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

/// Changes the definition rules of the app's registry with `change`, then installs them again
/// in the place of [`crate::LEGACY_CONTRIBUTOR`].
fn change_rules(cx: &mut App, change: impl FnOnce(&mut CheckRegistry)) {
    let registry = global_mut(cx);
    change(registry);
    let legacy = registry.definition_rule_set();
    crate::rules::set_legacy(legacy, cx);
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
        change_rules(cx, |registry| registry.checks.push(check));
    }

    pub fn register_amending(check: Arc<dyn AmendingCheck>, cx: &mut App) {
        change_rules(cx, |registry| registry.amending.push(check));
    }

    /// Resolves a todo's workflow in the user's and the shipped workflows for check 4.
    pub fn register_workflow_resolver(resolver: WorkflowResolver, cx: &mut App) {
        change_rules(cx, |registry| registry.workflows = Some(resolver));
    }
}

/// The kinds of check a `[[landing.checks]]` entry's `run` names. `script` is built in.
pub struct CheckKinds;

impl CheckKinds {
    pub fn register(kind_name: &str, parse: CheckKindParser, cx: &mut App) {
        change_rules(cx, |registry| {
            registry.kinds.insert(kind_name.to_string(), parse);
        });
    }
}

/// Folders under `definitions/` that other features own, with the validator check 1 runs over
/// each of their files.
pub struct DefinitionFolders;

impl DefinitionFolders {
    pub fn register(
        name: &str,
        validator: impl Fn(&Path, &str) -> Vec<Problem> + Send + Sync + 'static,
        cx: &mut App,
    ) {
        Self::register_validator(name, FolderValidator::from_problems(validator), cx);
    }

    /// Registers the folder `name` with `validator`.
    pub fn register_validator(name: &str, validator: FolderValidator, cx: &mut App) {
        change_rules(cx, |registry| {
            registry.folders.push((name.to_string(), validator));
        });
    }

    /// Registers every folder and every workflow validation hook of `rules`, in order.
    pub fn register_all(rules: &crate::DefinitionRuleSet, cx: &mut App) {
        for (name, validator) in rules.folders() {
            Self::register_validator(name, validator.clone(), cx);
        }
        for hook in rules.hooks() {
            Self::register_named_hook(hook.clone(), cx);
        }
    }

    /// Registers the workflow validation `hook`; a second hook of its name is not added.
    pub fn register_named_hook(hook: NamedHook, cx: &mut App) {
        change_rules(cx, |registry| {
            add_named(&mut registry.hooks, hook);
        });
    }

    /// Registers the workflow validation function `hook`; registering it twice keeps one.
    pub fn register_hook<F>(hook: F, cx: &mut App)
    where
        F: Fn(&Definition, &dyn DefinitionSource) -> Vec<bongos_workflow_model::Diagnostic>
            + Send
            + Sync
            + 'static,
    {
        Self::register_named_hook(NamedHook::from_fn(hook), cx);
    }

    /// Takes the workflow validation function `hook` out again, as when its feature is turned
    /// off.
    pub fn unregister_hook<F>(hook: F, cx: &mut App)
    where
        F: Fn(&Definition, &dyn DefinitionSource) -> Vec<bongos_workflow_model::Diagnostic>
            + Send
            + Sync
            + 'static,
    {
        let name = std::any::type_name_of_val(&hook);
        change_rules(cx, |registry| {
            registry.hooks.retain(|known| known.name != name)
        });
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
            checks: registered_checks(cx).with_rules_of(&rules),
            rules,
        };
        *self.engine.registered.lock() = registered;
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
        let rules = if local.has_rules() {
            let mut rules = (*rules).clone();
            rules.add_rules_of(&local.definition_rule_set());
            Arc::new(rules)
        } else {
            rules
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

    /// Adds a check kind to this project's landings only.
    pub fn add_check_kind(&self, kind_name: &str, parse: CheckKindParser) {
        self.engine
            .local
            .lock()
            .kinds
            .insert(kind_name.to_string(), parse);
    }

    /// Adds a definition folder to this project's landings only.
    pub fn add_definition_folder(
        &self,
        name: &str,
        validator: impl Fn(&Path, &str) -> Vec<Problem> + Send + Sync + 'static,
    ) {
        self.engine
            .local
            .lock()
            .folders
            .push((name.to_string(), FolderValidator::from_problems(validator)));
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
