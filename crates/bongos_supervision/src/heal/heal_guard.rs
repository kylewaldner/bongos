//! The tool-call guard of heal runs: the `fix` step of a run the healer started gets four rules
//! added to its tool-call policy, and the run's policy is forced to `enforce`.
//!
//! - `healer-protected` refuses an edit of the protected section
//!   ([`bongos_supervision_model::protected`]): its whole files as `edit_paths`, its TOML keys as
//!   `edit_keys`, each anchored at the heal's working copy and at its `definitions/` folder, both
//!   as recorded and with symbolic links resolved.
//! - `healer-repo-config` refuses an edit of a `.git` file or folder at any depth of the copy and
//!   of its `.claude` folder, under both forms of the copy.
//! - `healer-outside-copy` refuses an edit of any path outside the working copy.
//! - `healer-no-shell` refuses the Bash tool.
//!
//! The protected section's gate-reach rule (a route edit that skips a gate or the merge node)
//! is a whole-graph check that no single key names; it stays with the landing checks.
//!
//! A heal run whose working copy is not known yet gets rules that refuse every edit (fail
//! closed).
//!
//! A repair run is a run whose claimed queue item is a repair (the item says what it heals).
//! Every node of a repair run, not only `fix`, gets two rules, and its policy is forced to
//! `enforce`:
//!
//! - `repair-protected` refuses an edit of the protected section, built as `healer-protected` is.
//! - `repair-hosted-declarations` refuses an edit of the hosted lanes' declarations: the
//!   `definitions/github/` folder, the generated `.github/workflows/bongos-<name>.yml` files and
//!   the lane table's `runner` keys.
//!
//! Ordinary edits and the shell stay open to a repair run. Whether a run's claim is a repair is
//! read from the [`RepairClaimSource`] global, which the host that owns the queues registers;
//! with no source registered no run is a repair. A claim that cannot be read counts as a repair
//! (fail closed). A repair run whose working copy is not known gets rules that refuse every edit.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use bongos_project_repo_model::layout::{
    DEFINITIONS_DIR, GITHUB_DIR, HOSTED_WORKFLOW_PREFIX, HOSTED_WORKFLOW_SUFFIX, LANES_TABLE_FILE,
};
use bongos_supervision_model::protected::{
    PROJECT_ADDITIONS_FILE, ProtectedRule, ProtectedSection, baked_in,
};
use bongos_unattended_model::edit_match::EditKeys;
use bongos_unattended_model::policy::{Action, Match, Mode, Rule};
use bongos_workflow::tool_policy::{ExtraPolicyRules, ExtraRuleSource, PolicyRun};
use bongos_workflow_model::record::StartedBy;
use gpui::{App, Global};

/// The node of a heal run that edits.
pub(crate) const FIX_NODE: &str = "fix";
/// The rule that refuses an edit of the protected section.
pub(crate) const HEALER_PROTECTED: &str = "healer-protected";
/// The rule that refuses an edit outside the heal's working copy.
pub(crate) const HEALER_OUTSIDE_COPY: &str = "healer-outside-copy";
/// The rule that refuses the shell on the fix node.
pub(crate) const HEALER_NO_SHELL: &str = "healer-no-shell";
/// The rule that refuses an edit of the copy's repository data or tool configuration.
pub(crate) const HEALER_REPO_CONFIG: &str = "healer-repo-config";
/// What `healer-repo-config` tells the agent.
pub(crate) const REPO_CONFIG_MESSAGE: &str =
    "repository and tool configuration are outside what a heal may edit; file a proposal instead";
/// What `healer-protected` tells the agent.
pub(crate) const PROTECTED_MESSAGE: &str =
    "caps are in the protected section; file a proposal instead";
/// The source the guard's rules are shown with.
pub(crate) const GUARD_SOURCE: &str = "supervision";
/// The rule that refuses a repair run's edit of the protected section.
pub(crate) const REPAIR_PROTECTED: &str = "repair-protected";
/// What `repair-protected` tells the agent.
pub(crate) const REPAIR_PROTECTED_MESSAGE: &str =
    "the protected section is outside what a repair may edit; file a proposal instead";
/// The rule that refuses a repair run's edit of the hosted lanes' declarations.
pub(crate) const REPAIR_HOSTED_DECLARATIONS: &str = "repair-hosted-declarations";
/// What `repair-hosted-declarations` tells the agent.
pub(crate) const HOSTED_DECLARATIONS_MESSAGE: &str = "hosted lane declarations (definitions/github, the generated .github/workflows/bongos-*.yml files, the lane table's runner keys) are outside what a repair may edit; file a proposal instead";
/// The key paths of the lane table that `repair-hosted-declarations` keeps: every lane kind's
/// `runner`.
pub(crate) const LANE_RUNNER_KEYS: [&str; 1] = ["kind.*.runner"];

