//! The hosted plan: one value that the workflow generator and the requirements list both read, so
//! the list cannot differ from what runs.
//!
//! [`HostedPlan::build`] is the pure union of the hosted settings (`github.toml`), the lane table
//! (which kinds are hosted, on which runner label), the project's declared code repositories and
//! gate rules, and the profiles that select runners: hosted kinds with labels and caps,
//! repositories and their tokens, every secret with its purpose, the scope its token should have,
//! where it is stored and the kinds whose nodes receive it, caches, the workflow host, switches,
//! timing, gate rules that do not ask, and the release pin.
//!
//! A project with no hosted kind gives [`HostedPlan::default`], which is empty, and no error. A
//! project with one that cannot be planned gives every [`PlanError`] found.
//!
//! The registry of engine-only secrets lives with the project profile, a crate this model does not
//! depend on, so the names are derived here from the same settings it holds: the project token,
//! the wake token, the Actions credential (unless it is the job's own token) and, with alerts on,
//! the alert token.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use bongos_lanes_model::{LaneKind, LaneTable};
use bongos_project_profile_model::Profile;
use bongos_project_profile_model::format::{CacheBudget, CacheSave};
use bongos_project_profile_model::scope::{Target, VariableScope};
use bongos_project_repo_model::{
    DeclaredRepository, GateRule, RepositoryToken, declared_repositories, gate_rules,
};
use bongos_work_model::ProjectFile;

use crate::budget::{Derived, derive};
use crate::cache_key;
use crate::platform::Platform;
use crate::tokens::TokenRef;
use crate::{CacheSettings, Caps, FanSettings, HostedSettings, Switches, Timing, Tokens};

/// What a token of the project repository should be able to do.
pub const SCOPE_PROJECT_TOKEN: &str =
    "contents and pull requests of the project repository, read and write, and nothing else";
/// The project repository's URL is a value, not a credential.
pub const SCOPE_PROJECT_REPOSITORY: &str = "none: it holds a clone URL, not a credential";
/// The Actions credential, when it is a secret and not the job's own token.
pub const SCOPE_ACTIONS: &str =
    "actions: write on the workflow host (starts and cancels runs) and nothing else";
/// The wake token, held by the project repository when another repository hosts the workflows.
pub const SCOPE_WAKE: &str =
    "permission to send a repository dispatch to the workflow host and nothing else";
/// The agent's credential.
pub const SCOPE_AGENT: &str = "what the agent needs, as its provider issues it";
/// A secret a profile declares.
pub const SCOPE_PROFILE: &str = "what the tools that read it need, and nothing more";

/// A runner label that is a moving alias.
const MOVING_LABEL_SUFFIX: &str = "-latest";

/// Where the workflows run.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WorkflowHost {
    /// The project repository itself.
    #[default]
    ProjectRepository,
    /// A declared code repository, by name.
    Repository(String),
}

impl WorkflowHost {
    /// Whether the workflows run in a repository other than the project repository (so a wake
    /// workflow and token are needed).
    pub fn is_separate(&self) -> bool {
        matches!(self, WorkflowHost::Repository(_))
    }
}

/// A hosted lane kind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanKind {
    pub name: String,
    /// The runner label of `runs-on`.
    pub label: String,
    /// The label ends in `-latest`: the provider moves it, so the requirements list warns.
    pub moving_label: bool,
    /// The most jobs of this kind at once: its entry in `caps.kind`, else 1.
    pub cap: u32,
    /// The profiles whose `[runner] labels` hold the label, in the order given.
    pub profiles: Vec<String>,
    /// The platform of the label.
    pub platform: Platform,
}

/// A declared code repository of a project with a hosted kind; its token is always set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanRepository {
    pub name: String,
    pub url: String,
    pub default_branch: Option<String>,
    pub merge_method: String,
    pub merge_is_ship: bool,
    pub deployments: bool,
    /// The secret name of the repository's token: its default token's secret.
    pub token: String,
    /// The secret name of a read-only token, when declared.
    pub read_token: Option<String>,
    /// Whether this repository hosts the workflows.
    pub is_host: bool,
    /// The tokens of the repository's `tokens` table, in name order; empty when it declares only
    /// `token`.
    pub tokens: Vec<PlanToken>,
}

/// One named token of a code repository, by its secret's name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanToken {
    pub name: String,
    /// The secret's name, never its value.
    pub secret: String,
    pub purpose: String,
    /// Whether it may merge to the default branch.
    pub merges: bool,
    /// Whether it is the repository's default token.
    pub default: bool,
}

impl PlanRepository {
    /// Whether `token` is the repository's default token: declared so, and the secret `token`
    /// names. Every other named token is mapped only where a profile binds it.
    pub fn is_default_token(&self, token: &PlanToken) -> bool {
        token.default && token.secret == self.token
    }

    /// The name of the default token, for a repository with a `tokens` table.
    pub fn default_token_name(&self) -> Option<&str> {
        self.tokens
            .iter()
            .find(|token| self.is_default_token(token))
            .map(|token| token.name.as_str())
    }

    /// Every secret name of the repository's tokens, the default first, without repeats; never
    /// the read token.
    pub fn token_secrets(&self) -> Vec<&str> {
        let mut out = vec![self.token.as_str()];
        for token in &self.tokens {
            if !out.contains(&token.secret.as_str()) {
                out.push(token.secret.as_str());
            }
        }
        out
    }

    /// The repository's token, by name.
    pub fn token_ref(&self) -> TokenRef {
        TokenRef::new(self.token.as_str())
    }

    /// The repository's read-only token, by name, when declared.
    pub fn read_token_ref(&self) -> Option<TokenRef> {
        self.read_token.as_deref().map(TokenRef::new)
    }

    /// The repository as a project declares it, with its token always named.
    pub fn to_declared(&self) -> DeclaredRepository {
        DeclaredRepository {
            name: self.name.clone(),
            url: self.url.clone(),
            default_branch: self.default_branch.clone(),
            setup_command: None,
            merge_method: self.merge_method.clone(),
            merge_is_ship: self.merge_is_ship,
            deployments: self.deployments,
            branch_template: None,
            token: Some(self.token.clone()),
            read_token: self.read_token.clone(),
            named_tokens: self
                .tokens
                .iter()
                .map(|token| RepositoryToken {
                    name: token.name.clone(),
                    secret: token.secret.clone(),
                    purpose: token.purpose.clone(),
                    merges: token.merges,
                    default: token.default,
                })
                .collect(),
        }
    }
}

/// What a secret is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SecretRole {
    ProjectToken,
    ProjectRepository,
    Actions,
    Wake,
    Agent,
    RepositoryToken,
    RepositoryReadToken,
    Profile,
    /// The `[alerts] token`: the dispatcher's issues-only token for the alert repository.
    AlertToken,
}

/// The repository whose Actions secrets hold a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretHome {
    /// The workflow host (the project repository when the host is not separate).
    Host,
    /// The project repository.
    ProjectRepository,
}

/// A kind whose nodes receive a secret, and the profile variable that binds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretReceiver {
    pub kind: String,
    pub profile: String,
    /// The variable's scope (`all`, `kind:<name>`, `lane:<name>`); it reaches the kind.
    pub scope: VariableScope,
    /// The environment variable the node sees it as.
    pub variable: String,
}

/// A secret by name, never its value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanSecret {
    pub name: String,
    pub role: SecretRole,
    pub purpose: String,
    /// What the token behind it should be able to do.
    pub scope: String,
    /// The code repository it belongs to, for a repository token.
    pub repository: Option<String>,
    /// The token of the repository's `tokens` table it holds, by name; `None` for every other
    /// secret and for the token of a repository that declares only `token`.
    pub token: Option<String>,
    pub home: SecretHome,
    /// Whether the lane workflow maps it into the job's `env`.
    pub in_lane_env: bool,
    /// Whether it must never be bound to a node.
    pub engine_only: bool,
    /// The nodes that receive it, by variable; empty for an engine-only secret.
    pub receivers: Vec<SecretReceiver>,
}

/// A profile's cache and the kinds that use it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanCache {
    pub profile: String,
    pub name: String,
    pub paths: Vec<String>,
    pub key_files: Vec<String>,
    pub key_env: Vec<String>,
    /// The hosted kinds that restore it: those running on the profile.
    pub kinds: Vec<String>,
    /// The kinds that save it; empty for `save = "never"`.
    pub saved_by: Vec<String>,
    /// The keyed fields, for a cache that declares any; `None` for a plain cache.
    pub keyed: Option<KeyedCache>,
}

/// The keyed fields of a cache (`[cache] keyed` on, see [`crate::cache_key`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyedCache {
    /// The cache's namespace, `bongos.<profile>.<cache>.`.
    pub namespace: String,
    /// The files whose blob shas enter the key (`key_files`).
    pub key_files: Vec<String>,
    /// The folders whose files enter the key (`key_files_in`).
    pub key_files_in: Vec<String>,
    /// The prefixes a restore tries, expanded ([`crate::cache_key::restore_list`]).
    pub restore: Vec<String>,
    /// The lane kind or job that writes the cache, when declared.
    pub writer: Option<String>,
    /// How many saved versions to keep, when declared.
    pub keep: Option<u32>,
    /// Which of the run's cache budget the cache takes.
    pub budget: CacheBudget,
    /// The commands whose output enters the key (`key_toolchain`); read only under the cache
    /// limits setting ([`HostedPlan::cache_limits`]).
    pub key_toolchain: Vec<String>,
    /// The most bytes the cache may take (`max_bytes`), when declared; read only under the cache
    /// limits setting.
    pub max_bytes: Option<u64>,
}

/// A profile's `[warm]` run: a scheduled job that keeps its keyed caches warm.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanWarm {
    pub profile: String,
    /// The runner label of the job: the first hosted kind's label on the profile, else the
    /// profile's first label.
    pub label: Option<String>,
    /// The declared code repository whose tree gives the key files, by name.
    pub repository: String,
    /// What the warm run runs.
    pub run: String,
    pub env: BTreeMap<String, String>,
    pub every_hours: Option<u32>,
    pub minutes: Option<u32>,
}

