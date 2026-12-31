//! The requirements list with its presence filled in from the forge.
//!
//! [`with_presence`] takes the pure list of `bongos_hosted_model::requirements` and asks the forge
//! for secret names, repository settings and the workflow files. A forge error never gives
//! `present`: the requirement is `unknown` and carries the error's text. No call returns a secret
//! value, so the list holds none.

use std::collections::{BTreeMap, BTreeSet};

use bongos_forge::{
    CallOptions, FileContent, Forge, ForgeError, RepoInfo, RepoRef, SecretScope, WorkflowInfo,
    WorkflowState,
};
use bongos_hosted_model::generate::{DISPATCH_FILE, TIMER_FILE};
use bongos_hosted_model::plan::{HostedPlan, SecretHome, WorkflowHost};
use bongos_hosted_model::requirements::{
    Kind, Presence, Requirement, WAKE_WORKFLOW_FILE, requirements,
};

/// What the checks need beyond the plan.
#[derive(Debug, Clone, Default)]
pub struct PresenceOptions {
    /// The options of every call (the token to read with).
    pub call: CallOptions,
    /// The project repository, which the plan does not name (its URL is a secret's value).
    pub project_repository: Option<RepoRef>,
    /// Owners known to be personal accounts. A secret missing from a repository of any other owner
    /// may be set at organization level, so it is `unknown`, never `missing`.
    pub user_owners: BTreeSet<String>,
}

/// Builds the list and checks each requirement against the forge.
pub fn with_presence(plan: &HostedPlan, forge: &dyn Forge) -> Vec<Requirement> {
    with_presence_options(plan, forge, &PresenceOptions::default())
}

pub use bongos_project_repo_model::repo_ref_of_url;

struct Checker<'a> {
    plan: &'a HostedPlan,
    forge: &'a dyn Forge,
    options: &'a PresenceOptions,
    repos: BTreeMap<String, Result<RepoInfo, ForgeError>>,
    secrets: BTreeMap<String, Result<Vec<String>, ForgeError>>,
    owners: BTreeMap<String, bool>,
}

fn unknown(error: &ForgeError) -> Presence {
    Presence::unknown(error.to_string())
}

impl<'a> Checker<'a> {
    fn host_slug(&self) -> Option<RepoRef> {
        match &self.plan.host {
            WorkflowHost::Repository(name) => self.repository_slug(name),
            WorkflowHost::ProjectRepository => self.options.project_repository.clone(),
        }
    }

    fn repository_slug(&self, name: &str) -> Option<RepoRef> {
        let repository = self.plan.repositories.iter().find(|r| r.name == name)?;
        repo_ref_of_url(&repository.url)
    }

    fn repo_info(&mut self, slug: &RepoRef) -> Result<RepoInfo, ForgeError> {
        let (forge, call) = (self.forge, &self.options.call);
        self.repos
            .entry(slug.to_string())
            .or_insert_with(|| forge.repo_view(call, slug))
            .clone()
    }

    fn secret_list(&mut self, slug: &RepoRef) -> Result<Vec<String>, ForgeError> {
        let (forge, call) = (self.forge, &self.options.call);
        self.secrets
            .entry(slug.to_string())
            .or_insert_with(|| forge.secret_names(call, slug, &SecretScope::Repository))
            .clone()
    }

    /// Whether `owner` is a personal account: listed in the options, else as the forge says. An
    /// owner the forge cannot answer for is not known to be a person.
    fn is_user(&mut self, owner: &str) -> bool {
        if self.options.user_owners.contains(owner) {
            return true;
        }
        let (forge, call) = (self.forge, &self.options.call);
        *self
            .owners
            .entry(owner.to_string())
            .or_insert_with(|| forge.owner_is_user(call, owner).unwrap_or(false))
    }

    fn secret(&mut self, requirement: &mut Requirement) {
        let Some(home) = self
            .plan
            .secrets
            .iter()
            .find(|s| s.name == requirement.name)
            .map(|s| s.home)
        else {
            return;
        };
        let slug = match home {
            SecretHome::Host => self.host_slug(),
            SecretHome::ProjectRepository => self.options.project_repository.clone(),
        };
        let Some(slug) = slug else {
            requirement.presence =
                Presence::unknown("the repository that holds it is not known to bongos");
            return;
        };
        match self.secret_list(&slug) {
            Err(error) => requirement.presence = unknown(&error),
            Ok(names) if names.contains(&requirement.name) => {
                requirement.presence = Presence::Present;
            }
            Ok(_) => {
                let owner = slug.as_str().split('/').next().unwrap_or_default();
                requirement.notes.push(format!("add it to {slug}"));
                requirement.presence = if self.is_user(owner) {
                    Presence::Missing
                } else {
                    Presence::unknown(format!(
                        "not among the secrets of {slug}; it may be set at organization level \
                         (owner {owner})"
                    ))
                };
            }
        }
    }

    fn repository(&mut self, requirement: &mut Requirement) {
        let host_visibility = requirement.name.strip_suffix(" visibility");
        let slug = match host_visibility {
            Some(_) => self.host_slug(),
            None => self.repository_slug(&requirement.name),
        };
        let Some(slug) = slug else {
            requirement.presence = Presence::unknown("its repository is not known to bongos");
            return;
        };
        match self.repo_info(&slug) {
            Err(error) => requirement.presence = unknown(&error),
            Ok(info) => {
                requirement.presence = Presence::Present;
                requirement
                    .notes
                    .push(format!("{slug} is {}", info.visibility));
            }
        }
    }

