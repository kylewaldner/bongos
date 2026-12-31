//! The requirements the API can tell, filled in on top of [`crate::requirements`].
//!
//! [`checked_list`] builds the list with the presence the forge gives, retrying a transient error,
//! then reads what a person used to check by hand: the timer environment and its wait timer,
//! whether the plan allows one, the required status checks, the rulesets, whether workflows are
//! enabled, the allowed-actions policy and the organization secrets. A call the token may not make
//! (HTTP 403) leaves the item [`Presence::NotVisible`] with the reason; a transient error that
//! outlasts the retries makes it `unknown`, which counts as failing. The Actions billing is never
//! read: it needs an owner-level token a project is not given, so it is always by hand. Only names
//! and booleans are read and written; no call returns a secret value.

use std::collections::BTreeMap;

use bongos_forge::{
    ActionsPermissions, BranchRule, CallOptions, EnvironmentInfo, Forge, ForgeError, RepoInfo,
    RepoRef,
};
use bongos_hosted_model::actions::pinned_actions;
use bongos_hosted_model::plan::{HostedPlan, WorkflowHost};
use bongos_hosted_model::requirements::{Kind, Presence, Requirement, TIMER_ENVIRONMENT};

use crate::requirements::{PresenceOptions, repo_ref_of_url, with_presence_options};
use crate::retry::{Clock, RetryingForge};

/// How often and how long one API call is tried.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiLimits {
    /// How many times one call is tried: `github_lanes.setup.api_attempts` (default 3).
    pub attempts: u32,
    /// How long one call may take: `github_lanes.setup.api_timeout_seconds` (default 30 seconds).
    pub timeout_seconds: u32,
}

impl Default for ApiLimits {
    fn default() -> Self {
        Self {
            attempts: 3,
            timeout_seconds: 30,
        }
    }
}

/// The name of the item that says whether workflows are enabled in the host.
pub const WORKFLOWS_ENABLED: &str = "workflows enabled";

/// Why the Actions billing is always by hand.
pub const BILLING_REASON: &str = "the billing endpoints need an owner-level token a project is \
     not given; check Settings, Billing and plans of the host's owner";

/// The start of the reason of a secret that is not among the repository's secrets and may be set
/// at organization level (see [`crate::requirements`]).
const ORGANIZATION_LEVEL: &str = "not among the secrets of";

/// The rule types that stop a push to an existing branch. `creation` and `deletion` do not: the
/// lanes push to branches that exist and never delete the default branch.
const PUSH_BLOCKING_RULES: [&str; 3] = ["update", "non_fast_forward", "required_signatures"];

/// What one read says about one item.
enum Outcome {
    Ok(String),
    Missing(String),
    ByHand(String),
    Unknown(String),
}

fn failure(error: &ForgeError, what: &str, whereto: &str) -> Outcome {
    match error {
        ForgeError::Forbidden => Outcome::ByHand(format!(
            "the token cannot read {what} (HTTP 403); check {whereto}"
        )),
        other => Outcome::Unknown(other.to_string()),
    }
}

/// Sets the presence of `requirement` from what its reads said: missing beats unknown, unknown
/// beats by hand, and by hand beats present.
fn conclude(requirement: &mut Requirement, outcomes: Vec<Outcome>) {
    requirement
        .notes
        .retain(|note| !note.starts_with("check by hand"));
    let texts = |wanted: fn(&Outcome) -> Option<&str>| -> Vec<String> {
        outcomes
            .iter()
            .filter_map(|o| wanted(o).map(str::to_string))
            .collect()
    };
    let missing = texts(|o| match o {
        Outcome::Missing(text) => Some(text),
        _ => None,
    });
    let unknown = texts(|o| match o {
        Outcome::Unknown(text) => Some(text),
        _ => None,
    });
    let by_hand = texts(|o| match o {
        Outcome::ByHand(text) => Some(text),
        _ => None,
    });
    if !missing.is_empty() {
        requirement.presence = Presence::Missing;
        requirement.notes.extend(missing);
    } else if !unknown.is_empty() {
        requirement.presence = Presence::unknown(unknown.join("; "));
    } else if !by_hand.is_empty() {
        requirement.presence = Presence::NotVisible;
        requirement.notes.extend(by_hand);
    } else {
        requirement.presence = Presence::Present;
        requirement.notes.extend(texts(|o| match o {
            Outcome::Ok(text) => Some(text),
            _ => None,
        }));
    }
}