/// A branch of a declared code repository that a `push` trigger watches: a push to it wakes the
/// dispatcher when that repository hosts the workflows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PushBranch {
    /// The declared code repository, by name.
    pub repository: String,
    pub branch: String,
}

/// What the generator and the requirements list read.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HostedPlan {
    pub kinds: Vec<PlanKind>,
    pub repositories: Vec<PlanRepository>,
    pub secrets: Vec<PlanSecret>,
    pub caches: Vec<PlanCache>,
    /// The profiles' `[warm]` runs, in profile order.
    pub warm: Vec<PlanWarm>,
    pub host: WorkflowHost,
    /// The hosted kind that runs a trigger's workflow action.
    pub trigger_kind: Option<String>,
    pub release_source: Option<String>,
    /// `[release] version` of `project.toml`: `None` means the newest release listed.
    pub release_pin: Option<String>,
    pub switches: Switches,
    pub caps: Caps,
    /// Under the job budget (`github_lanes.job_budget`): every cap as derived, with its source.
    /// `caps` and each kind's `cap` then hold the derived numbers.
    pub budget: Option<Derived>,
    pub timing: Timing,
    /// The `[fan]` table: the branch jobs' length and cache.
    pub fan: FanSettings,
    /// The `[cache]` table: the keyed caches switch, quota and restore limit.
    pub cache: CacheSettings,
    /// The secret names, as set (`actions` may be [`crate::JOB_TOKEN`]).
    pub tokens: Tokens,
    /// The gate rules that do not ask (`ask = false`): the ones that let work through.
    pub gates_not_asked: Vec<GateRule>,
    /// The branches the project's `push` triggers watch; [`HostedPlan::build`] leaves it empty,
    /// since the triggers are read from the definitions ([`HostedPlan::with_push_branches`]).
    pub push_branches: Vec<PushBranch>,
    /// Whether the hosted setup is kept warm (`github_lanes.warm_setup`); [`HostedPlan::build`]
    /// leaves it off, since the setting is read by the caller.
    pub warm_setup: bool,
    /// Whether the cache limits apply (`github_lanes.cache_limits`); [`HostedPlan::build`] leaves
    /// it off, since the setting is read by the caller.
    pub cache_limits: bool,
}

/// A reason a plan cannot be built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// `caps.kind` has an entry for a name that is no hosted kind of the lane table.
    UnknownCapKind { kind: String },
    /// There is a hosted kind and `trigger_kind` is not set.
    MissingTriggerKind,
    /// `trigger_kind` names something that is no hosted kind.
    TriggerKindNotHosted { kind: String },
    /// A declared code repository has no `token`.
    RepositoryWithoutToken { repository: String },
    /// A declared code repository's `token` is the project token's name.
    RepositoryUsesProjectToken { repository: String, secret: String },
    /// A profile variable binds a secret that only the engine may hold.
    EngineOnlySecretBound {
        profile: String,
        scope: String,
        variable: String,
        secret: String,
    },
    /// `workflow_host` names a repository the project does not declare.
    UndeclaredHost { host: String },
    /// A profile declares a keyed cache or a `[warm]` table while `[cache] keyed` is off.
    KeyedCachesOff { profile: String },
    /// A `[warm]` table names no repository and the project declares several (or none).
    WarmRepositoryRequired { profile: String },
    /// `[warm] repository` names a repository the project does not declare.
    UnknownWarmRepository { profile: String, repository: String },
    /// The warm repository's URL is not a GitHub repository.
    WarmRepositoryNotOnGithub { repository: String },
    /// The `[alerts] token` is also the name of a declared code repository's token.
    AlertTokenIsRepositoryToken { repository: String, secret: String },
    /// The `[alerts] token` is also the project, wake or Actions token's name.
    AlertTokenIsEngineToken { secret: String, which: &'static str },
    /// A named token other than a repository's default uses a secret that another secret of the
    /// hosted setup also uses, so it would reach every job that holds that one.
    NamedTokenShared {
        repository: String,
        token: String,
        secret: String,
    },
}

impl fmt::Display for PlanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanError::UnknownCapKind { kind } => write!(
                f,
                "caps.kind names \"{kind}\", which is not a hosted lane kind of the lane table"
            ),
            PlanError::MissingTriggerKind => write!(
                f,
                "trigger_kind is not set; name the hosted kind that runs a trigger's workflow"
            ),
            PlanError::TriggerKindNotHosted { kind } => write!(
                f,
                "trigger_kind names \"{kind}\", which is not a hosted lane kind of the lane table"
            ),
            PlanError::RepositoryWithoutToken { repository } => write!(
                f,
                "code repository \"{repository}\" has no token; declare the name of its secret"
            ),
            PlanError::RepositoryUsesProjectToken { repository, secret } => write!(
                f,
                "code repository \"{repository}\" uses the project token's name \"{secret}\"; \
                 give it a token of its own"
            ),
            PlanError::EngineOnlySecretBound {
                profile,
                scope,
                variable,
                secret,
            } => write!(
                f,
                "profile \"{profile}\" binds variable {variable} (scope {scope}) to secret \
                 \"{secret}\", which only the engine may hold"
            ),
            PlanError::UndeclaredHost { host } => write!(
                f,
                "workflow_host names \"{host}\", which is not a declared code repository"
            ),
            PlanError::KeyedCachesOff { .. } => write!(
                f,
                "keyed caches are off: set `[cache] keyed = true` in github.toml"
            ),
            PlanError::WarmRepositoryRequired { profile } => write!(
                f,
                "profile \"{profile}\" has a [warm] table without a repository, and the project \
                 does not declare exactly one code repository; name the declared code repository \
                 whose key files it reads"
            ),
            PlanError::UnknownWarmRepository {
                profile,
                repository,
            } => write!(
                f,
                "profile \"{profile}\" warms repository \"{repository}\", which is not a declared \
                 code repository"
            ),
            PlanError::WarmRepositoryNotOnGithub { repository } => write!(
                f,
                "warm repository `{repository}` is not on github.com; its key files are read \
                 through the GitHub contents API"
            ),
            PlanError::AlertTokenIsRepositoryToken { repository, secret } => write!(
                f,
                "[alerts] token \"{secret}\" is also the token of code repository \
                 \"{repository}\"; give the alerts an issues-only token of their own"
            ),
            PlanError::AlertTokenIsEngineToken { secret, which } => write!(
                f,
                "[alerts] token \"{secret}\" is also the name of the {which} token; \
                 give the alerts an issues-only token of their own"
            ),
            PlanError::NamedTokenShared {
                repository,
                token,
                secret,
            } => write!(
                f,
                "token {token} of code repository \"{repository}\" uses secret \"{secret}\", \
                 which another token of the hosted setup also uses; give it a secret of its own"
            ),
        }
    }
}

impl std::error::Error for PlanError {}

impl HostedPlan {
    /// The kinds whose lane files take a firing input: the trigger kind alone.
    pub fn firing_kinds(&self) -> Vec<&PlanKind> {
        self.kinds
            .iter()
            .filter(|kind| self.trigger_kind.as_deref() == Some(kind.name.as_str()))
            .collect()
    }

    /// Whether the project has no hosted kind: no lane or wake file is generated and nothing is required.
    pub fn is_empty(&self) -> bool {
        self.kinds.is_empty()
    }

    /// Whether the generator writes the fan workflow: a hosted kind and a `caps.fan_out` above 0.
    pub fn has_fan_file(&self) -> bool {
        !self.is_empty() && self.caps.fan_out > 0
    }

    /// Whether `secret` is a code repository's token other than its default: a named token such
    /// as `ship`, mapped only into the lane files of the kinds a profile variable binding it
    /// reaches, and into no other file.
    pub fn is_scoped_token(&self, secret: &PlanSecret) -> bool {
        if secret.role != SecretRole::RepositoryToken {
            return false;
        }
        let Some(name) = secret.token.as_deref() else {
            return false;
        };
        let default = self
            .repositories
            .iter()
            .find(|repository| secret.repository.as_deref() == Some(repository.name.as_str()))
            .and_then(PlanRepository::default_token_name);
        default != Some(name)
    }

    /// The secret names the fan workflow's branch job holds in its `env`, sorted and without
    /// repeats: the project token and repository URL, the code repositories' default tokens
    /// (never another named token or a read token) and the agent's credential. Empty without a
    /// fan file.
    pub fn fan_branch_env_names(&self) -> Vec<&str> {
        if !self.has_fan_file() {
            return Vec::new();
        }
        let names: BTreeSet<&str> = self
            .secrets
            .iter()
            .filter(|secret| secret.in_lane_env)
            .filter(|secret| {
                matches!(
                    secret.role,
                    SecretRole::ProjectToken
                        | SecretRole::ProjectRepository
                        | SecretRole::RepositoryToken
                        | SecretRole::Agent
                )
            })
            .filter(|secret| !self.is_scoped_token(secret))
            .map(|secret| secret.name.as_str())
            .collect();
        names.into_iter().collect()
    }

    /// The code repositories' default token names the dispatcher's `env` holds on top of its own
    /// with a fan file (its pass deletes the refs of finished fans), sorted and without repeats.
    pub fn fan_dispatcher_token_names(&self) -> Vec<&str> {
        if !self.has_fan_file() {
            return Vec::new();
        }
        let names: BTreeSet<&str> = self
            .secrets
            .iter()
            .filter(|secret| secret.role == SecretRole::RepositoryToken)
            .filter(|secret| !self.is_scoped_token(secret))
            .map(|secret| secret.name.as_str())
            .collect();
        names.into_iter().collect()
    }

    /// The names every job that runs the engine maps into `env` (each lane file and the verify
    /// file), sorted and without repeats: every secret of the lane `env` but the scoped tokens
    /// ([`Self::is_scoped_token`]).
    pub fn lane_env_names(&self) -> Vec<&str> {
        let names: BTreeSet<&str> = self
            .secrets
            .iter()
            .filter(|secret| secret.in_lane_env && !self.is_scoped_token(secret))
            .map(|secret| secret.name.as_str())
            .collect();
        names.into_iter().collect()
    }