/// The paths, from the working copy, `repair-hosted-declarations` refuses: the hosted lanes'
/// settings folder under `definitions/` and the generated workflows directly in
/// `.github/workflows/` (`*` stays inside one path segment).
pub(crate) fn hosted_declaration_globs() -> [String; 3] {
    [
        format!("{DEFINITIONS_DIR}/{GITHUB_DIR}"),
        format!("{DEFINITIONS_DIR}/{GITHUB_DIR}/**"),
        format!("{HOSTED_WORKFLOW_PREFIX}*{HOSTED_WORKFLOW_SUFFIX}"),
    ]
}

/// What a run's claimed queue item says about the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RepairClaim {
    /// The run claims no queue item.
    NoClaim,
    /// The run claims an item that is not a repair.
    Plain,
    /// The run claims a repair item.
    Repair,
    /// The run's claim cannot be read; treated as a repair (fail closed).
    Unreadable,
}

impl RepairClaim {
    /// Whether the repair rules apply to a run with this claim.
    pub fn is_guarded(self) -> bool {
        matches!(self, Self::Repair | Self::Unreadable)
    }
}

/// Reads the claim of a run by its id; implemented by the host that owns the queues.
pub(crate) trait RepairClaims {
    fn claim_of(&self, run_id: &str, cx: &App) -> RepairClaim;
}

/// The registered [`RepairClaims`] the guard asks; none registered means no run is a repair.
pub(crate) struct RepairClaimSource(Rc<dyn RepairClaims>);

impl Global for RepairClaimSource {}

impl RepairClaimSource {
    /// Makes `source` the one the guard asks, replacing any registered before.
    pub fn register(source: Rc<dyn RepairClaims>, cx: &mut App) {
        cx.set_global(Self(source));
    }

    /// The claim of run `run_id`: [`RepairClaim::NoClaim`] when no source is registered.
    pub fn claim_of(run_id: &str, cx: &App) -> RepairClaim {
        cx.try_global::<Self>()
            .map_or(RepairClaim::NoClaim, |source| source.0.claim_of(run_id, cx))
    }
}

/// The [`RepairClaims`] of the host that owns the queues: the run's claimed item, read from the
/// claims the queue watch keeps for each project that follows self-healing
/// (`[self_healing] enabled`). Nothing is claimed while the pools are not registered.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct QueueRepairClaims;

impl RepairClaims for QueueRepairClaims {
    fn claim_of(&self, run_id: &str, cx: &App) -> RepairClaim {
        bongos_pools::queue_claims(cx).map_or(RepairClaim::NoClaim, |claims| {
            repair_claim_of(claims.run_claim(run_id))
        })
    }
}

/// What a run's item claim means for the repair rules.
pub(crate) fn repair_claim_of(claim: bongos_pools::RunItemClaim) -> RepairClaim {
    match claim {
        bongos_pools::RunItemClaim::None => RepairClaim::NoClaim,
        bongos_pools::RunItemClaim::Plain => RepairClaim::Plain,
        bongos_pools::RunItemClaim::Healing => RepairClaim::Repair,
        bongos_pools::RunItemClaim::Unreadable => RepairClaim::Unreadable,
    }
}

/// The [`ExtraRuleSource`] of heal and repair runs.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct HealGuard;

impl ExtraRuleSource for HealGuard {
    fn rules(&self, run: &PolicyRun, node: &str, cx: &App) -> Vec<Rule> {
        if is_heal(run) {
            return heal_rules(run, node);
        }
        repair_rules(run, node, RepairClaimSource::claim_of(&run.id, cx))
    }

    fn forced_mode(&self, run: &PolicyRun, cx: &App) -> Option<Mode> {
        if is_heal(run) {
            return heal_mode(run);
        }
        repair_mode(run, RepairClaimSource::claim_of(&run.id, cx))
    }

    /// Reads the run's claim once for its mode and every node's rules.
    fn of_run(
        &self,
        run: &PolicyRun,
        nodes: &[String],
        cx: &App,
    ) -> (Option<Mode>, Vec<(String, Vec<Rule>)>) {
        if is_heal(run) {
            return (
                heal_mode(run),
                nodes
                    .iter()
                    .map(|node| (node.clone(), heal_rules(run, node)))
                    .collect(),
            );
        }
        let claim = RepairClaimSource::claim_of(&run.id, cx);
        (
            repair_mode(run, claim),
            nodes
                .iter()
                .map(|node| (node.clone(), repair_rules(run, node, claim)))
                .collect(),
        )
    }
}