    fn merge_method(&mut self, requirement: &mut Requirement) {
        let Some(repository) = self
            .plan
            .repositories
            .iter()
            .find(|r| r.name == requirement.name)
        else {
            return;
        };
        let method = repository.merge_method.clone();
        let Some(slug) = repo_ref_of_url(&repository.url) else {
            requirement.presence = Presence::unknown("its repository is not known to bongos");
            return;
        };
        match self.repo_info(&slug) {
            Err(error) => requirement.presence = unknown(&error),
            Ok(info) => {
                let allowed = match method.as_str() {
                    "squash" => Some(info.allow_squash_merge),
                    "merge" => Some(info.allow_merge_commit),
                    "rebase" => Some(info.allow_rebase_merge),
                    _ => None,
                };
                requirement.presence = match allowed {
                    Some(true) => Presence::Present,
                    Some(false) => {
                        requirement
                            .notes
                            .push(format!("allow {method} merges in the settings of {slug}"));
                        Presence::Missing
                    }
                    None => Presence::unknown(format!("unrecognized merge method {method}")),
                };
            }
        }
    }

    fn host(&mut self, requirement: &mut Requirement) {
        let Some(slug) = self.host_slug() else {
            requirement.presence = Presence::unknown("its repository is not known to bongos");
            return;
        };
        let info = match self.repo_info(&slug) {
            Ok(info) => info,
            Err(error) => {
                requirement.presence = unknown(&error);
                return;
            }
        };
        let public = info.visibility == "public";
        requirement.presence = if requirement.name.ends_with(" billing") {
            if public {
                requirement
                    .notes
                    .push("public repository: standard runners are free".into());
                Presence::Present
            } else {
                Presence::unknown(format!(
                    "{slug} is {}: minutes are billed to its owner's plan, which bongos cannot see",
                    info.visibility
                ))
            }
        } else if requirement.name.ends_with(" wait timer") {
            if public {
                Presence::Present
            } else {
                Presence::unknown(format!(
                    "{slug} is {}: a wait timer needs a paid plan, which bongos cannot see",
                    info.visibility
                ))
            }
        } else {
            Presence::Present
        };
    }

    fn workflow_file(&mut self, requirement: &mut Requirement) {
        let separate_wake = requirement.name == WAKE_WORKFLOW_FILE;
        let slug = if separate_wake {
            self.options.project_repository.clone()
        } else {
            self.host_slug()
        };
        let Some(slug) = slug else {
            requirement.presence = Presence::unknown("its repository is not known to bongos");
            return;
        };
        let declared = match (&self.plan.host, separate_wake) {
            (WorkflowHost::Repository(name), false) => self
                .plan
                .repositories
                .iter()
                .find(|r| &r.name == name)
                .and_then(|r| r.default_branch.clone()),
            _ => None,
        };
        let branch = match declared {
            Some(branch) => branch,
            None => match self.repo_info(&slug) {
                Ok(info) => info.default_branch,
                Err(error) => {
                    requirement.presence = unknown(&error);
                    return;
                }
            },
        };
        let call = &self.options.call;
        let file: Result<FileContent, ForgeError> =
            self.forge
                .file_view(call, &slug, &requirement.name, &branch);
        match file {
            Err(ForgeError::NotFound) => {
                requirement.notes.push(format!(
                    "not on the default branch ({branch}) of {slug}; generate and merge it"
                ));
                requirement.presence = Presence::Missing;
                return;
            }
            Err(error) => {
                requirement.presence = unknown(&error);
                return;
            }
            Ok(_) => {}
        }
        let switched_by_dispatch =
            requirement.name == DISPATCH_FILE || requirement.name == TIMER_FILE;
        let workflow: Result<WorkflowInfo, ForgeError> = self.forge.workflow_view(
            call,
            &slug,
            requirement.name.rsplit('/').next().unwrap_or(""),
        );
        requirement.presence = match workflow {
            Err(error) => unknown(&error),
            Ok(info) if info.state == WorkflowState::Enabled => Presence::Present,
            Ok(_) if switched_by_dispatch && !self.plan.switches.dispatch => {
                requirement
                    .notes
                    .push("present, disabled until dispatch is on".into());
                Presence::Present
            }
            Ok(_) => {
                requirement.notes.push(format!("enable it in {slug}"));
                Presence::Missing
            }
        };
    }
}

/// Like [`with_presence`], with the project repository and the call options.
pub fn with_presence_options(
    plan: &HostedPlan,
    forge: &dyn Forge,
    options: &PresenceOptions,
) -> Vec<Requirement> {
    let mut list = requirements(plan);
    if plan.is_empty() {
        return list;
    }
    let mut checker = Checker {
        plan,
        forge,
        options,
        repos: BTreeMap::new(),
        secrets: BTreeMap::new(),
        owners: BTreeMap::new(),
    };
    for requirement in &mut list {
        match requirement.kind {
            Kind::Token | Kind::Secret | Kind::FanSecret => checker.secret(requirement),
            Kind::Repository => checker.repository(requirement),
            Kind::MergeMethod => checker.merge_method(requirement),
            Kind::WorkflowHost => checker.host(requirement),
            Kind::WorkflowFile => checker.workflow_file(requirement),
            _ => {}
        }
    }
    list
}
