//! The requirements list: everything a hosted project needs outside bongos (repositories,
//! secrets, tokens, an environment, runner labels, caches, caps, switches, gate rules, merge
//! methods, pinned actions, the workflow host and the release pin), one [`Requirement`] each.
//!
//! [`requirements`] is pure and reads only the [`HostedPlan`], so every presence is
//! [`Presence::NotChecked`], [`Presence::Unknown`] or [`Presence::NotVisible`]; the `bongos_hosted`
//! crate asks the forge and fills the rest in. The list holds names, never a secret value.

use std::fmt::Write as _;

use serde::Serialize;

use crate::plan::{HostedPlan, PlanSecret, SecretHome, SecretReceiver, SecretRole, WorkflowHost};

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
        if cache.saved_by.is_empty() {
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
        out.push(Requirement::new(
            Kind::Cap,
            name,
            format!("{name} = {value}"),
            "github.toml [caps]",
        ));
    }
    for kind in &plan.kinds {
        out.push(Requirement::new(
            Kind::Cap,
            format!("kind {}", kind.name),
            format!("at most {} jobs of {} at once", kind.cap, kind.name),
            "github.toml [caps] kind",
        ));
    }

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
