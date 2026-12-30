//! The requirements list: everything a hosted project needs outside bongos (repositories,
//! secrets, tokens, an environment, runner labels, caches, caps, switches, gate rules, merge
//! methods, pinned actions, the workflow host and the release pin), one [`Requirement`] each.
//!
//! [`requirements`] is pure and reads only the [`HostedPlan`], so every presence is
//! [`Presence::NotChecked`], [`Presence::Unknown`] or [`Presence::NotVisible`]; the `bongos_hosted`
//! crate asks the forge and fills the rest in. The list holds names, never a secret value.

use std::fmt::Write as _;

use serde::Serialize;

use bongos_project_profile_model::format::Variable;
use bongos_project_repo_model::DeclaredRepository;

use crate::fan::{BranchKind, branch_dropped};
use crate::plan::{
    HostedPlan, KeyedCache, PlanRepository, PlanSecret, SecretHome, SecretReceiver, SecretRole,
    WorkflowHost,
};
use crate::{FanSettings, HostedSettings};

/// The environment of the timer job (its wait timer is the pause between lanes' timer ticks).
pub const TIMER_ENVIRONMENT: &str = "bongos-timer";
/// The workflow file that wakes the dispatcher, in the project repository when it is not the host.
pub const WAKE_WORKFLOW_FILE: &str = ".github/workflows/bongos-wake.yml";

/// The first key to add to a project with no hosted declaration.
pub const FIRST_KEY: &str = "runner = \"<runner label>\"";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Hosted,
    Repository,
    Secret,
    Token,
    Environment,
    RunnerLabel,
    Cache,
    Cap,
    Switch,
    GateRule,
    MergeMethod,
    PinnedAction,
    WorkflowHost,
    WorkflowFile,
    /// Something bongos cannot see; the requirement says what to check by hand.
    External,
    Verify,
    ReleasePin,
    /// A `[fan]` setting, or the variables a branch job does not receive.
    Fan,
    /// A secret a fan workflow's branch job or the dispatcher holds because of `caps.fan_out`.
    FanSecret,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Hosted => "hosted",
            Kind::Repository => "repository",
            Kind::Secret => "secret",
            Kind::Token => "token",
            Kind::Environment => "environment",
            Kind::RunnerLabel => "runner label",
            Kind::Cache => "cache",
            Kind::Cap => "cap",
            Kind::Switch => "switch",
            Kind::GateRule => "gate rule",
            Kind::MergeMethod => "merge method",
            Kind::PinnedAction => "pinned action",
            Kind::WorkflowHost => "workflow host",
            Kind::WorkflowFile => "workflow file",
            Kind::External => "external",
            Kind::Verify => "verify",
            Kind::ReleasePin => "release pin",
            Kind::Fan => "fan",
            Kind::FanSecret => "fan secret",
        }
    }
}

/// Whether a requirement is met.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum Presence {
    Present,
    Missing,
    /// Could not be told; `reason` is the forge's error text or why it cannot be known.
    Unknown {
        reason: String,
    },
    /// Nothing asked the forge.
    NotChecked,
    /// The provider gives bongos no way to see it; check by hand.
    NotVisible,
    /// A gate rule whose workflow definition changed: bongos asks again.
    AsksAgain,
}

impl Presence {
    pub fn unknown(reason: impl Into<String>) -> Self {
        Presence::Unknown {
            reason: reason.into(),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Presence::Present => "present".into(),
            Presence::Missing => "missing".into(),
            Presence::Unknown { reason } => format!("unknown: {reason}"),
            Presence::NotChecked => "not checked".into(),
            Presence::NotVisible => "not visible to bongos".into(),
            Presence::AsksAgain => "asks again".into(),
        }
    }
}

/// The identity of a gate rule, to compare its hash with the workflow's current one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct GateRef {
    pub workflow: String,
    pub layer: String,
    pub hash: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Requirement {
    pub kind: Kind,
    pub name: String,
    pub purpose: String,
    /// What a token or setting should be able to do or be; `none` when it is neither.
    pub scope: String,
    /// Where it lives (`where` in the JSON).
    #[serde(rename = "where")]
    pub location: String,
    pub presence: Presence,
    /// The nodes that receive it, as `<kind> as <VARIABLE>`.
    pub nodes: Vec<String>,
    /// Warnings and what to check by hand.
    pub notes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate: Option<GateRef>,
}