/// Whether `text` matches `pattern`, where `*` stands for any run of characters.
fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (first, rest) = parts.split_first().expect("split gives one part");
    let Some(mut remaining) = text.strip_prefix(first) else {
        return false;
    };
    let Some((last, middle)) = rest.split_last() else {
        return remaining.is_empty();
    };
    for part in middle {
        match remaining.find(part) {
            Some(at) => remaining = &remaining[at + part.len()..],
            None => return false,
        }
    }
    remaining.ends_with(last)
}

struct Api<'a> {
    plan: &'a HostedPlan,
    forge: &'a dyn Forge,
    call: &'a CallOptions,
    options: &'a PresenceOptions,
    repos: BTreeMap<String, Result<RepoInfo, ForgeError>>,
}

impl Api<'_> {
    fn host(&self) -> Option<RepoRef> {
        match &self.plan.host {
            WorkflowHost::Repository(name) => {
                let repository = self.plan.repositories.iter().find(|r| &r.name == name)?;
                repo_ref_of_url(&repository.url)
            }
            WorkflowHost::ProjectRepository => self.options.project_repository.clone(),
        }
    }

    /// The code repositories with the default branch the plan declares, if it does.
    fn code_repositories(&self) -> Vec<(RepoRef, Option<String>)> {
        self.plan
            .repositories
            .iter()
            .filter_map(|r| Some((repo_ref_of_url(&r.url)?, r.default_branch.clone())))
            .collect()
    }

    fn info(&mut self, slug: &RepoRef) -> Result<RepoInfo, ForgeError> {
        let (forge, call) = (self.forge, self.call);
        self.repos
            .entry(slug.to_string())
            .or_insert_with(|| forge.repo_view(call, slug))
            .clone()
    }

    fn branch(&mut self, slug: &RepoRef, declared: Option<String>) -> Result<String, ForgeError> {
        match declared {
            Some(branch) => Ok(branch),
            None => Ok(self.info(slug)?.default_branch),
        }
    }

    /// One read per code repository (and per `extra` slug), each on its default branch.
    fn per_branch(
        &mut self,
        extra: Option<RepoRef>,
        what: &str,
        read: impl Fn(&dyn Forge, &CallOptions, &RepoRef, &str) -> Outcome,
    ) -> Vec<Outcome> {
        let mut targets = self.code_repositories();
        if let Some(slug) = extra
            && !targets.iter().any(|(known, _)| known == &slug)
        {
            targets.push((slug, None));
        }
        if targets.is_empty() {
            return vec![Outcome::Unknown(
                "no code repository is known to bongos".into(),
            )];
        }
        targets
            .into_iter()
            .map(|(slug, declared)| match self.branch(&slug, declared) {
                Ok(branch) => read(self.forge, self.call, &slug, &branch),
                Err(error) => failure(
                    &error,
                    &format!("the settings of {slug}"),
                    &format!("Settings of {slug} ({what})"),
                ),
            })
            .collect()
    }

    fn required_checks(&mut self) -> Vec<Outcome> {
        self.per_branch(
            None,
            "the default branch",
            |forge, call, slug, branch| match forge.branch_required_checks(call, slug, branch) {
                // Informational: a project may merge with no check, so this does not block.
                Ok(names) if names.is_empty() => Outcome::Ok(format!(
                    "{slug}: {branch} requires no status check; add the checks a merge needs in \
                     Settings, Branches"
                )),
                Ok(names) => Outcome::Ok(format!("{slug}: {branch} requires {}", names.join(", "))),
                Err(error) => failure(
                    &error,
                    &format!("the branch protection of {slug}"),
                    &format!("Settings, Branches of {slug} (protection needs administration read)"),
                ),
            },
        )
    }

    fn rulesets(&mut self) -> Vec<Outcome> {
        let host = self.host();
        self.per_branch(host, "rulesets", |forge, call, slug, branch| {
            let rules: Vec<BranchRule> = match forge.branch_rules(call, slug, branch) {
                Ok(rules) => rules,
                Err(error) => {
                    return failure(
                        &error,
                        &format!("the rulesets of {slug}"),
                        &format!("Settings, Rules of {slug}"),
                    );
                }
            };
            let blocking: Vec<&str> = rules
                .iter()
                .map(|rule| rule.kind.as_str())
                .filter(|kind| PUSH_BLOCKING_RULES.contains(kind))
                .collect();
            if blocking.is_empty() {
                Outcome::Ok(format!("{slug}: no rule blocks a push to {branch}"))
            } else {
                // The rules the token reads carry no bypass actors, so whether the bot may
                // bypass them cannot be told.
                Outcome::ByHand(format!(
                    "{slug}: rules on {branch} block pushes ({}); the token cannot see whether \
                     the bot may bypass them; check Settings, Rules of {slug}",
                    blocking.join(", ")
                ))
            }
        })
    }

    fn allowed_actions(
        &self,
        host: &RepoRef,
        permissions: &Result<ActionsPermissions, ForgeError>,
    ) -> Outcome {
        let whereto = format!("Settings, Actions, General of {host}");
        let permissions = match permissions {
            Ok(permissions) => permissions,
            Err(error) => return failure(error, "the Actions permissions", &whereto),
        };
        let pinned = pinned_actions(self.plan);
        if pinned.is_empty() {
            return Outcome::Ok("no action is pinned, so none needs to be allowed".into());
        }
        let names: Vec<&str> = pinned.iter().map(|action| action.action).collect();
        match permissions.allowed_actions.as_deref() {
            None | Some("all") => Outcome::Ok(format!("{host} allows every action")),
            Some("local_only") => Outcome::Missing(format!(
                "{host} allows only its own actions; allow {} in {whereto}",
                names.join(", ")
            )),
            Some("selected") => {
                let selected = match self.forge.selected_actions(self.call, host) {
                    Ok(selected) => selected,
                    Err(error) => return failure(&error, "the allowed actions", &whereto),
                };
                let blocked: Vec<&str> = pinned
                    .iter()
                    .filter(|action| {
                        let repo_path: Vec<&str> = action.action.splitn(3, '/').take(2).collect();
                        let forms = [
                            action.uses(),
                            action.action.to_string(),
                            format!("{}@{}", repo_path.join("/"), action.sha),
                            repo_path.join("/"),
                        ];
                        let owned =
                            selected.github_owned_allowed && action.action.starts_with("actions/");
                        !owned
                            && !selected
                                .patterns_allowed
                                .iter()
                                .any(|pattern| forms.iter().any(|form| glob(pattern, form)))
                    })
                    .map(|action| action.action)
                    .collect();
                if blocked.is_empty() {
                    Outcome::Ok(format!("{host} allows the pinned actions"))
                } else {
                    Outcome::Missing(format!(
                        "{host} does not allow {}; add them in {whereto}",
                        blocked.join(", ")
                    ))
                }
            }
            Some(other) => Outcome::Unknown(format!("unrecognized allowed-actions policy {other}")),
        }
    }

    fn fill(&mut self, list: &mut Vec<Requirement>) {
        let host = self.host();
        let host_text = host
            .as_ref()
            .map_or("its repository".to_string(), RepoRef::to_string);
        let unknown_host = || {
            vec![Outcome::Unknown(
                "its repository is not known to bongos".into(),
            )]
        };

        let environment: Option<Result<EnvironmentInfo, ForgeError>> = host.as_ref().map(|slug| {
            self.forge
                .environment_view(self.call, slug, TIMER_ENVIRONMENT)
        });
        let permissions: Option<Result<ActionsPermissions, ForgeError>> = host
            .as_ref()
            .map(|slug| self.forge.actions_permissions(self.call, slug));

        let timer_row = |name: &str| name.ends_with(" wait timer");
        for index in 0..list.len() {
            let (kind, name) = (list[index].kind, list[index].name.clone());
            let outcomes = match (kind, name.as_str()) {
                (Kind::Environment, TIMER_ENVIRONMENT) => match &environment {
                    None => unknown_host(),
                    Some(Ok(view)) if !view.exists => vec![Outcome::Missing(format!(
                        "create the environment in Settings, Environments of {host_text}"
                    ))],
                    Some(Ok(view)) => match view.wait_timer.filter(|minutes| *minutes > 0) {
                        Some(minutes) => {
                            vec![Outcome::Ok(format!("wait timer: {minutes} minutes"))]
                        }
                        None => vec![Outcome::Missing(format!(
                            "set a wait timer on the environment in {host_text}"
                        ))],
                    },
                    Some(Err(error)) => vec![failure(
                        error,
                        "the environment",
                        &format!("Settings, Environments of {host_text}"),
                    )],
                },
                (Kind::WorkflowHost, name) if name.ends_with(" billing") => {
                    list[index]
                        .notes
                        .retain(|note| !note.starts_with("check by hand"));
                    list[index].presence = Presence::NotVisible;
                    list[index].notes.push(BILLING_REASON.to_string());
                    continue;
                }
                (Kind::WorkflowHost, name) if timer_row(name) => match &host {
                    None => unknown_host(),
                    Some(slug) => vec![self.wait_timer_allowed(slug, &environment)],
                },
                (Kind::External, "required status checks") => self.required_checks(),
                (Kind::External, "rulesets") => self.rulesets(),
                (Kind::External, "allowed-actions policy") => match (&host, &permissions) {
                    (Some(slug), Some(permissions)) => {
                        vec![self.allowed_actions(slug, permissions)]
                    }
                    _ => unknown_host(),
                },
                _ => continue,
            };
            conclude(&mut list[index], outcomes);
        }

        let mut enabled = Requirement {
            kind: Kind::External,
            name: WORKFLOWS_ENABLED.into(),
            purpose: "Actions must be enabled in the host repository for the workflows to run"
                .into(),
            scope: "none".into(),
            location: format!("Settings, Actions, General of {host_text}"),
            presence: Presence::NotChecked,
            nodes: Vec::new(),
            notes: Vec::new(),
            gate: None,
        };
        let outcomes = match &permissions {
            None => unknown_host(),
            Some(Ok(p)) if p.enabled => {
                vec![Outcome::Ok(format!("Actions are enabled in {host_text}"))]
            }
            Some(Ok(_)) => vec![Outcome::Missing(format!(
                "Actions are disabled in {host_text}; enable them in Settings, Actions, General"
            ))],
            Some(Err(error)) => vec![failure(
                error,
                "the Actions permissions",
                &format!("Settings, Actions, General of {host_text}"),
            )],
        };
        conclude(&mut enabled, outcomes);
        list.push(enabled);

        self.organization_secrets(list, host.as_ref());
    }

    fn wait_timer_allowed(
        &mut self,
        host: &RepoRef,
        environment: &Option<Result<EnvironmentInfo, ForgeError>>,
    ) -> Outcome {
        let info = match self.info(host) {
            Ok(info) => info,
            Err(error) => {
                return failure(
                    &error,
                    &format!("the visibility of {host}"),
                    &format!("Settings of {host}"),
                );
            }
        };
        if info.visibility == "public" {
            return Outcome::Ok(format!("{host} is public: a wait timer is allowed"));
        }
        match environment {
            Some(Ok(view)) if view.wait_timer.is_some_and(|minutes| minutes > 0) => {
                Outcome::Ok("the environment has a wait timer, so the plan allows one".into())
            }
            Some(Ok(_)) => Outcome::ByHand(format!(
                "{host} is {} and the environment has no wait timer set: the API does not tell a \
                 repository token the owner's plan; check Settings, Billing and plans of the \
                 owner",
                info.visibility
            )),
            Some(Err(error)) => failure(
                error,
                "the environment",
                &format!("Settings, Environments of {host}"),
            ),
            None => Outcome::Unknown("its repository is not known to bongos".into()),
        }
    }

    /// The organization secrets of the host: the item, and the secrets that were `unknown` for
    /// maybe being set at organization level, now present or missing.
    fn organization_secrets(&mut self, list: &mut [Requirement], host: Option<&RepoRef>) {
        let Some(item) = list
            .iter()
            .position(|r| r.kind == Kind::External && r.name == "organization secrets")
        else {
            return;
        };
        let Some(host) = host else {
            let outcomes = vec![Outcome::Unknown(
                "its repository is not known to bongos".into(),
            )];
            conclude(&mut list[item], outcomes);
            return;
        };
        // GitHub decides which organization secrets a repository sees per repository, so each
        // secret is read against the repository it lives in; the host is always read.
        let mut groups: BTreeMap<String, (RepoRef, Vec<usize>)> = BTreeMap::new();
        groups.insert(host.to_string(), (host.clone(), Vec::new()));
        for (index, requirement) in list.iter().enumerate() {
            let Presence::Unknown { reason } = &requirement.presence else {
                continue;
            };
            let Some(rest) = reason.strip_prefix(ORGANIZATION_LEVEL) else {
                continue;
            };
            let slug_text = rest.trim_start().split(';').next().unwrap_or_default();
            let Some(slug) = RepoRef::parse(slug_text) else {
                continue;
            };
            groups
                .entry(slug.to_string())
                .or_insert_with(|| (slug, Vec::new()))
                .1
                .push(index);
        }
        let mut outcomes = Vec::new();
        for (slug, indexes) in groups.into_values() {
            let names = match self.forge.repo_organization_secret_names(self.call, &slug) {
                Ok(names) => names,
                // A repository of a personal account has no organization.
                Err(ForgeError::NotFound) => Vec::new(),
                // GitHub answers a user-owned repository with HTTP 422 rather than 404; only an
                // owner that is a user account is excused, so an organization's failure shows.
                Err(ForgeError::Other(_))
                    if matches!(
                        self.forge.owner_is_user(
                            self.call,
                            slug.as_str().split('/').next().unwrap_or("")
                        ),
                        Ok(true)
                    ) =>
                {
                    Vec::new()
                }
                Err(error) => {
                    let outcome = failure(
                        &error,
                        &format!("the organization secrets of {slug}"),
                        "Settings, Secrets of the owner organization",
                    );
                    if let Outcome::ByHand(reason) = &outcome {
                        for index in &indexes {
                            list[*index].presence = Presence::NotVisible;
                            list[*index].notes.push(reason.clone());
                        }
                    }
                    outcomes.push(outcome);
                    continue;
                }
            };
            let mut found = Vec::new();
            let mut absent = Vec::new();
            for index in indexes {
                let requirement = &mut list[index];
                if names.contains(&requirement.name) {
                    requirement.presence = Presence::Present;
                    requirement
                        .notes
                        .push("set at organization level".to_string());
                    found.push(requirement.name.clone());
                } else {
                    requirement.presence = Presence::Missing;
                    absent.push(requirement.name.clone());
                }
            }
            outcomes.push(if absent.is_empty() {
                Outcome::Ok(format!(
                    "{} organization secrets are visible to {slug}; the plan's secrets set \
                     there: {}",
                    names.len(),
                    if found.is_empty() {
                        "none".to_string()
                    } else {
                        found.join(", ")
                    }
                ))
            } else {
                Outcome::Missing(format!(
                    "not set at {slug} or its organization: {}",
                    absent.join(", ")
                ))
            });
        }
        conclude(&mut list[item], outcomes);
    }
}

/// The requirements of `plan` with the presence from `forge`, every call retried on a transient
/// error as `limits` and `clock` say, and the items the API can tell filled in. Nothing is
/// required (and nothing is called) for a plan with no hosted lane kind.
pub fn checked_list(
    plan: &HostedPlan,
    forge: &dyn Forge,
    options: &PresenceOptions,
    limits: ApiLimits,
    clock: &dyn Clock,
) -> Vec<Requirement> {
    let retrying = RetryingForge::new(forge, clock, limits.attempts, limits.timeout_seconds);
    let mut list = with_presence_options(plan, &retrying, options);
    if plan.is_empty() {
        return list;
    }
    let mut api = Api {
        plan,
        forge: &retrying,
        call: &options.call,
        options,
        repos: BTreeMap::new(),
    };
    api.fill(&mut list);
    list
}
