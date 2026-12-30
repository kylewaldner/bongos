//! The hosted rules that need no network: one list that set up, verify and the definitions
//! check all run, so a rule added to [`RULES`] shows in each of them.
//!
//! A rule reads parsed values only ([`OfflineInput`]): the plan, the generate options, the
//! authority and the project repository. It holds no forge, Git or runner and makes no call.

use bongos_forge::RepoRef;
use bongos_hosted_model::generate::{GenerateOptions, generate_checked};
use bongos_hosted_model::plan::{HostedPlan, PlanError, WorkflowHost};
use bongos_project_repo_model::release::release_address;

use crate::requirements::repo_ref_of_url;
use crate::set_up::Refusal;

/// What the project repository (the checkout's `origin`) is known to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin<'a> {
    /// `origin` was not read (an offline check of a checkout): the rules that need it are skipped.
    NotGiven,
    /// `origin` was read; `None` when it names no repository bongos knows.
    Given(Option<&'a RepoRef>),
}

/// What the offline rules read.
#[derive(Debug, Clone, Copy)]
pub struct OfflineInput<'a> {
    /// Whether the project's shared writes are made in its own transaction.
    pub local_authority: bool,
    /// The plan, or the problems that keep it from being built.
    pub plan: &'a Result<HostedPlan, Vec<PlanError>>,
    /// Carries the commit of the definitions written in every header.
    pub options: &'a GenerateOptions,
    /// The project repository, which the plan does not name.
    pub origin: Origin<'a>,
}

/// One offline rule: a stable name and the refusals it finds.
#[derive(Clone, Copy)]
pub struct HostedRule {
    pub name: &'static str,
    pub check: fn(&OfflineInput<'_>) -> Vec<Refusal>,
}

impl std::fmt::Debug for HostedRule {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostedRule")
            .field("name", &self.name)
            .finish()
    }
}

/// Every offline rule, in the order set up refuses.
pub static RULES: &[HostedRule] = &[
    HostedRule {
        name: "hosted-local-authority",
        check: local_authority,
    },
    HostedRule {
        name: "hosted-plan",
        check: plan,
    },
    HostedRule {
        name: "hosted-release-source",
        check: release_source,
    },
    HostedRule {
        name: "hosted-generate",
        check: generate,
    },
    HostedRule {
        name: "hosted-repository",
        check: repository,
    },
];

/// Every refusal of [`RULES`], rule by rule in order.
pub fn refusals(input: &OfflineInput<'_>) -> Vec<Refusal> {
    refusals_with(RULES, input)
}

/// Every refusal of `rules`, rule by rule in order (a test passes its own list).
pub fn refusals_with(rules: &[HostedRule], input: &OfflineInput<'_>) -> Vec<Refusal> {
    rules.iter().flat_map(|rule| (rule.check)(input)).collect()
}

/// The refusals of `rules`, each with the name of the rule that found it.
pub fn named_refusals(
    rules: &[HostedRule],
    input: &OfflineInput<'_>,
) -> Vec<(&'static str, Refusal)> {
    rules
        .iter()
        .flat_map(|rule| (rule.check)(input).into_iter().map(|r| (rule.name, r)))
        .collect()
}

/// The refusal set up gives: the first of [`refusals_with`], except that the plan's problems,
/// one refusal each in the list, are one refusal that carries them all.
pub fn first_refusal(rules: &[HostedRule], input: &OfflineInput<'_>) -> Option<Refusal> {
    let found = rules
        .iter()
        .map(|rule| (rule.check)(input))
        .find(|found| !found.is_empty())?;
    let mut found = found.into_iter();
    let first = found.next()?;
    let Refusal::Plan(mut errors) = first else {
        return Some(first);
    };
    for refusal in found {
        if let Refusal::Plan(more) = refusal {
            errors.extend(more);
        }
    }
    Some(Refusal::Plan(errors))
}

fn local_authority(input: &OfflineInput<'_>) -> Vec<Refusal> {
    if input.local_authority {
        vec![Refusal::LocalAuthority]
    } else {
        Vec::new()
    }
}

/// One refusal per problem of the plan; a plan refused with no problem named still refuses.
fn plan(input: &OfflineInput<'_>) -> Vec<Refusal> {
    match input.plan {
        Ok(_) => Vec::new(),
        Err(errors) if errors.is_empty() => vec![Refusal::Plan(Vec::new())],
        Err(errors) => errors
            .iter()
            .map(|error| Refusal::Plan(vec![error.clone()]))
            .collect(),
    }
}

fn release_source(input: &OfflineInput<'_>) -> Vec<Refusal> {
    match input.plan {
        Ok(plan) if !plan.is_empty() => match plan.release_source.as_deref() {
            None => vec![Refusal::MissingReleaseSource],
            Some(source) => release_address(source, plan.release_pin.as_deref())
                .err()
                .map(Refusal::UnaddressableReleasePin)
                .into_iter()
                .collect(),
        },
        _ => Vec::new(),
    }
}

fn generate(input: &OfflineInput<'_>) -> Vec<Refusal> {
    match input.plan {
        Ok(plan) => generate_checked(plan, input.options)
            .err()
            .map(Refusal::Generate)
            .into_iter()
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// The repository that holds the workflows, as [`host_of`] finds it.
pub(crate) enum Host {
    Known(RepoRef),
    Unknown,
    /// The project repository, whose `origin` was not read.
    NotChecked,
}

/// The repository that holds the workflows of `plan`, with `origin` for the project repository.
pub(crate) fn host_of(plan: &HostedPlan, origin: Origin<'_>) -> Host {
    let found = match &plan.host {
        WorkflowHost::ProjectRepository => match origin {
            Origin::NotGiven => return Host::NotChecked,
            Origin::Given(repository) => repository.cloned(),
        },
        WorkflowHost::Repository(name) => plan
            .repositories
            .iter()
            .find(|repository| &repository.name == name)
            .and_then(|repository| repo_ref_of_url(&repository.url)),
    };
    found.map_or(Host::Unknown, Host::Known)
}

/// The workflow host must be known, and the project repository too when another one holds the
/// workflows. The parts that need `origin` are skipped when it was not read.
fn repository(input: &OfflineInput<'_>) -> Vec<Refusal> {
    let Ok(plan) = input.plan else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Host::Unknown = host_of(plan, input.origin) {
        out.push(Refusal::UnknownRepository(
            "the repository that holds the workflows".to_string(),
        ));
    }
    if plan.host.is_separate() && input.origin == Origin::Given(None) {
        out.push(Refusal::UnknownRepository(
            "the project repository".to_string(),
        ));
    }
    out
}