    /// The names the lane file of `kind` maps into `env`, sorted and without repeats:
    /// [`Self::lane_env_names`] and each scoped token a profile variable of the kind binds.
    pub fn lane_env_names_of(&self, kind: &str) -> Vec<&str> {
        let names: BTreeSet<&str> = self
            .secrets
            .iter()
            .filter(|secret| secret.in_lane_env)
            .filter(|secret| {
                !self.is_scoped_token(secret)
                    || secret
                        .receivers
                        .iter()
                        .any(|receiver| receiver.kind == kind)
            })
            .map(|secret| secret.name.as_str())
            .collect();
        names.into_iter().collect()
    }

    /// Builds the plan with the job budget off, or returns every problem found.
    pub fn build(
        project: &ProjectFile,
        hosted: &HostedSettings,
        lanes: &LaneTable,
        profiles: &[Profile],
    ) -> Result<HostedPlan, Vec<PlanError>> {
        Self::build_with_budget(project, hosted, lanes, profiles, false)
    }

    /// Builds the plan; with `budget` (`github_lanes.job_budget`) the caps come from
    /// [`crate::budget::derive`] instead of the settings as written.
    pub fn build_with_budget(
        project: &ProjectFile,
        hosted: &HostedSettings,
        lanes: &LaneTable,
        profiles: &[Profile],
        budget: bool,
    ) -> Result<HostedPlan, Vec<PlanError>> {
        let hosted_kinds: Vec<&LaneKind> = lanes.kinds.iter().filter(|k| k.is_hosted()).collect();
        if hosted_kinds.is_empty() {
            return Ok(HostedPlan::default());
        }
        let declared = declared_repositories(project);
        let mut errors = Vec::new();

        for kind in hosted.caps.kinds.keys() {
            if !hosted_kinds.iter().any(|k| &k.name == kind) {
                errors.push(PlanError::UnknownCapKind { kind: kind.clone() });
            }
        }
        match &hosted.trigger_kind {
            None => errors.push(PlanError::MissingTriggerKind),
            Some(kind) if !hosted_kinds.iter().any(|k| &k.name == kind) => {
                errors.push(PlanError::TriggerKindNotHosted { kind: kind.clone() });
            }
            Some(_) => {}
        }
        let host = match &hosted.workflow_host {
            None => WorkflowHost::ProjectRepository,
            Some(name) => {
                if !declared.iter().any(|repository| &repository.name == name) {
                    errors.push(PlanError::UndeclaredHost { host: name.clone() });
                }
                WorkflowHost::Repository(name.clone())
            }
        };
        for repository in &declared {
            match repository.token.as_deref() {
                None => errors.push(PlanError::RepositoryWithoutToken {
                    repository: repository.name.clone(),
                }),
                Some(token) if hosted.tokens.project.as_deref() == Some(token) => {
                    errors.push(PlanError::RepositoryUsesProjectToken {
                        repository: repository.name.clone(),
                        secret: token.to_string(),
                    });
                }
                Some(_) => {}
            }
            for named in scoped_tokens(repository) {
                if hosted.tokens.project.as_deref() == Some(named.secret.as_str()) {
                    errors.push(PlanError::RepositoryUsesProjectToken {
                        repository: repository.name.clone(),
                        secret: named.secret.clone(),
                    });
                }
            }
            let repository_tokens = [
                repository.token.as_deref(),
                repository.read_token.as_deref(),
            ];
            let named_secrets = repository
                .named_tokens
                .iter()
                .map(|named| named.secret.as_str());
            if let Some(secret) = alert_token(hosted)
                && hosted
                    .alerts
                    .token_is_any_of(repository_tokens.into_iter().flatten().chain(named_secrets))
            {
                errors.push(PlanError::AlertTokenIsRepositoryToken {
                    repository: repository.name.clone(),
                    secret: secret.to_string(),
                });
            }
        }
        errors.extend(shared_named_tokens(hosted, &declared));
        if let Some(secret) = alert_token(hosted) {
            let tokens = &hosted.tokens;
            for (which, name) in [
                ("project", tokens.project.as_deref()),
                ("wake", tokens.wake.as_deref()),
                ("Actions", tokens.actions.as_deref()),
            ] {
                if name == Some(secret) {
                    errors.push(PlanError::AlertTokenIsEngineToken {
                        secret: secret.to_string(),
                        which,
                    });
                }
            }
        }
        let engine_only = engine_only_names(hosted);
        for profile in profiles {
            for variable in &profile.variable {
                if let Some(secret) = variable.secret.as_deref()
                    && engine_only.contains(secret)
                {
                    errors.push(PlanError::EngineOnlySecretBound {
                        profile: profile.name.clone(),
                        scope: variable.scope.clone(),
                        variable: variable.name.clone(),
                        secret: secret.to_string(),
                    });
                }
            }
        }
        for profile in profiles {
            let keyed = profile.cache.iter().any(cache_key::is_keyed);
            if !hosted.cache.keyed {
                if keyed || profile.warm.is_some() {
                    errors.push(PlanError::KeyedCachesOff {
                        profile: profile.name.clone(),
                    });
                }
                continue;
            }
            let Some(warm) = &profile.warm else {
                continue;
            };
            match warm_repository(&warm.repository, &declared) {
                None if warm.repository.is_empty() => {
                    errors.push(PlanError::WarmRepositoryRequired {
                        profile: profile.name.clone(),
                    });
                }
                None => errors.push(PlanError::UnknownWarmRepository {
                    profile: profile.name.clone(),
                    repository: warm.repository.clone(),
                }),
                Some(repository) => {
                    if cache_key::github_repo(&repository.url).is_none() {
                        errors.push(PlanError::WarmRepositoryNotOnGithub {
                            repository: repository.name.clone(),
                        });
                    }
                }
            }
        }
        if !errors.is_empty() {
            return Err(errors);
        }

        let names: Vec<String> = hosted_kinds.iter().map(|k| k.name.clone()).collect();
        let derived = budget.then(|| derive(hosted, &names));
        let mut caps = hosted.caps.clone();
        if let Some(d) = &derived {
            caps.account_jobs = d.account.number;
            caps.reserve_jobs = d.reserve.number;
            caps.total = d.total.number;
            caps.fan_out = d.fan_out.number;
        }
        let kind_cap = |name: &str| match &derived {
            Some(d) => d
                .shares
                .iter()
                .find(|(kind, _, _)| kind == name)
                .map_or_else(|| hosted.caps.kind_cap(name), |(_, _, cap)| *cap),
            None => hosted.caps.kind_cap(name),
        };
        let kinds: Vec<PlanKind> = hosted_kinds
            .iter()
            .map(|kind| {
                let label = kind.runner.as_ref().map(|r| r.value.clone());
                let label = label.unwrap_or_default();
                PlanKind {
                    name: kind.name.clone(),
                    moving_label: label.ends_with(MOVING_LABEL_SUFFIX),
                    cap: kind_cap(&kind.name),
                    profiles: profiles
                        .iter()
                        .filter(|profile| profile.runner.labels.contains(&label))
                        .map(|profile| profile.name.clone())
                        .collect(),
                    platform: Platform::from_label(&label),
                    label,
                }
            })
            .collect();

        let host_name = match &host {
            WorkflowHost::Repository(name) => Some(name.as_str()),
            WorkflowHost::ProjectRepository => None,
        };
        let repositories: Vec<PlanRepository> = declared
            .iter()
            .map(|repository| plan_repository(repository, host_name))
            .collect();

        let receivers = receivers_by_secret(profiles, &kinds);
        let secrets = plan_secrets(
            hosted,
            &repositories,
            profiles,
            &kinds,
            &engine_only,
            &receivers,
        );
        let caches = plan_caches(profiles, &kinds);
        let warm = plan_warm(profiles, &kinds, &declared);

        Ok(HostedPlan {
            kinds,
            repositories,
            secrets,
            caches,
            warm,
            host,
            trigger_kind: hosted.trigger_kind.clone(),
            release_source: hosted.release_source.clone(),
            release_pin: release_pin(project),
            switches: hosted.switches,
            caps,
            budget: derived,
            timing: hosted.timing.clone(),
            fan: hosted.fan.clone(),
            cache: hosted.cache.clone(),
            tokens: hosted.tokens.clone(),
            gates_not_asked: gate_rules(project)
                .into_iter()
                .filter(|rule| !rule.ask)
                .collect(),
            push_branches: Vec::new(),
            warm_setup: false,
            cache_limits: false,
        })
    }

    /// This plan with the cache limits switch set (`github_lanes.cache_limits`).
    pub fn with_cache_limits(mut self, cache_limits: bool) -> Self {
        self.cache_limits = cache_limits;
        self
    }

    /// This plan with the warm setup switch set (`github_lanes.warm_setup`).
    pub fn with_warm_setup(mut self, warm_setup: bool) -> Self {
        self.warm_setup = warm_setup;
        self
    }

    /// This plan with the branches the project's `push` triggers watch, sorted and without
    /// repeats.
    pub fn with_push_branches(mut self, branches: impl IntoIterator<Item = PushBranch>) -> Self {
        self.push_branches = branches
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        self
    }

    /// The branches of the workflow host a push wakes the dispatcher for: those the `push`
    /// triggers watch in the declared repository that hosts the workflows. Empty when the project
    /// repository hosts them.
    pub fn host_push_branches(&self) -> Vec<&str> {
        let WorkflowHost::Repository(host) = &self.host else {
            return Vec::new();
        };
        self.push_branches
            .iter()
            .filter(|watched| &watched.repository == host)
            .map(|watched| watched.branch.as_str())
            .collect()
    }
}

/// The secrets no node may hold: the project token, the wake token, the Actions credential
/// (unless it is the job's own token) and, with alerts on, the alert token.
pub(crate) fn engine_only_names(hosted: &HostedSettings) -> BTreeSet<&str> {
    let tokens = &hosted.tokens;
    let actions = tokens
        .actions
        .as_deref()
        .filter(|name| *name != crate::JOB_TOKEN);
    [
        tokens.project.as_deref(),
        tokens.wake.as_deref(),
        actions,
        alert_token(hosted),
    ]
    .into_iter()
    .flatten()
    .collect()
}