impl Requirement {
    fn new(
        kind: Kind,
        name: impl Into<String>,
        purpose: impl Into<String>,
        location: impl Into<String>,
    ) -> Self {
        Self {
            kind,
            name: name.into(),
            purpose: purpose.into(),
            scope: "none".into(),
            location: location.into(),
            presence: Presence::NotChecked,
            nodes: Vec::new(),
            notes: Vec::new(),
            gate: None,
        }
    }

    fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = scope.into();
        self
    }

    fn presence(mut self, presence: Presence) -> Self {
        self.presence = presence;
        self
    }

    fn note(mut self, note: impl Into<String>) -> Self {
        self.notes.push(note.into());
        self
    }
}

/// The name of the workflow host, for a person.
pub fn host_label(plan: &HostedPlan) -> String {
    match &plan.host {
        WorkflowHost::Repository(name) => name.clone(),
        WorkflowHost::ProjectRepository => "the project repository".into(),
    }
}

/// A plan secret after merging every entry of the same name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedSecret {
    pub name: String,
    pub role: SecretRole,
    pub purposes: Vec<String>,
    pub scopes: Vec<String>,
    pub repositories: Vec<String>,
    pub home: SecretHome,
    pub engine_only: bool,
    pub receivers: Vec<SecretReceiver>,
}

fn push_unique<T: PartialEq>(items: &mut Vec<T>, item: T) {
    if !items.contains(&item) {
        items.push(item);
    }
}

/// The plan's secrets with one entry per name: two repositories that share a token name, or a
/// repository token named like the agent token, merge their repositories, purposes, scopes and
/// receiving nodes. The first entry keeps the role and the home.
pub fn merged_secrets(plan: &HostedPlan) -> Vec<MergedSecret> {
    let mut out: Vec<MergedSecret> = Vec::new();
    for secret in &plan.secrets {
        let slot = match out.iter().position(|m| m.name == secret.name) {
            Some(index) => &mut out[index],
            None => {
                out.push(MergedSecret {
                    name: secret.name.clone(),
                    role: secret.role,
                    purposes: Vec::new(),
                    scopes: Vec::new(),
                    repositories: Vec::new(),
                    home: secret.home,
                    engine_only: false,
                    receivers: Vec::new(),
                });
                out.last_mut().expect("just pushed")
            }
        };
        merge_into(slot, secret);
    }
    out
}

fn merge_into(slot: &mut MergedSecret, secret: &PlanSecret) {
    push_unique(&mut slot.purposes, secret.purpose.clone());
    push_unique(&mut slot.scopes, secret.scope.clone());
    if let Some(repository) = &secret.repository {
        push_unique(&mut slot.repositories, repository.clone());
    }
    slot.engine_only |= secret.engine_only;
    for receiver in &secret.receivers {
        push_unique(&mut slot.receivers, receiver.clone());
    }
}

/// `<kind> as <VARIABLE>`, without repeats.
pub fn receiver_nodes(receivers: &[SecretReceiver]) -> Vec<String> {
    let mut nodes = Vec::new();
    for receiver in receivers {
        push_unique(
            &mut nodes,
            format!("{} as {}", receiver.kind, receiver.variable),
        );
    }
    nodes
}

/// What a keyed cache's row says: the warm job writes it and the newest versions stay.
fn keyed_note(keyed: &KeyedCache) -> String {
    format!(
        "written by the warm job, keeps {}",
        crate::prune::keep(keyed)
    )
}