/// Adds the heal guard to the rules every step's policy reads.
pub(crate) fn register_heal_guard(cx: &mut App) {
    ExtraPolicyRules::register(Rc::new(HealGuard), cx);
    RepairClaimSource::register(Rc::new(QueueRepairClaims), cx);
}

/// Whether the healer started `run`.
pub(crate) fn is_heal(run: &PolicyRun) -> bool {
    run.started_by == Some(StartedBy::Healer)
}

/// The mode a heal run is forced into: `enforce`; no other run is forced.
pub(crate) fn heal_mode(run: &PolicyRun) -> Option<Mode> {
    is_heal(run).then_some(Mode::Enforce)
}

/// The rules the guard adds to node `node` of `run`: the four heal rules on a heal run's `fix`
/// node, none anywhere else.
pub(crate) fn heal_rules(run: &PolicyRun, node: &str) -> Vec<Rule> {
    if !is_heal(run) || node != FIX_NODE {
        return Vec::new();
    }
    let copy = run
        .working_copy
        .as_deref()
        .filter(|copy| copy.is_absolute());
    vec![
        protected_rule(copy, HEALER_PROTECTED, PROTECTED_MESSAGE),
        repo_config_rule(copy),
        outside_rule(copy),
        rule(
            HEALER_NO_SHELL,
            Match {
                tool: Some(bongos_unattended_model::policy::BASH_TOOL.to_string()),
                ..Match::default()
            },
            "the fix step of a heal runs no shell; change files with the edit tools".to_string(),
            GUARD_SOURCE.to_string(),
        ),
    ]
}

/// The mode a repair run (a run the healer did not start, whose claim is a repair or cannot be
/// read) is forced into: `enforce`; no other run is forced here.
pub(crate) fn repair_mode(run: &PolicyRun, claim: RepairClaim) -> Option<Mode> {
    (!is_heal(run) && claim.is_guarded()).then_some(Mode::Enforce)
}

/// The rules the guard adds to node `node` of a run the healer did not start whose claim is
/// `claim`: `repair-protected` and `repair-hosted-declarations` on every node of a repair run
/// (or one whose claim cannot be read), none otherwise. A heal run keeps only [`heal_rules`].
pub(crate) fn repair_rules(run: &PolicyRun, _node: &str, claim: RepairClaim) -> Vec<Rule> {
    if is_heal(run) || !claim.is_guarded() {
        return Vec::new();
    }
    let copy = run
        .working_copy
        .as_deref()
        .filter(|copy| copy.is_absolute());
    vec![
        protected_rule(copy, REPAIR_PROTECTED, REPAIR_PROTECTED_MESSAGE),
        hosted_declarations_rule(copy),
    ]
}

/// `repair-hosted-declarations`: the hosted lanes' settings and generated workflows, and every
/// lane kind's `runner` in the lane table, under each form of the copy.
fn hosted_declarations_rule(copy: Option<&Path>) -> Rule {
    let matcher = match copy {
        Some(copy) => {
            let forms = copy_forms(copy);
            Match {
                edit_paths: anchored(&forms, &hosted_declaration_globs()),
                edit_keys: vec![EditKeys {
                    files: anchored(&forms, &[format!("{DEFINITIONS_DIR}/{LANES_TABLE_FILE}")]),
                    keys: LANE_RUNNER_KEYS.map(str::to_string).to_vec(),
                    why: "runner: a lane kind's runner makes it hosted".to_string(),
                }],
                ..Match::default()
            }
        }
        None => every_edit(),
    };
    rule(
        REPAIR_HOSTED_DECLARATIONS,
        matcher,
        HOSTED_DECLARATIONS_MESSAGE.to_string(),
        GUARD_SOURCE.to_string(),
    )
}

fn rule(id: &str, matcher: Match, message: String, source: String) -> Rule {
    Rule {
        id: id.to_string(),
        matcher,
        action: Action::Refuse,
        message,
        source,
    }
}

/// Every path: the match of a rule that refuses all edits.
fn every_edit() -> Match {
    Match {
        edit_paths: vec!["**".to_string()],
        ..Match::default()
    }
}