/// The secret name of the alert token when alerts are on; `None` with alerts off.
fn alert_token(hosted: &HostedSettings) -> Option<&str> {
    let alerts = &hosted.alerts;
    if !alerts.is_on() {
        return None;
    }
    alerts.token.as_deref().filter(|name| !name.is_empty())
}

/// The named tokens of `repository` other than its default (the one `token` names): those mapped
/// only where a profile binds them.
fn scoped_tokens(repository: &DeclaredRepository) -> impl Iterator<Item = &RepositoryToken> {
    repository
        .named_tokens
        .iter()
        .filter(|named| !(named.default && repository.token.as_deref() == Some(&named.secret)))
}

/// A scoped token whose secret another secret of the hosted setup also uses: any repository's
/// token, read token or other named token, or the project repository, Actions, wake or agent
/// name. The project and alert tokens have their own errors.
fn shared_named_tokens(hosted: &HostedSettings, declared: &[DeclaredRepository]) -> Vec<PlanError> {
    let tokens = &hosted.tokens;
    let mut errors = Vec::new();
    for repository in declared {
        for named in scoped_tokens(repository) {
            let secret = named.secret.as_str();
            if secret.is_empty() {
                continue;
            }
            let hosted_names = [
                tokens.project_repository.as_deref(),
                tokens
                    .actions
                    .as_deref()
                    .filter(|name| *name != crate::JOB_TOKEN),
                tokens.wake.as_deref(),
                tokens.agent.as_deref(),
            ];
            let other_repositories = declared.iter().flat_map(|other| {
                let others_named = other
                    .named_tokens
                    .iter()
                    .filter(move |token| {
                        !(other.name == repository.name && token.name == named.name)
                    })
                    .map(|token| Some(token.secret.as_str()));
                [other.token.as_deref(), other.read_token.as_deref()]
                    .into_iter()
                    .chain(others_named)
            });
            if hosted_names
                .into_iter()
                .chain(other_repositories)
                .any(|name| name == Some(secret))
            {
                errors.push(PlanError::NamedTokenShared {
                    repository: repository.name.clone(),
                    token: named.name.clone(),
                    secret: secret.to_string(),
                });
            }
        }
    }
    errors
}

fn plan_repository(repository: &DeclaredRepository, host: Option<&str>) -> PlanRepository {
    PlanRepository {
        name: repository.name.clone(),
        url: repository.url.clone(),
        default_branch: repository.default_branch.clone(),
        merge_method: repository.merge_method.clone(),
        merge_is_ship: repository.merge_is_ship,
        deployments: repository.deployments,
        token: repository.token.clone().unwrap_or_default(),
        read_token: repository.read_token.clone(),
        is_host: host == Some(repository.name.as_str()),
        tokens: repository
            .named_tokens
            .iter()
            .map(|token| PlanToken {
                name: token.name.clone(),
                secret: token.secret.clone(),
                purpose: token.purpose.clone(),
                merges: token.merges,
                default: token.default,
            })
            .collect(),
    }
}

/// `[release] version` of `project.toml`, as written.
fn release_pin(project: &ProjectFile) -> Option<String> {
    project
        .extra
        .get("release")?
        .as_table()?
        .get("version")?
        .as_str()
        .map(str::to_string)
}

/// The scope a variable reaches `kind` by, or `None` when its scope is no scope or misses it.
fn scope_reaching(scope: &str, kind: &str) -> Option<VariableScope> {
    scope
        .parse::<VariableScope>()
        .ok()
        .filter(|scope| scope.reaches(Target::Kind(kind)))
}

/// The nodes that receive each secret: the hosted kinds on a profile, by the profile's variables.
pub(crate) fn receivers_by_secret(
    profiles: &[Profile],
    kinds: &[PlanKind],
) -> BTreeMap<String, Vec<SecretReceiver>> {
    let mut out: BTreeMap<String, Vec<SecretReceiver>> = BTreeMap::new();
    for profile in profiles {
        for variable in &profile.variable {
            let Some(secret) = variable.secret.as_deref() else {
                continue;
            };
            for (kind, scope) in kinds
                .iter()
                .filter(|kind| kind.profiles.contains(&profile.name))
                .filter_map(|kind| Some((kind, scope_reaching(&variable.scope, &kind.name)?)))
            {
                out.entry(secret.to_string())
                    .or_default()
                    .push(SecretReceiver {
                        kind: kind.name.clone(),
                        profile: profile.name.clone(),
                        scope,
                        variable: variable.name.clone(),
                    });
            }
        }
    }
    out
}

fn plan_secrets(
    hosted: &HostedSettings,
    repositories: &[PlanRepository],
    profiles: &[Profile],
    kinds: &[PlanKind],
    engine_only: &BTreeSet<&str>,
    receivers: &BTreeMap<String, Vec<SecretReceiver>>,
) -> Vec<PlanSecret> {
    let tokens = &hosted.tokens;
    let mut out: Vec<PlanSecret> = Vec::new();
    let mut add = |name: &str,
                   role: SecretRole,
                   purpose: String,
                   scope: &str,
                   repository: Option<&str>,
                   token: Option<&str>,
                   home: SecretHome,
                   in_lane_env: bool| {
        // A profile secret that is already planned under another role keeps that role.
        if role == SecretRole::Profile && out.iter().any(|secret| secret.name == name) {
            return;
        }
        out.push(PlanSecret {
            name: name.to_string(),
            role,
            purpose,
            scope: scope.to_string(),
            repository: repository.map(str::to_string),
            token: token.map(str::to_string),
            home,
            in_lane_env,
            engine_only: engine_only.contains(name),
            receivers: receivers.get(name).cloned().unwrap_or_default(),
        });
    };

    if let Some(name) = &tokens.project {
        add(
            name,
            SecretRole::ProjectToken,
            "reads and writes the project repository: the engine's clone and the work branches"
                .to_string(),
            SCOPE_PROJECT_TOKEN,
            None,
            None,
            SecretHome::Host,
            true,
        );
    }
    if let Some(name) = &tokens.project_repository {
        add(
            name,
            SecretRole::ProjectRepository,
            "holds the project repository's clone URL, so the URL never appears in a workflow file"
                .to_string(),
            SCOPE_PROJECT_REPOSITORY,
            None,
            None,
            SecretHome::Host,
            true,
        );
    }
    if let Some(name) = tokens.actions.as_deref().filter(|n| *n != crate::JOB_TOKEN) {
        add(
            name,
            SecretRole::Actions,
            "the engine's credential for the Actions API of the workflow host".to_string(),
            SCOPE_ACTIONS,
            None,
            None,
            SecretHome::Host,
            true,
        );
    }
    if let Some(name) = &tokens.wake {
        add(
            name,
            SecretRole::Wake,
            "lets the project repository's wake workflow start the dispatcher in the host"
                .to_string(),
            SCOPE_WAKE,
            None,
            None,
            SecretHome::ProjectRepository,
            false,
        );
    }
    if let Some(name) = &tokens.agent {
        add(
            name,
            SecretRole::Agent,
            "the agent's credential".to_string(),
            SCOPE_AGENT,
            None,
            None,
            SecretHome::Host,
            true,
        );
    }
    for repository in repositories {
        let default = repository
            .tokens
            .iter()
            .find(|token| repository.is_default_token(token));
        let (purpose, scope) = match default {
            // A repository that declares only `token`: its one token does everything.
            None => (
                format!(
                    "clones, pushes and merges for code repository {}",
                    repository.name
                ),
                format!(
                    "contents, pull requests and commit statuses of {}; changing workflow \
                     files needs the workflows permission, which a project may leave out",
                    repository.name
                ),
            ),
            Some(token) => named_token_texts(&repository.name, token),
        };
        add(
            &repository.token,
            SecretRole::RepositoryToken,
            purpose,
            &scope,
            Some(&repository.name),
            default.map(|token| token.name.as_str()),
            SecretHome::Host,
            true,
        );
        // Every other named token: mapped only where a profile binds it.
        for token in repository
            .tokens
            .iter()
            .filter(|token| !repository.is_default_token(token))
        {
            let (purpose, scope) = named_token_texts(&repository.name, token);
            add(
                &token.secret,
                SecretRole::RepositoryToken,
                purpose,
                &scope,
                Some(&repository.name),
                Some(&token.name),
                SecretHome::Host,
                true,
            );
        }
        if let Some(read) = &repository.read_token {
            let scope = format!("read-only contents of {} and nothing else", repository.name);
            add(
                read,
                SecretRole::RepositoryReadToken,
                format!("reads code repository {}", repository.name),
                &scope,
                Some(&repository.name),
                None,
                SecretHome::Host,
                true,
            );
        }
    }
    if let (Some(name), Some(repository)) = (
        alert_token(hosted),
        hosted.alerts.issue_repository.as_deref(),
    ) {
        let scope = format!(
            "Issues: read and write on {repository}; nothing else; checked by the dispatcher, \
             see github status"
        );
        add(
            name,
            SecretRole::AlertToken,
            format!(
                "the dispatcher and the verify job open, update and close the alert issues in {repository}"
            ),
            &scope,
            None,
            None,
            SecretHome::Host,
            false,
        );
    }

    // Secrets a profile of a hosted kind declares or binds, by name.
    let mut profile_names: BTreeMap<String, String> = BTreeMap::new();
    for profile in profiles.iter().filter(|profile| {
        kinds
            .iter()
            .any(|kind| kind.profiles.contains(&profile.name))
    }) {
        let bound = profile.variable.iter().filter_map(|v| v.secret.as_deref());
        for name in profile.secrets.keys().map(String::as_str).chain(bound) {
            profile_names
                .entry(name.to_string())
                .or_insert_with(|| profile.name.clone());
        }
    }
    for (name, profile) in profile_names {
        add(
            &name,
            SecretRole::Profile,
            format!("declared by profile {profile}"),
            SCOPE_PROFILE,
            None,
            None,
            SecretHome::Host,
            true,
        );
    }
    out
}