/// Every requirement of a plan. A plan with no hosted declaration gives one entry that says so
/// and names the first key to add.
pub fn requirements(plan: &HostedPlan) -> Vec<Requirement> {
    if plan.is_empty() {
        return vec![
            Requirement::new(
                Kind::Hosted,
                "no hosted declaration",
                "this project declares no hosted lane kind, so nothing is required",
                "the lane table",
            )
            .note(format!(
                "to host lanes on GitHub, first add {FIRST_KEY} to a [[kind]] of the lane table, \
                 then set trigger_kind in github.toml"
            )),
        ];
    }
    let host = host_label(plan);
    let mut out = Vec::new();

    for repository in &plan.repositories {
        let mut r = Requirement::new(
            Kind::Repository,
            &repository.name,
            if repository.is_host {
                "a code repository of the project; it also hosts the workflows"
            } else {
                "a code repository of the project"
            },
            &repository.url,
        );
        if let Some(branch) = &repository.default_branch {
            r = r.note(format!("default branch: {branch}"));
        }
        out.push(r);
    }

    for secret in merged_secrets(plan) {
        let is_token = !matches!(
            secret.role,
            SecretRole::ProjectRepository | SecretRole::Profile
        );
        let home = match secret.home {
            SecretHome::Host => host.clone(),
            SecretHome::ProjectRepository => "the project repository".to_string(),
        };
        let mut r = Requirement::new(
            if is_token { Kind::Token } else { Kind::Secret },
            &secret.name,
            secret.purposes.join("; "),
            format!("Actions secrets of {home}"),
        )
        .scope(secret.scopes.join("; "));
        r.nodes = receiver_nodes(&secret.receivers);
        if secret.engine_only {
            r = r.note("engine only: never bound to a node");
        }
        out.push(r);
    }

    out.push(
        Requirement::new(
            Kind::Environment,
            TIMER_ENVIRONMENT,
            "the environment of the timer job; its wait timer spaces the timer's ticks",
            &host,
        )
        .note("check by hand: the environment exists and its wait timer is set"),
    );

    for kind in &plan.kinds {
        let mut r = Requirement::new(
            Kind::RunnerLabel,
            &kind.label,
            format!("the runner of hosted kind {}", kind.name),
            "runs-on of the lane workflow",
        );
        r.nodes = vec![kind.name.clone()];
        if kind.moving_label {
            r = r.note(format!(
                "warning: {} ends in -latest, so the provider moves it to a newer image; pin a \
                 versioned label",
                kind.label
            ));
        }
        if kind.profiles.is_empty() {
            r = r.note("no profile lists this label in [runner] labels");
        }
        out.push(r);
    }

    for cache in &plan.caches {
        let mut r = Requirement::new(
            Kind::Cache,
            format!("{}/{}", cache.profile, cache.name),
            format!("paths: {}", cache.paths.join(", ")),
            "the Actions cache of the workflow host",
        );
        r.nodes = cache.kinds.clone();
        if let Some(keyed) = &cache.keyed {
            r = r.note(keyed_note(keyed));
        } else if cache.saved_by.is_empty() {
            r = r.note("restored only; never saved");
        } else {
            r = r.note(format!("saved by {}", cache.saved_by.join(", ")));
        }
        out.push(r);
    }

    let caps = &plan.caps;
    for (name, value) in [
        ("account_jobs", caps.account_jobs),
        ("reserve_jobs", caps.reserve_jobs),
        ("total", caps.total),
    ] {
        let text = match plan.budget.as_ref().map(|d| match name {
            "account_jobs" => d.account,
            "reserve_jobs" => d.reserve,
            _ => d.total,
        }) {
            Some(derived) => format!("{name} {value} ({})", source_text(derived.source)),
            None => format!("{name} = {value}"),
        };
        out.push(Requirement::new(
            Kind::Cap,
            name,
            text,
            "github.toml [caps]",
        ));
    }
    if caps.fan_out > 0 {
        out.push(Requirement::new(
            Kind::Cap,
            "fan_out",
            match &plan.budget {
                Some(d) => format!(
                    "fan_out {} ({}): at most that many hosted branch jobs of fan-outs at once",
                    caps.fan_out,
                    source_text(d.fan_out.source)
                ),
                None => format!(
                    "at most {} hosted branch jobs of fan-outs at once",
                    caps.fan_out
                ),
            },
            "github.toml [caps]",
        ));
    }
    for kind in &plan.kinds {
        out.push(Requirement::new(
            Kind::Cap,
            format!("kind {}", kind.name),
            if plan.budget.is_some() {
                format!(
                    "at most {} jobs of {} at once (derived)",
                    kind.cap, kind.name
                )
            } else {
                format!("at most {} jobs of {} at once", kind.cap, kind.name)
            },
            "github.toml [caps] kind",
        ));
    }

    out.extend(fan_requirements(plan));

    let switches = plan.switches;
    for (name, on) in [
        ("dispatch", switches.dispatch),
        ("health_actions", switches.health_actions),
        ("two_lanes", switches.two_lanes),
        ("stacking", switches.stacking),
        ("cancel", switches.cancel),
    ] {
        out.push(Requirement::new(
            Kind::Switch,
            name,
            if on { "on" } else { "off" },
            "github.toml [switches]",
        ));
    }

    for rule in &plan.gates_not_asked {
        let mut r = Requirement::new(
            Kind::GateRule,
            format!("{} / {}", rule.workflow, rule.node),
            format!("lets work through at layer {} without asking", rule.layer),
            rule.repository
                .clone()
                .unwrap_or_else(|| "the project".into()),
        )
        .note(format!(
            "shown as \"asks again\" when the workflow's definition hash no longer matches {}",
            rule.hash
        ));
        r.gate = Some(GateRef {
            workflow: rule.workflow.clone(),
            layer: rule.layer.clone(),
            hash: rule.hash.clone(),
        });
        out.push(r);
    }

    for repository in &plan.repositories {
        out.push(Requirement::new(
            Kind::MergeMethod,
            &repository.name,
            format!("merges by {}", repository.merge_method),
            format!("settings of {}", repository.name),
        ));
    }

    for action in crate::actions::pinned_actions(plan) {
        out.push(
            Requirement::new(
                Kind::PinnedAction,
                action.action,
                action.purpose,
                "workflow files",
            )
            .note(format!(
                "pinned to commit {} (release {}), never a tag",
                action.sha, action.release
            )),
        );
    }

    out.push(Requirement::new(
        Kind::WorkflowHost,
        &host,
        "the repository whose Actions run the lanes",
        &host,
    ));
    out.push(Requirement::new(
        Kind::Repository,
        format!("{host} visibility"),
        "public or private decides billing and which plan features apply",
        &host,
    ));
    out.push(
        Requirement::new(
            Kind::WorkflowHost,
            format!("{host} billing"),
            "whether Actions minutes on the host are billed",
            "the host owner's plan",
        )
        .note("check by hand: Settings, Billing and plans of the host's owner"),
    );
    out.push(
        Requirement::new(
            Kind::WorkflowHost,
            format!("{host} wait timer"),
            "whether the host's plan allows a wait timer on an environment",
            "the host owner's plan",
        )
        .note("check by hand: wait timers need a public host or a paid plan"),
    );
    for file in workflow_files(plan) {
        let location = if file == WAKE_WORKFLOW_FILE {
            "the project repository".to_string()
        } else {
            host.clone()
        };
        out.push(Requirement::new(
            Kind::WorkflowFile,
            file,
            "a generated workflow file, on the default branch and enabled",
            location,
        ));
    }

    for (name, check) in [
        (
            "required status checks",
            "Settings, Branches (or Rules) of each code repository: the checks a merge needs",
        ),
        (
            "rulesets",
            "Settings, Rules of each code repository and of the host: none may block the bot's pushes",
        ),
        (
            "allowed-actions policy",
            "Settings, Actions, General of the host: the pinned actions must be allowed",
        ),
        (
            "organization secrets",
            "Settings, Secrets of the owner organization: a secret set there does not show in the \
             repository's list",
        ),
    ] {
        out.push(
            Requirement::new(
                Kind::External,
                name,
                "set at the provider",
                "the provider's settings",
            )
            .presence(Presence::NotVisible)
            .note(format!("check by hand: {check}")),
        );
    }

    out.push(
        Requirement::new(
            Kind::Verify,
            "last verify",
            "the last time this list was checked against the forge and passed",
            "bongos",
        )
        .presence(Presence::unknown("no verify result is recorded")),
    );

    out.push(Requirement::new(
        Kind::ReleasePin,
        plan.release_pin.as_deref().unwrap_or("newest release"),
        match &plan.release_pin {
            Some(version) => format!("lanes run bongos release {version}"),
            None => "lanes run the newest release listed".to_string(),
        },
        plan.release_source
            .clone()
            .unwrap_or_else(|| "release source not set".into()),
    ));
    out
}