/// The working copy as recorded and, when it differs, with its symbolic links resolved, so an
/// edit through either form is matched.
fn copy_forms(copy: &Path) -> Vec<PathBuf> {
    let mut forms = vec![copy.to_path_buf()];
    match std::fs::canonicalize(copy) {
        Ok(canonical) if canonical != copy => forms.push(canonical),
        _ => {}
    }
    forms
}

/// The folders the protected globs are read under: each form of the working copy and its
/// `definitions/`.
fn anchors(copy: &Path) -> Vec<PathBuf> {
    copy_forms(copy)
        .into_iter()
        .flat_map(|form| {
            let definitions = form.join(DEFINITIONS_DIR);
            [form, definitions]
        })
        .collect()
}

fn anchored(anchors: &[PathBuf], globs: &[String]) -> Vec<String> {
    anchors
        .iter()
        .flat_map(|anchor| {
            let base = globset::escape(&anchor.to_string_lossy());
            globs.iter().map(move |glob| format!("{base}/{glob}"))
        })
        .collect()
}

/// The protected section of the working copy: the built-in rules with the copy's own additions.
/// Additions that cannot be read leave the built-in rules, which keep the additions file itself.
fn section(anchors: &[PathBuf]) -> ProtectedSection {
    let additions = anchors
        .iter()
        .find_map(|anchor| std::fs::read_to_string(anchor.join(PROJECT_ADDITIONS_FILE)).ok());
    ProtectedSection::new(additions.as_deref()).unwrap_or_else(|_| baked_in())
}

/// `healer-protected` or `repair-protected` (rule `id` telling the agent `message`): the protected
/// section's files and keys under the working copy.
fn protected_rule(copy: Option<&Path>, id: &str, message: &str) -> Rule {
    let rule_id = id;
    let Some(copy) = copy else {
        return rule(
            rule_id,
            every_edit(),
            message.to_string(),
            format!("{GUARD_SOURCE}: the protected section (no working copy is known)"),
        );
    };
    let anchors = anchors(copy);
    let section = section(&anchors);
    let mut matcher = Match::default();
    let mut ids = Vec::new();
    for protected in &section.rules {
        match protected {
            ProtectedRule::Paths { id, globs, .. } => {
                matcher.edit_paths.extend(anchored(&anchors, globs));
                ids.push(id.clone());
            }
            ProtectedRule::Keys {
                id,
                file_globs,
                key_paths,
                why,
            } => {
                matcher.edit_keys.push(EditKeys {
                    files: anchored(&anchors, file_globs),
                    keys: key_paths.clone(),
                    why: format!("{id}: {why}"),
                });
                ids.push(id.clone());
            }
            ProtectedRule::GateReach { .. } => {}
        }
    }
    rule(
        rule_id,
        matcher,
        message.to_string(),
        format!("{GUARD_SOURCE}: the protected section ({})", ids.join(", ")),
    )
}

/// The paths under the working copy `healer-repo-config` refuses: the repository's own folder
/// (or a gitdir pointer file) at any depth, and the tool configuration folder.
pub(crate) const REPO_CONFIG_GLOBS: [&str; 6] = [
    ".git",
    ".git/**",
    "**/.git",
    "**/.git/**",
    ".claude",
    ".claude/**",
];

/// `healer-repo-config`: an edit of the copy's repository data or tool configuration, under each
/// form of the copy.
fn repo_config_rule(copy: Option<&Path>) -> Rule {
    let matcher = match copy {
        Some(copy) => Match {
            edit_paths: anchored(&copy_forms(copy), &REPO_CONFIG_GLOBS.map(str::to_string)),
            ..Match::default()
        },
        None => every_edit(),
    };
    rule(
        HEALER_REPO_CONFIG,
        matcher,
        REPO_CONFIG_MESSAGE.to_string(),
        GUARD_SOURCE.to_string(),
    )
}

/// `healer-outside-copy`: any edit outside the working copy.
fn outside_rule(copy: Option<&Path>) -> Rule {
    match copy {
        Some(copy) => rule(
            HEALER_OUTSIDE_COPY,
            Match {
                edit_outside: copy_forms(copy)
                    .iter()
                    .map(|form| form.to_string_lossy().into_owned())
                    .collect(),
                ..Match::default()
            },
            format!(
                "a heal edits only inside its working copy {}",
                copy.display()
            ),
            GUARD_SOURCE.to_string(),
        ),
        None => rule(
            HEALER_OUTSIDE_COPY,
            every_edit(),
            "a heal edits only inside its working copy, which is not known yet".to_string(),
            GUARD_SOURCE.to_string(),
        ),
    }
}