/// The purpose and scope of a named token of `repository`.
fn named_token_texts(repository: &str, token: &PlanToken) -> (String, String) {
    let purpose = format!(
        "token {} of code repository {repository}: {}",
        token.name, token.purpose
    );
    let scope = if token.merges {
        format!("merge pull requests of {repository}, this repository only")
    } else {
        format!("push non-main branches and open pull requests of {repository}")
    };
    (purpose, scope)
}

fn plan_caches(profiles: &[Profile], kinds: &[PlanKind]) -> Vec<PlanCache> {
    let mut out = Vec::new();
    for profile in profiles {
        let used_by: Vec<String> = kinds
            .iter()
            .filter(|kind| kind.profiles.contains(&profile.name))
            .map(|kind| kind.name.clone())
            .collect();
        if used_by.is_empty() {
            continue;
        }
        for cache in &profile.cache {
            let saved_by = match &cache.save {
                CacheSave::Never => Vec::new(),
                CacheSave::Kinds(saving) => used_by
                    .iter()
                    .filter(|kind| saving.contains(kind))
                    .cloned()
                    .collect(),
            };
            out.push(PlanCache {
                profile: profile.name.clone(),
                name: cache.name.clone(),
                paths: cache.paths.clone(),
                key_files: cache.key_files.clone(),
                key_env: cache.key_env.clone(),
                kinds: used_by.clone(),
                saved_by,
                keyed: cache_key::is_keyed(cache).then(|| KeyedCache {
                    namespace: cache_key::namespace(&profile.name, &cache.name),
                    key_files: cache.key_files.clone(),
                    key_files_in: cache.key_files_in.clone(),
                    restore: cache_key::restore_list(&profile.name, cache),
                    writer: cache.writer.clone(),
                    keep: cache.keep,
                    budget: cache.effective_budget(),
                    key_toolchain: cache.key_toolchain.clone(),
                    max_bytes: cache.max_bytes,
                }),
            });
        }
    }
    out
}

/// The declared repository a `[warm] repository` names; an empty name means the only one.
fn warm_repository<'a>(
    name: &str,
    declared: &'a [DeclaredRepository],
) -> Option<&'a DeclaredRepository> {
    if name.is_empty() {
        return match declared {
            [only] => Some(only),
            _ => None,
        };
    }
    declared.iter().find(|repository| repository.name == name)
}

fn plan_warm(
    profiles: &[Profile],
    kinds: &[PlanKind],
    declared: &[DeclaredRepository],
) -> Vec<PlanWarm> {
    profiles
        .iter()
        .filter_map(|profile| {
            let warm = profile.warm.as_ref()?;
            let repository = warm_repository(&warm.repository, declared)?;
            let label = kinds
                .iter()
                .find(|kind| kind.profiles.contains(&profile.name))
                .map(|kind| kind.label.clone())
                .or_else(|| profile.runner.labels.first().cloned());
            Some(PlanWarm {
                profile: profile.name.clone(),
                label,
                repository: repository.name.clone(),
                run: warm.run.clone(),
                env: warm.env.clone(),
                every_hours: warm.every_hours,
                minutes: warm.minutes,
            })
        })
        .collect()
}

/// The two projects whose plans become golden files, built from text so a test of another crate
/// reads the same inputs.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::*;

    /// The inputs of [`HostedPlan::build`].
    #[derive(Debug, Clone)]
    pub struct Fixture {
        pub project: ProjectFile,
        pub hosted: HostedSettings,
        pub lanes: LaneTable,
        pub profiles: Vec<Profile>,
    }

    impl Fixture {
        pub fn build(&self) -> Result<HostedPlan, Vec<PlanError>> {
            HostedPlan::build(&self.project, &self.hosted, &self.lanes, &self.profiles)
        }
    }

    impl Fixture {
        /// The plan under the job budget (`github_lanes.job_budget` on).
        pub fn build_with_budget(&self) -> Result<HostedPlan, Vec<PlanError>> {
            HostedPlan::build_with_budget(
                &self.project,
                &self.hosted,
                &self.lanes,
                &self.profiles,
                true,
            )
        }

        /// This fixture with its `github.toml` read from `hosted` instead.
        pub fn with_hosted(mut self, hosted: &str) -> Fixture {
            self.hosted = HostedSettings::parse(hosted).expect("fixture github.toml");
            self
        }
    }

    fn assemble(project: &str, hosted: &str, lanes: &str, profiles: &[&str]) -> Fixture {
        Fixture {
            project: toml::from_str(project).expect("fixture project.toml"),
            hosted: HostedSettings::parse(hosted).expect("fixture github.toml"),
            lanes: bongos_lanes_model::parse(lanes).expect("fixture lane table"),
            profiles: profiles
                .iter()
                .map(|text| {
                    bongos_project_profile_model::parse_profile("profile.toml", text)
                        .expect("fixture profile")
                })
                .collect(),
        }
    }

    const LANES: &str = r#"
schema = 1
[[kind]]
name = "implement"
runner = "ubuntu-24.04"
[[kind]]
name = "review"
count = 1
"#;

    const PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[secrets.APP_TOKEN]
from = ["env"]
required = true
[[variable]]
scope = "kind:implement"
name = "GH_TOKEN"
secret = "APP_TOKEN"
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files = ["Cargo.lock"]
save = ["implement"]
"#;

    /// The workflow host is the project repository: one code repository, one hosted kind, the
    /// job's own Actions token and no wake token.
    pub fn host_is_project() -> Fixture {
        assemble(
            r#"
title = "Solo"
repositories = ["app"]
[release]
version = "0.4.7"
[code_repository.app]
url = "https://example.com/owner/app.git"
token = "APP_TOKEN"
[[gates]]
workflow = "ship PR"
layer = "shipped"
hash = "9f2c"
node = "merge"
ask = false
"#,
            r#"
schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[switches]
dispatch = true
[caps]
kind = { implement = 4 }
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#,
            LANES,
            &[PROFILE],
        )
    }

    const LANES_TWO: &str = r#"
schema = 1
[[kind]]
name = "implement"
runner = "ubuntu-24.04"
[[kind]]
name = "finish"
runner = "ubuntu-latest"
"#;

    const PROFILE_TWO: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04", "ubuntu-latest"]
[[variable]]
scope = "all"
name = "GH_TOKEN"
secret = "APP_TOKEN"
[[variable]]
scope = "lane:finish-{lane_index}"
name = "DEPLOY_KEY"
secret = "DEPLOY_TOKEN"
[[cache]]
name = "npm"
paths = ["{home}/.npm"]
save = "never"
"#;

    /// The project repository is private and another declared repository hosts the workflows:
    /// two hosted kinds (one on a moving label), a wake token and an Actions secret.
    pub fn private_with_host() -> Fixture {
        assemble(
            r#"
title = "Private"
repositories = ["app", "actions-host"]
[code_repository.app]
url = "https://example.com/owner/app.git"
token = "APP_TOKEN"
read_token = "APP_READ_TOKEN"
merge_method = "rebase"
[code_repository.actions-host]
url = "https://example.com/owner/actions-host.git"
default_branch = "trunk"
token = "HOST_TOKEN"
[[gates]]
workflow = "ship PR"
layer = "shipped"
hash = "9f2c"
node = "merge"
repository = "app"
ask = false
[[gates]]
workflow = "ship PR"
layer = "shipped"
hash = "9f2c"
node = "deploy"
ask = true
"#,
            r#"
schema = 1
workflow_host = "actions-host"
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[caps]
kind = { implement = 8, finish = 2 }
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "ACTIONS_TOKEN"
wake = "WAKE_TOKEN"
"#,
            LANES_TWO,
            &[PROFILE_TWO],
        )
    }

    const PROFILE_NAMED: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04", "ubuntu-latest"]