/// How a derived number's source reads in a requirement row.
fn source_text(source: crate::budget::Source) -> String {
    use crate::budget::Source;
    match source {
        Source::Written => "written".into(),
        Source::Derived => "derived".into(),
        Source::Default => "default".into(),
        Source::Clamped { from } => format!("derived, clamped from {from}"),
    }
}

/// The fan rows of a plan with a `caps.fan_out` above 0 (none without one): each `[fan]` setting
/// with its source, the secrets of the branch job's `env`, the repository tokens the
/// dispatcher's `env` holds for the fan file, and the variables dropped per hosted kind. The fan
/// file itself is listed with the workflow files.
fn fan_requirements(plan: &HostedPlan) -> Vec<Requirement> {
    let mut out = Vec::new();
    if !plan.has_fan_file() {
        return out;
    }
    let default = FanSettings::default();
    let fan = &plan.fan;
    let cache = |settings: &FanSettings| settings.cache.as_str().to_string();
    for (key, value, is_default) in [
        (
            "max_branches",
            fan.max_branches.to_string(),
            fan.max_branches == default.max_branches,
        ),
        (
            "wait_minutes",
            fan.wait_minutes.to_string(),
            fan.wait_minutes == default.wait_minutes,
        ),
        (
            "retries",
            fan.retries.to_string(),
            fan.retries == default.retries,
        ),
        (
            "job_minutes",
            fan.job_minutes.to_string(),
            fan.job_minutes == default.job_minutes,
        ),
        (
            "poll_seconds",
            fan.poll_seconds.to_string(),
            fan.poll_seconds == default.poll_seconds,
        ),
        ("cache", cache(fan), fan.cache == default.cache),
    ] {
        out.push(Requirement::new(
            Kind::Fan,
            format!("fan.{key}"),
            format!("{key} = {value}"),
            if is_default {
                "github.toml [fan] (default)"
            } else {
                "github.toml [fan] (set)"
            },
        ));
    }
    let host = host_label(plan);
    let secret_row = |name: &str, purpose: &str, node: &str| {
        let home = plan
            .secrets
            .iter()
            .find(|secret| secret.name == name)
            .map(|secret| match secret.home {
                SecretHome::Host => host.clone(),
                SecretHome::ProjectRepository => "the project repository".to_string(),
            })
            .unwrap_or_else(|| host.clone());
        let mut r = Requirement::new(
            Kind::FanSecret,
            name,
            purpose,
            format!("Actions secrets of {home}"),
        );
        r.nodes = vec![node.to_string()];
        r
    };
    for name in plan.fan_branch_env_names() {
        out.push(secret_row(
            name,
            "held in the env of the fan workflow's branch job",
            "fan branch job",
        ));
    }
    for name in plan.fan_dispatcher_token_names() {
        out.push(secret_row(
            name,
            "held in the dispatcher's env: its pass deletes the refs of finished fans",
            "dispatcher",
        ));
    }
    for (kind, dropped) in fan_dropped_variables(plan) {
        let purpose = if dropped.is_empty() {
            "no variable is dropped from a branch job".to_string()
        } else {
            format!(
                "a branch job does not receive: {}",
                dropped
                    .iter()
                    .map(|variable| variable.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        };
        let mut r = Requirement::new(
            Kind::Fan,
            format!("dropped {kind}"),
            purpose,
            "profile variables",
        );
        r.nodes = vec![kind];
        out.push(r);
    }
    out
}

/// The profile variables that bind a secret, by hosted kind, the plan holds (the plan keeps only
/// those that bind a secret, which is all a branch job can drop).
fn kind_variables(plan: &HostedPlan, kind: &str) -> Vec<Variable> {
    plan.secrets
        .iter()
        .flat_map(|secret| {
            secret
                .receivers
                .iter()
                .filter(|receiver| receiver.kind == kind)
                .map(|receiver| Variable {
                    scope: receiver.scope.to_string(),
                    name: receiver.variable.clone(),
                    secret: Some(secret.name.clone()),
                    ..Variable::default()
                })
        })
        .collect()
}

/// For each hosted kind, the variables a branch job does not receive ([`branch_dropped`] over the
/// kind's variables).
pub fn fan_dropped_variables(plan: &HostedPlan) -> Vec<(String, Vec<Variable>)> {
    let settings = HostedSettings {
        tokens: plan.tokens.clone(),
        ..HostedSettings::default()
    };
    let repositories: Vec<DeclaredRepository> = plan
        .repositories
        .iter()
        .map(PlanRepository::to_declared)
        .collect();
    plan.kinds
        .iter()
        .map(|kind| {
            let variables = kind_variables(plan, &kind.name);
            (
                kind.name.clone(),
                branch_dropped(&settings, &repositories, &variables, BranchKind::Agent).dropped,
            )
        })
        .collect()
}

/// The paths of the workflow files the generator writes for `plan`: the dispatcher, timer and
/// verify files, one lane file per hosted kind, the fan file with a `caps.fan_out` above 0, and
/// the wake file when another repository hosts the workflows. The same paths `generate` writes.
pub fn workflow_files(plan: &HostedPlan) -> Vec<String> {
    use crate::generate::{DISPATCH_FILE, TIMER_FILE, VERIFY_FILE, fan_file, lane_file};
    let mut files = vec![
        DISPATCH_FILE.to_string(),
        TIMER_FILE.to_string(),
        VERIFY_FILE.to_string(),
    ];
    files.extend(plan.kinds.iter().map(|kind| lane_file(&kind.name)));
    if plan.has_fan_file() {
        files.push(fan_file());
    }
    if !plan.is_empty() && plan.host.is_separate() {
        files.push(WAKE_WORKFLOW_FILE.to_string());
    }
    files
}

/// Marks each gate rule whose stored hash differs from the current hash of its workflow as
/// [`Presence::AsksAgain`], and the others whose current hash is known as present. `current` gives
/// the hash of `(workflow, layer)`, or `None` when it is not known.
pub fn mark_gate_rules(list: &mut [Requirement], current: impl Fn(&str, &str) -> Option<String>) {
    for requirement in list {
        let Some(gate) = &requirement.gate else {
            continue;
        };
        match current(&gate.workflow, &gate.layer) {
            Some(hash) if hash == gate.hash => requirement.presence = Presence::Present,
            Some(_) => requirement.presence = Presence::AsksAgain,
            None => {}
        }
    }
}

/// The list as text, one block per requirement.
pub fn render_text(list: &[Requirement]) -> String {
    let mut out = String::new();
    for requirement in list {
        let _ = writeln!(
            out,
            "[{}] {} {}",
            requirement.presence.text(),
            requirement.kind.label(),
            requirement.name
        );
        let _ = writeln!(out, "    purpose: {}", requirement.purpose);
        let _ = writeln!(out, "    scope: {}", requirement.scope);
        let _ = writeln!(out, "    where: {}", requirement.location);
        if !requirement.nodes.is_empty() {
            let _ = writeln!(out, "    nodes: {}", requirement.nodes.join(", "));
        }
        for note in &requirement.notes {
            let _ = writeln!(out, "    note: {note}");
        }
    }
    out
}

/// The list as pretty JSON (an array).
pub fn render_json(list: &[Requirement]) -> String {
    serde_json::to_string_pretty(list).unwrap_or_else(|_| "[]".into())
}

/// What the requirements check decides: `Fail` when something bongos checked is missing or could
/// not be told, else `Pass`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitClass {
    Pass,
    Fail,
}

/// The heading of the items bongos cannot check through the API.
pub const BY_HAND_HEADING: &str = "Check by hand";

/// Whether the API cannot tell this item, so a person checks it: a requirement the provider gives
/// bongos no way to see, and the Actions billing of the host, which is never read.
pub fn is_by_hand(requirement: &Requirement) -> bool {
    requirement.presence == Presence::NotVisible
        || (requirement.kind == Kind::WorkflowHost && requirement.name.ends_with(" billing"))
}

/// The list in two: the items bongos checked, and the items to check by hand.
pub fn split(list: &[Requirement]) -> (Vec<&Requirement>, Vec<&Requirement>) {
    list.iter()
        .partition(|requirement| !is_by_hand(requirement))
}

/// `Fail` when any checked item is `Missing` or `Unknown`; by-hand items never count, and a list
/// with no hosted lane kind passes.
pub fn exit_class(list: &[Requirement]) -> ExitClass {
    let (checked, _) = split(list);
    let failing = checked.iter().any(|requirement| {
        requirement.kind != Kind::Hosted
            && matches!(
                requirement.presence,
                Presence::Missing | Presence::Unknown { .. }
            )
    });
    if failing {
        ExitClass::Fail
    } else {
        ExitClass::Pass
    }
}

fn write_block(out: &mut String, requirement: &Requirement) {
    let _ = writeln!(out, "    purpose: {}", requirement.purpose);
    let _ = writeln!(out, "    scope: {}", requirement.scope);
    let _ = writeln!(out, "    where: {}", requirement.location);
    if !requirement.nodes.is_empty() {
        let _ = writeln!(out, "    nodes: {}", requirement.nodes.join(", "));
    }
    for note in &requirement.notes {
        let _ = writeln!(out, "    note: {note}");
    }
}

/// The list grouped: each checked item with pass or fail, then [`BY_HAND_HEADING`] with each
/// by-hand item, where to look and why the API cannot tell.
pub fn render_grouped(list: &[Requirement]) -> String {
    render_grouped_labeled(list, "")
}

/// Like [`render_grouped`], with `label` (for example ` (remote, 4 s ago)`) after the pass or
/// fail of an item that was read.
pub fn render_grouped_labeled(list: &[Requirement], label: &str) -> String {
    let (checked, by_hand) = split(list);
    let mut out = String::new();
    for requirement in checked {
        let state = match &requirement.presence {
            Presence::Present => format!("pass{label}"),
            Presence::Missing => format!("fail: missing{label}"),
            Presence::Unknown { reason } => format!("fail: unknown: {reason}"),
            other => other.text(),
        };
        let _ = writeln!(
            out,
            "[{state}] {} {}",
            requirement.kind.label(),
            requirement.name
        );
        write_block(&mut out, requirement);
    }
    if !by_hand.is_empty() {
        let _ = writeln!(out, "{BY_HAND_HEADING}");
        for requirement in by_hand {
            let _ = writeln!(out, "  {} {}", requirement.kind.label(), requirement.name);
            let _ = writeln!(out, "    where to look: {}", requirement.location);
            let why = if requirement.notes.is_empty() {
                requirement.purpose.as_str()
            } else {
                ""
            };
            if !why.is_empty() {
                let _ = writeln!(out, "    why: {why}");
            }
            for note in &requirement.notes {
                let _ = writeln!(out, "    why: {note}");
            }
        }
    }
    out
}

/// The heading of the token section of the requirements view.
pub const TOKENS_HEADING: &str = "Tokens";

/// What a token that cannot merge should be able to do, in `repository`.
fn non_merging_scope(repository: &str) -> String {
    format!("push non-main branches and open pull requests of {repository}")
}

/// What a merging token should be able to do, in `repository`.
fn merging_scope(repository: &str) -> String {
    format!("merge pull requests of {repository}, this repository only")
}

/// Where a token not bound by any profile comes from.
pub const OWN_SIGN_IN: &str = "on this machine: your own sign-in";

/// What the provider must be set up to enforce, as fixed lines.
pub const PROVIDER_GUIDANCE: [&str; 4] = [
    "Protect `main`: require a pull request, require the named checks to pass, and forbid direct pushes and force pushes by the `work` token.",
    "Allow only the `ship` token (or its owner) to merge, and require approvals as the project sees fit.",
    "Give `work` only the scope to push non-main branches and open pull requests; give `ship` the narrowest scope that still merges, limited to this repository.",
    "Name the required checks so the merge cannot pass with a check skipped.",
];

/// One token of one repository, as the token section lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRow {
    pub repository: String,
    pub name: String,
    /// The secret's name, never its value.
    pub secret: String,
    pub purpose: String,
    pub scope: String,
    /// `every workflow`, or each grant as `<workflow> (<layer>): current` or
    /// `<workflow> (<layer>): stale, current hash <hash>`.
    pub holders: Vec<String>,
    /// The lane kinds whose profile binds the secret; empty when no profile names it.
    pub kinds: Vec<String>,
}