[[variable]]
scope = "all"
name = "GH_TOKEN"
secret = "APP_WORK_TOKEN"
[[variable]]
scope = "kind:finish"
name = "SHIP_TOKEN"
secret = "APP_SHIP_TOKEN"
"#;

    /// A code repository with named tokens: `work` (the default) and `ship` (merges), which the
    /// profile binds for kind `finish` only. Two hosted kinds, `implement` and `finish`.
    pub fn named_tokens() -> Fixture {
        assemble(
            r#"
title = "Named"
repositories = ["app"]
[code_repository.app]
url = "https://example.com/owner/app.git"
[code_repository.app.tokens.work]
secret = "APP_WORK_TOKEN"
purpose = "push work branches and open pull requests"
default = true
[code_repository.app.tokens.ship]
secret = "APP_SHIP_TOKEN"
purpose = "merge to main"
merges = true
"#,
            r#"
schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[switches]
dispatch = true
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#,
            LANES_TWO,
            &[PROFILE_NAMED],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::{host_is_project, private_with_host};
    use super::*;

    fn secret<'a>(plan: &'a HostedPlan, name: &str) -> &'a PlanSecret {
        plan.secrets
            .iter()
            .find(|secret| secret.name == name)
            .unwrap_or_else(|| panic!("no secret {name}: {:?}", plan.secrets))
    }

    fn only_error(fixture: &fixtures::Fixture) -> PlanError {
        let errors = fixture.build().unwrap_err();
        assert_eq!(errors.len(), 1, "{errors:?}");
        errors.into_iter().next().unwrap()
    }

    #[test]
    fn warm_setup_is_off_in_a_built_plan_and_follows_the_setting() {
        let plan = host_is_project().build().unwrap();
        assert!(!plan.warm_setup);
        assert!(plan.clone().with_warm_setup(true).warm_setup);
        assert!(!plan.with_warm_setup(true).with_warm_setup(false).warm_setup);
    }

    #[test]
    fn plan_of_a_project_whose_host_is_the_project_repository() {
        let plan = host_is_project().build().unwrap();
        assert!(!plan.is_empty());
        assert_eq!(plan.host, WorkflowHost::ProjectRepository);
        assert!(!plan.host.is_separate());
        assert_eq!(
            plan.kinds,
            vec![PlanKind {
                name: "implement".into(),
                label: "ubuntu-24.04".into(),
                moving_label: false,
                cap: 4,
                profiles: vec!["ci".into()],
                platform: Platform::LinuxX86_64,
            }]
        );
        assert_eq!(plan.trigger_kind.as_deref(), Some("implement"));
        assert_eq!(plan.release_pin.as_deref(), Some("0.4.7"));
        assert_eq!(
            plan.release_source.as_deref(),
            Some("https://example.com/owner/repo/releases")
        );
        assert!(plan.switches.dispatch && !plan.switches.cancel);
        assert_eq!(plan.timing, Timing::default());
        assert_eq!(plan.caps.kind_cap("implement"), 4);
        assert_eq!(plan.repositories.len(), 1);
        assert_eq!(plan.repositories[0].token, "APP_TOKEN");
        assert!(!plan.repositories[0].is_host);
        assert_eq!(plan.gates_not_asked.len(), 1);

        let names: Vec<&str> = plan.secrets.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(
            names,
            [
                "PROJECT_TOKEN",
                "PROJECT_REPOSITORY",
                "AGENT_TOKEN",
                "APP_TOKEN"
            ]
        );
        let project = secret(&plan, "PROJECT_TOKEN");
        assert!(project.engine_only && project.receivers.is_empty());
        assert_eq!(project.scope, SCOPE_PROJECT_TOKEN);
        assert_eq!(project.home, SecretHome::Host);
        let app = secret(&plan, "APP_TOKEN");
        assert_eq!(app.role, SecretRole::RepositoryToken);
        assert_eq!(app.repository.as_deref(), Some("app"));
        assert_eq!(
            app.scope,
            "contents, pull requests and commit statuses of app; changing workflow files needs the workflows permission, which a project may leave out"
        );
        assert_eq!(
            app.receivers,
            vec![SecretReceiver {
                kind: "implement".into(),
                profile: "ci".into(),
                scope: VariableScope::Kind("implement".into()),
                variable: "GH_TOKEN".into(),
            }]
        );
        assert_eq!(
            plan.lane_env_names(),
            [
                "AGENT_TOKEN",
                "APP_TOKEN",
                "PROJECT_REPOSITORY",
                "PROJECT_TOKEN"
            ]
        );
        assert_eq!(plan.caches.len(), 1);
        assert_eq!(plan.caches[0].name, "cargo");
        assert_eq!(plan.caches[0].kinds, ["implement"]);
        assert_eq!(plan.caches[0].saved_by, ["implement"]);
    }

    #[test]
    fn plan_of_a_private_project_repository_with_a_declared_host() {
        let plan = private_with_host().build().unwrap();
        assert_eq!(plan.host, WorkflowHost::Repository("actions-host".into()));
        assert!(plan.host.is_separate());
        assert_eq!(plan.release_pin, None);
        let kinds: Vec<(&str, &str, bool, u32)> = plan
            .kinds
            .iter()
            .map(|k| (k.name.as_str(), k.label.as_str(), k.moving_label, k.cap))
            .collect();
        assert_eq!(
            kinds,
            [
                ("implement", "ubuntu-24.04", false, 8),
                ("finish", "ubuntu-latest", true, 2)
            ]
        );
        let hosts: Vec<(&str, bool)> = plan
            .repositories
            .iter()
            .map(|r| (r.name.as_str(), r.is_host))
            .collect();
        assert_eq!(hosts, [("actions-host", true), ("app", false)]);

        let wake = secret(&plan, "WAKE_TOKEN");
        assert_eq!(wake.home, SecretHome::ProjectRepository);
        assert!(wake.engine_only && !wake.in_lane_env);
        let actions = secret(&plan, "ACTIONS_TOKEN");
        assert_eq!(actions.role, SecretRole::Actions);
        assert!(actions.engine_only && actions.in_lane_env);
        assert_eq!(
            secret(&plan, "APP_READ_TOKEN").role,
            SecretRole::RepositoryReadToken
        );

        // `all` reaches both kinds; a `lane:` scope reaches the kind its lane name belongs to.
        let app: Vec<&str> = secret(&plan, "APP_TOKEN")
            .receivers
            .iter()
            .map(|r| r.kind.as_str())
            .collect();
        assert_eq!(app, ["implement", "finish"]);
        let deploy = secret(&plan, "DEPLOY_TOKEN");
        assert_eq!(deploy.role, SecretRole::Profile);
        assert_eq!(deploy.receivers.len(), 1);
        assert_eq!(deploy.receivers[0].kind, "finish");

        // Only the rule that does not ask is listed.
        assert_eq!(plan.gates_not_asked.len(), 1);
        assert_eq!(plan.gates_not_asked[0].node, "merge");
        assert_eq!(plan.caches[0].name, "npm");
        assert!(plan.caches[0].saved_by.is_empty());
        assert_eq!(plan.caches[0].kinds, ["implement", "finish"]);
    }

    #[test]
    fn d5_scopes_reach_kind_implement_as_before() {
        use bongos_project_profile_model::format::Variable;
        use bongos_project_profile_model::scope::LanePattern;
        let lane = |pattern: &str| Some(VariableScope::Lane(LanePattern::new(pattern)));
        // (scope, the receiver's scope when it reaches `implement`)
        let rows = [
            ("lane:implement", lane("implement")),
            ("lane:implement-3", lane("implement-3")),
            ("lane:implement-0", lane("implement-0")),
            ("lane:implement-007", lane("implement-007")),
            ("kind:", None),
            ("lane:", None),
            ("timer:", None),
            ("timer:nightly", None),
            ("bogus", None),
            ("All", None),
            (" all", None),
            (
                "lane:implement-{lane_index}",
                lane("implement-{lane_index}"),
            ),
        ];
        let mut fixture = host_is_project();
        fixture.profiles[0].variable = rows
            .iter()
            .enumerate()
            .map(|(index, (scope, _))| Variable {
                scope: scope.to_string(),
                name: format!("VAR_{index}"),
                secret: Some("APP_TOKEN".into()),
                ..Variable::default()
            })
            .collect();
        let plan = fixture.build().unwrap();
        let expected: Vec<SecretReceiver> = rows
            .iter()
            .enumerate()
            .filter_map(|(index, (_, reached))| {
                Some(SecretReceiver {
                    kind: "implement".into(),
                    profile: "ci".into(),
                    scope: reached.clone()?,
                    variable: format!("VAR_{index}"),
                })
            })
            .collect();
        let receivers = &secret(&plan, "APP_TOKEN").receivers;
        assert_eq!(receivers, &expected);
        for receiver in receivers {
            let index: usize = receiver.variable["VAR_".len()..].parse().unwrap();
            assert_eq!(receiver.scope.to_string(), rows[index].0);
        }
    }

    #[test]
    fn plan_a_project_with_no_hosted_kind_is_empty_without_error() {
        let mut fixture = host_is_project();
        fixture.lanes =
            bongos_lanes_model::parse("schema = 1\n[[kind]]\nname = \"review\"\n").unwrap();
        // Even settings that would be errors with a hosted kind are not judged.
        fixture.hosted.trigger_kind = None;
        fixture.hosted.workflow_host = Some("nowhere".into());
        let plan = fixture.build().unwrap();
        assert!(plan.is_empty());
        assert_eq!(plan, HostedPlan::default());
        assert!(plan.secrets.is_empty() && plan.lane_env_names().is_empty());
    }

    #[test]
    fn plan_error_a_cap_for_an_unknown_kind() {
        let mut fixture = host_is_project();
        fixture.hosted.caps.kinds.insert("deploy".into(), 2);
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::UnknownCapKind {
                kind: "deploy".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "caps.kind names \"deploy\", which is not a hosted lane kind of the lane table"
        );
        // A kind of the table that is not hosted has no job to cap either.
        fixture.hosted.caps.kinds.clear();
        fixture.hosted.caps.kinds.insert("review".into(), 1);
        assert_eq!(
            only_error(&fixture),
            PlanError::UnknownCapKind {
                kind: "review".into()
            }
        );
    }

    #[test]
    fn plan_error_a_missing_trigger_kind() {
        let mut fixture = host_is_project();
        fixture.hosted.trigger_kind = None;
        let error = only_error(&fixture);
        assert_eq!(error, PlanError::MissingTriggerKind);
        assert_eq!(
            error.to_string(),
            "trigger_kind is not set; name the hosted kind that runs a trigger's workflow"
        );
    }

    #[test]
    fn plan_error_a_trigger_kind_that_is_not_hosted() {
        let mut fixture = host_is_project();
        fixture.hosted.trigger_kind = Some("review".into());
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::TriggerKindNotHosted {
                kind: "review".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "trigger_kind names \"review\", which is not a hosted lane kind of the lane table"
        );
    }

    #[test]
    fn plan_error_a_code_repository_without_a_token() {
        let mut fixture = host_is_project();
        fixture.project = toml::from_str(
            "title = \"x\"\nrepositories = [\"app\"]\n[code_repository.app]\nurl = \"https://example.com/o/app.git\"\n",
        )
        .unwrap();
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::RepositoryWithoutToken {
                repository: "app".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "code repository \"app\" has no token; declare the name of its secret"
        );
    }

    #[test]
    fn plan_error_a_code_repository_with_the_project_tokens_name() {
        let mut fixture = host_is_project();
        fixture.hosted.tokens.project = Some("APP_TOKEN".into());
        // The profile also binds that name to a node, which is its own error.
        fixture.profiles[0].variable.clear();
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::RepositoryUsesProjectToken {
                repository: "app".into(),
                secret: "APP_TOKEN".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "code repository \"app\" uses the project token's name \"APP_TOKEN\"; give it a token of its own"
        );
    }

    #[test]
    fn plan_error_a_variable_bound_to_an_engine_only_secret() {
        for (secret, setup) in [
            ("PROJECT_TOKEN", 0),
            ("WAKE_TOKEN", 1),
            ("ACTIONS_TOKEN", 1),
        ] {
            let mut fixture = if setup == 0 {
                host_is_project()
            } else {
                private_with_host()
            };
            fixture.profiles[0].variable[0].secret = Some(secret.into());
            let error = only_error(&fixture);
            let scope = fixture.profiles[0].variable[0].scope.clone();
            assert_eq!(
                error.to_string(),
                format!(
                    "profile \"ci\" binds variable GH_TOKEN (scope {scope}) to secret \"{secret}\", which only the engine may hold"
                )
            );
        }
        // The job's own token is no secret, so a secret that happens to be named "job" is not
        // engine-only.
        let mut fixture = host_is_project();
        fixture.hosted.tokens.actions = Some("job".into());
        fixture.profiles[0].variable[0].secret = Some("job".into());
        assert!(fixture.build().is_ok());
    }

    #[test]
    fn plan_error_a_host_that_is_not_declared() {
        let mut fixture = private_with_host();
        fixture.hosted.workflow_host = Some("elsewhere".into());
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::UndeclaredHost {
                host: "elsewhere".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "workflow_host names \"elsewhere\", which is not a declared code repository"
        );
    }

    const KEYED_PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files = ["Cargo.lock"]
key_files_in = ["crates"]
restore_prefixes = ["{cache}", "bongos.ci.old."]
writer = "implement"
keep = 3
budget = "last"
save = ["implement"]
[[cache]]
name = "npm"
paths = ["{home}/.npm"]
[warm]
run = "cargo build"
repository = "app"
every_hours = 6
minutes = 20
[warm.env]
FLAVOR = "fast"
"#;

    fn profile(text: &str) -> Profile {
        bongos_project_profile_model::parse_profile("profile.toml", text).unwrap()
    }

    /// `host_is_project` with the keyed profile, the switch on and `app` on github.com.
    fn keyed_fixture() -> fixtures::Fixture {
        let mut fixture = host_is_project();
        fixture.profiles = vec![profile(KEYED_PROFILE)];
        fixture.hosted.cache.keyed = true;
        fixture.project = toml::from_str(
            "title = \"x\"\nrepositories = [\"app\"]\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n",
        )
        .unwrap();
        fixture
    }

    #[test]
    fn plan_of_the_fixtures_has_no_keyed_cache_or_warm_run() {
        for fixture in [host_is_project(), private_with_host()] {
            let plan = fixture.build().unwrap();
            assert!(plan.warm.is_empty());
            assert!(plan.caches.iter().all(|cache| cache.keyed.is_none()));
            // Turning the switch on changes nothing else for profiles without the new fields.
            let mut on = fixture.clone();
            on.hosted.cache.keyed = true;
            let mut expected = plan.clone();
            expected.cache.keyed = true;
            assert_eq!(on.build().unwrap(), expected);
        }
    }

    #[test]
    fn plan_error_a_keyed_profile_while_keyed_caches_are_off() {
        let mut fixture = keyed_fixture();
        fixture.hosted.cache.keyed = false;
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::KeyedCachesOff {
                profile: "ci".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "keyed caches are off: set `[cache] keyed = true` in github.toml"
        );
        // A `[warm]` table alone is refused too, and so is a keyed cache alone.
        let mut warm_only = fixture.clone();
        warm_only.profiles[0].cache.clear();
        assert_eq!(only_error(&warm_only).to_string(), error.to_string());
        let mut keyed_only = fixture;
        keyed_only.profiles[0].warm = None;
        assert_eq!(only_error(&keyed_only).to_string(), error.to_string());
    }

    #[test]
    fn plan_of_a_keyed_profile_with_keyed_caches_on() {
        let plan = keyed_fixture().build().unwrap();
        assert_eq!(plan.caches.len(), 2);
        assert_eq!(
            plan.caches[0].keyed,
            Some(KeyedCache {
                namespace: "bongos.ci.cargo.".into(),
                key_files: vec!["Cargo.lock".into()],
                key_files_in: vec!["crates".into()],
                restore: vec!["bongos.ci.cargo.".into(), "bongos.ci.old.".into()],
                writer: Some("implement".into()),
                keep: Some(3),
                budget: CacheBudget::Last,
                key_toolchain: Vec::new(),
                max_bytes: None,
            })
        );
        assert_eq!(plan.caches[1].keyed, None);
        assert_eq!(
            plan.warm,
            vec![PlanWarm {
                profile: "ci".into(),
                label: Some("ubuntu-24.04".into()),
                repository: "app".into(),
                run: "cargo build".into(),
                env: BTreeMap::from([("FLAVOR".to_string(), "fast".to_string())]),
                every_hours: Some(6),
                minutes: Some(20),
            }]
        );
    }

    #[test]
    fn plan_error_a_warm_repository_not_on_github() {
        let mut fixture = keyed_fixture();
        fixture.project = toml::from_str(
            "title = \"x\"\nrepositories = [\"app\"]\n[code_repository.app]\nurl = \"https://git.example.com/o/n.git\"\ntoken = \"APP_TOKEN\"\n",
        )
        .unwrap();
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::WarmRepositoryNotOnGithub {
                repository: "app".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "warm repository `app` is not on github.com; its key files are read through the GitHub contents API"
        );
    }

    #[test]
    fn plan_error_a_warm_repository_that_is_unknown_or_missing() {
        let mut fixture = keyed_fixture();
        fixture.profiles[0].warm.as_mut().unwrap().repository = "elsewhere".into();
        assert_eq!(
            only_error(&fixture),
            PlanError::UnknownWarmRepository {
                profile: "ci".into(),
                repository: "elsewhere".into()
            }
        );
        // With one declared repository an empty name means that one.
        fixture.profiles[0].warm.as_mut().unwrap().repository = String::new();
        assert_eq!(fixture.build().unwrap().warm[0].repository, "app");
        // With several it must be named.
        fixture.project = toml::from_str(
            "title = \"x\"\nrepositories = [\"app\", \"lib\"]\n[code_repository.app]\nurl = \"https://github.com/o/app\"\ntoken = \"APP_TOKEN\"\n[code_repository.lib]\nurl = \"https://github.com/o/lib\"\ntoken = \"LIB_TOKEN\"\n",
        )
        .unwrap();
        assert_eq!(
            only_error(&fixture),
            PlanError::WarmRepositoryRequired {
                profile: "ci".into()
            }
        );
        fixture.profiles[0].warm.as_mut().unwrap().repository = "lib".into();
        assert_eq!(fixture.build().unwrap().warm[0].repository, "lib");
    }

    #[test]
    fn plan_of_a_warm_table_without_repository_uses_the_only_code_repository() {
        let mut fixture = keyed_fixture();
        fixture.profiles = vec![profile(
            &KEYED_PROFILE.replace("repository = \"app\"\n", ""),
        )];
        assert_eq!(fixture.profiles[0].warm.as_ref().unwrap().repository, "");
        assert_eq!(fixture.build().unwrap().warm[0].repository, "app");
        // Several declared repositories need it named.
        let mut several = fixture;
        several.project = toml::from_str(
            "title = \"x\"\nrepositories = [\"app\", \"lib\"]\n[code_repository.app]\nurl = \"https://github.com/o/app\"\ntoken = \"APP_TOKEN\"\n[code_repository.lib]\nurl = \"https://github.com/o/lib\"\ntoken = \"LIB_TOKEN\"\n",
        )
        .unwrap();
        let error = only_error(&several);
        assert_eq!(
            error,
            PlanError::WarmRepositoryRequired {
                profile: "ci".into()
            }
        );
        assert_eq!(
            error.to_string(),
            "profile \"ci\" has a [warm] table without a repository, and the project does not \
             declare exactly one code repository; name the declared code repository whose key \
             files it reads"
        );
    }

    #[test]
    fn plan_carries_the_alert_token_only_with_alerts_on() {
        for fixture in [host_is_project(), private_with_host()] {
            let off = fixture.build().unwrap();
            assert!(
                off.secrets
                    .iter()
                    .all(|secret| secret.role != SecretRole::AlertToken)
            );
            // A token name without an alert repository is not on.
            let mut named = fixture.clone();
            named.hosted.alerts.token = Some("ALERTS_TOKEN".into());
            assert_eq!(named.build().unwrap(), off);

            let mut on = fixture;
            on.hosted.alerts = crate::Alerts::on_for_tests("owner/alerts");
            let plan = on.build().unwrap();
            let alert = secret(&plan, "ALERTS_TOKEN");
            assert_eq!(alert.role, SecretRole::AlertToken);
            assert_eq!(
                alert.scope,
                "Issues: read and write on owner/alerts; nothing else; checked by the \
                 dispatcher, see github status"
            );
            assert_eq!(alert.home, SecretHome::Host);
            assert!(alert.engine_only && !alert.in_lane_env && alert.receivers.is_empty());
            assert_eq!(alert.repository, None);
            // Nothing else of the plan moves.
            let rest: Vec<PlanSecret> = plan
                .secrets
                .iter()
                .filter(|secret| secret.role != SecretRole::AlertToken)
                .cloned()
                .collect();
            assert_eq!(rest, off.secrets);
            assert_eq!(plan.lane_env_names(), off.lane_env_names());
        }
    }

    #[test]
    fn plan_error_a_variable_bound_to_the_alert_token() {
        let mut fixture = host_is_project();
        fixture.hosted.alerts = crate::Alerts::on_for_tests("owner/alerts");
        fixture.profiles[0].variable[0].secret = Some("ALERTS_TOKEN".into());
        let error = only_error(&fixture);
        assert_eq!(
            error,
            PlanError::EngineOnlySecretBound {
                profile: "ci".into(),
                scope: "kind:implement".into(),
                variable: "GH_TOKEN".into(),
                secret: "ALERTS_TOKEN".into(),
            }
        );
        // With alerts off the same name is an ordinary profile secret.
        fixture.hosted.alerts = crate::Alerts::default();
        assert!(fixture.build().is_ok());
    }

    #[test]
    fn plan_error_an_alert_token_named_like_a_code_repository_token() {
        for (token, repository) in [
            ("APP_TOKEN", "app"),
            ("APP_READ_TOKEN", "app"),
            ("HOST_TOKEN", "actions-host"),
        ] {
            let mut fixture = private_with_host();
            fixture.hosted.alerts = crate::Alerts::on_for_tests("owner/alerts");
            fixture.hosted.alerts.token = Some(token.into());
            // A profile binding that name is its own error.
            fixture.profiles[0].variable.clear();
            let error = only_error(&fixture);
            assert_eq!(
                error,
                PlanError::AlertTokenIsRepositoryToken {
                    repository: repository.into(),
                    secret: token.into(),
                }
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "[alerts] token \"{token}\" is also the token of code repository \
                     \"{repository}\"; give the alerts an issues-only token of their own"
                )
            );
        }
        // With alerts off a leftover token name is not judged.
        let mut fixture = private_with_host();
        fixture.hosted.alerts.token = Some("APP_TOKEN".into());
        assert!(fixture.build().is_ok());
    }

    #[test]
    fn plan_error_an_alert_token_named_like_an_engine_token() {
        for which in ["project", "wake", "Actions"] {
            let mut fixture = private_with_host();
            fixture.hosted.alerts = crate::Alerts::on_for_tests("owner/alerts");
            fixture.hosted.alerts.token = Some("SHARED_NAME".into());
            match which {
                "project" => fixture.hosted.tokens.project = Some("SHARED_NAME".into()),
                "wake" => fixture.hosted.tokens.wake = Some("SHARED_NAME".into()),
                _ => fixture.hosted.tokens.actions = Some("SHARED_NAME".into()),
            }
            fixture.profiles[0].variable.clear();
            let errors = fixture.build().unwrap_err();
            let expected = PlanError::AlertTokenIsEngineToken {
                secret: "SHARED_NAME".into(),
                which,
            };
            assert!(errors.contains(&expected), "{which}: {errors:?}");
            assert_eq!(
                expected.to_string(),
                format!(
                    "[alerts] token \"SHARED_NAME\" is also the name of the {which} token; \
                     give the alerts an issues-only token of their own"
                )
            );
        }
    }

    #[test]
    fn plan_of_a_single_token_project_has_no_named_token_and_one_lane_env() {
        for fixture in [host_is_project(), private_with_host()] {
            let mut fan = fixture.clone();
            fan.hosted.caps.fan_out = 3;
            let plan = fan.build().unwrap();
            assert!(plan.repositories.iter().all(|r| r.tokens.is_empty()));
            assert!(plan.secrets.iter().all(|secret| secret.token.is_none()));
            assert!(!plan.secrets.iter().any(|s| plan.is_scoped_token(s)));
            let in_lane_env: BTreeSet<&str> = plan
                .secrets
                .iter()
                .filter(|secret| secret.in_lane_env)
                .map(|secret| secret.name.as_str())
                .collect();
            assert_eq!(
                plan.lane_env_names(),
                in_lane_env.into_iter().collect::<Vec<_>>()
            );
            for kind in &plan.kinds {
                assert_eq!(plan.lane_env_names_of(&kind.name), plan.lane_env_names());
            }
            let repository_tokens: BTreeSet<&str> = plan
                .secrets
                .iter()
                .filter(|secret| secret.role == SecretRole::RepositoryToken)
                .map(|secret| secret.name.as_str())
                .collect();
            assert_eq!(
                plan.fan_dispatcher_token_names(),
                repository_tokens.into_iter().collect::<Vec<_>>()
            );
            for repository in &plan.repositories {
                assert_eq!(repository.token_secrets(), [repository.token.as_str()]);
                assert!(repository.to_declared().named_tokens.is_empty());
            }
        }
    }

    #[test]
    fn plan_of_named_tokens_maps_ship_only_into_the_kind_that_binds_it() {
        let plan = fixtures::named_tokens().build().unwrap();
        let app = &plan.repositories[0];
        assert_eq!(app.token, "APP_WORK_TOKEN");
        assert_eq!(app.default_token_name(), Some("work"));
        assert_eq!(
            app.tokens,
            vec![
                PlanToken {
                    name: "ship".into(),
                    secret: "APP_SHIP_TOKEN".into(),
                    purpose: "merge to main".into(),
                    merges: true,
                    default: false,
                },
                PlanToken {
                    name: "work".into(),
                    secret: "APP_WORK_TOKEN".into(),
                    purpose: "push work branches and open pull requests".into(),
                    merges: false,
                    default: true,
                },
            ]
        );
        assert_eq!(app.token_secrets(), ["APP_WORK_TOKEN", "APP_SHIP_TOKEN"]);

        let work = secret(&plan, "APP_WORK_TOKEN");
        assert_eq!(work.role, SecretRole::RepositoryToken);
        assert_eq!(work.repository.as_deref(), Some("app"));
        assert_eq!(work.token.as_deref(), Some("work"));
        assert_eq!(
            work.scope,
            "push non-main branches and open pull requests of app"
        );
        assert!(!plan.is_scoped_token(work));
        let ship = secret(&plan, "APP_SHIP_TOKEN");
        assert_eq!(ship.role, SecretRole::RepositoryToken);
        assert_eq!(ship.repository.as_deref(), Some("app"));
        assert_eq!(ship.token.as_deref(), Some("ship"));
        assert_eq!(
            ship.scope,
            "merge pull requests of app, this repository only"
        );
        assert_eq!(
            ship.purpose,
            "token ship of code repository app: merge to main"
        );
        assert!(ship.in_lane_env && !ship.engine_only);
        assert!(plan.is_scoped_token(ship));
        let kinds: Vec<&str> = ship.receivers.iter().map(|r| r.kind.as_str()).collect();
        assert_eq!(kinds, ["finish"]);
        // In tokens.rs it is the repository's token role, as the default is.
        assert_eq!(
            ship.role.token_role(ship.repository.as_deref()),
            Some(crate::tokens::TokenRole::Repository("app".into()))
        );

        assert!(!plan.lane_env_names().contains(&"APP_SHIP_TOKEN"));
        assert!(plan.lane_env_names().contains(&"APP_WORK_TOKEN"));
        assert!(
            !plan
                .lane_env_names_of("implement")
                .contains(&"APP_SHIP_TOKEN")
        );
        let finish = plan.lane_env_names_of("finish");
        assert!(finish.contains(&"APP_SHIP_TOKEN") && finish.contains(&"APP_WORK_TOKEN"));
        let mut expected = plan.lane_env_names();
        expected.push("APP_SHIP_TOKEN");
        expected.sort_unstable();
        assert_eq!(finish, expected);
    }

    #[test]
    fn plan_fan_branch_and_dispatcher_hold_only_the_default_token() {
        // Even when a profile variable of every kind binds ship.
        for scope in ["kind:finish", "all"] {
            let mut fixture = fixtures::named_tokens();
            fixture.hosted.caps.fan_out = 3;
            fixture.profiles[0].variable[1].scope = scope.into();
            let plan = fixture.build().unwrap();
            let branch = plan.fan_branch_env_names();
            assert!(branch.contains(&"APP_WORK_TOKEN"), "{scope}: {branch:?}");
            assert!(!branch.contains(&"APP_SHIP_TOKEN"), "{scope}: {branch:?}");
            assert_eq!(
                plan.fan_dispatcher_token_names(),
                ["APP_WORK_TOKEN"],
                "{scope}"
            );
        }
    }

    #[test]
    fn plan_error_a_named_token_equal_to_the_project_or_alert_token() {
        let mut fixture = fixtures::named_tokens();
        fixture.hosted.tokens.project = Some("APP_SHIP_TOKEN".into());
        // The profile binding that name is its own error.
        fixture.profiles[0].variable.truncate(1);
        assert_eq!(
            only_error(&fixture),
            PlanError::RepositoryUsesProjectToken {
                repository: "app".into(),
                secret: "APP_SHIP_TOKEN".into(),
            }
        );

        let mut fixture = fixtures::named_tokens();
        fixture.hosted.alerts = crate::Alerts::on_for_tests("owner/alerts");
        fixture.hosted.alerts.token = Some("APP_SHIP_TOKEN".into());
        fixture.profiles[0].variable.truncate(1);
        assert_eq!(
            only_error(&fixture),
            PlanError::AlertTokenIsRepositoryToken {
                repository: "app".into(),
                secret: "APP_SHIP_TOKEN".into(),
            }
        );
    }

    #[test]
    fn plan_error_a_named_token_shared_with_another_secret() {
        let expected = PlanError::NamedTokenShared {
            repository: "app".into(),
            token: "ship".into(),
            secret: "SHARED_TOKEN".into(),
        };
        assert_eq!(
            expected.to_string(),
            "token ship of code repository \"app\" uses secret \"SHARED_TOKEN\", which another \
             token of the hosted setup also uses; give it a secret of its own"
        );
        // Another repository's token, or the agent's credential.
        let mut fixture = fixtures::named_tokens();
        fixture.project = toml::from_str(
            r#"
title = "Named"
repositories = ["app", "lib"]
[code_repository.app]
url = "https://example.com/owner/app.git"
[code_repository.app.tokens.work]
secret = "APP_WORK_TOKEN"
purpose = "push"
default = true
[code_repository.app.tokens.ship]
secret = "SHARED_TOKEN"
purpose = "merge"
merges = true
[code_repository.lib]
url = "https://example.com/owner/lib.git"
token = "SHARED_TOKEN"
"#,
        )
        .unwrap();
        fixture.profiles[0].variable.truncate(1);
        assert_eq!(only_error(&fixture), expected);
        let mut agent = fixtures::named_tokens();
        agent.hosted.tokens.agent = Some("APP_SHIP_TOKEN".into());
        assert_eq!(
            only_error(&agent),
            PlanError::NamedTokenShared {
                repository: "app".into(),
                token: "ship".into(),
                secret: "APP_SHIP_TOKEN".into(),
            }
        );
    }

    #[test]
    fn plan_every_error_is_reported_at_once() {
        let mut fixture = host_is_project();
        fixture.hosted.trigger_kind = None;
        fixture.hosted.workflow_host = Some("elsewhere".into());
        fixture.hosted.caps.kinds.insert("deploy".into(), 2);
        assert_eq!(fixture.build().unwrap_err().len(), 3);
    }
}