/// The token section: each token, the declaration warnings and the provider guidance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRequirements {
    pub tokens: Vec<TokenRow>,
    pub warnings: Vec<String>,
    pub guidance: Vec<String>,
}

/// The token requirements of `project`, from its declarations alone (so they list under local
/// authority and without a hosted plan). `kinds` are the hosted lane kinds; `hashes(workflow,
/// layer)` gives the current hash of a workflow version, or `None` when it is not known.
pub fn token_requirements(
    project: &bongos_work_model::ProjectFile,
    profiles: &[bongos_project_profile_model::Profile],
    kinds: &[crate::plan::PlanKind],
    hashes: impl Fn(&str, &str) -> Option<String>,
) -> TokenRequirements {
    let receivers = crate::plan::receivers_by_secret(profiles, kinds);
    let grants = bongos_project_repo_model::token_grants(project);
    let mut tokens = Vec::new();
    for repository in bongos_project_repo_model::declared_repositories(project) {
        for token in &repository.named_tokens {
            let scope = if token.merges {
                merging_scope(&repository.name)
            } else {
                non_merging_scope(&repository.name)
            };
            let is_default =
                token.default && repository.token.as_deref() == Some(token.secret.as_str());
            let mut holders = Vec::new();
            if is_default {
                holders.push("every workflow".to_string());
            }
            for grant in grants
                .iter()
                .filter(|grant| grant.repository == repository.name && grant.token == token.name)
            {
                let state = match hashes(&grant.workflow, &grant.layer) {
                    _ if grant.hash.is_empty() => "current".to_string(),
                    Some(current) if current == grant.hash => "current".to_string(),
                    Some(current) => format!("stale, current hash {current}"),
                    None => "stale, current hash unknown".to_string(),
                };
                holders.push(format!("{} ({}): {state}", grant.workflow, grant.layer));
            }
            if holders.is_empty() {
                holders.push("no workflow is granted it".to_string());
            }
            let mut bound: Vec<String> = Vec::new();
            for receiver in receivers.get(&token.secret).into_iter().flatten() {
                push_unique(&mut bound, receiver.kind.clone());
            }
            tokens.push(TokenRow {
                repository: repository.name.clone(),
                name: token.name.clone(),
                secret: token.secret.clone(),
                purpose: token.purpose.clone(),
                scope,
                holders,
                kinds: bound,
            });
        }
    }
    TokenRequirements {
        tokens,
        warnings: bongos_project_repo_model::declaration_warnings(project)
            .into_iter()
            .map(|problem| problem.reason)
            .collect(),
        guidance: PROVIDER_GUIDANCE
            .iter()
            .map(|line| line.to_string())
            .collect(),
    }
}

impl TokenRequirements {
    /// The section as text, in the style of the requirements view; empty when the project
    /// declares no token in a `tokens` table.
    pub fn render(&self) -> String {
        if self.tokens.is_empty() && self.warnings.is_empty() {
            return String::new();
        }
        let mut out = String::new();
        let _ = writeln!(out, "{TOKENS_HEADING}");
        for row in &self.tokens {
            let _ = writeln!(
                out,
                "[token] {} {} ({})",
                row.repository, row.name, row.secret
            );
            let _ = writeln!(out, "    purpose: {}", row.purpose);
            let _ = writeln!(out, "    scope: {}", row.scope);
            let _ = writeln!(out, "    holders: {}", row.holders.join(", "));
            if row.kinds.is_empty() {
                let _ = writeln!(out, "    where: {OWN_SIGN_IN}");
            } else {
                let _ = writeln!(out, "    where: lane kinds {}", row.kinds.join(", "));
            }
        }
        for warning in &self.warnings {
            let _ = writeln!(out, "warning: {warning}");
        }
        let _ = writeln!(out, "Provider guidance");
        for line in &self.guidance {
            let _ = writeln!(out, "    {line}");
        }
        out
    }
}
