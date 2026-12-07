//! The tool-call guard of heal runs: the `fix` step of a run the healer started gets three rules
//! added to its tool-call policy, and the run's policy is forced to `enforce`.
//!
//! - `healer-protected` refuses an edit of the protected section
//!   ([`bongos_supervision_model::protected`]): its whole files as `edit_paths`, its TOML keys as
//!   `edit_keys`, each anchored at the heal's working copy and at its `definitions/` folder.
//! - `healer-outside-copy` refuses an edit of any path outside the working copy.
//! - `healer-no-shell` refuses the Bash tool.
//!
//! The protected section's gate-reach rule (a route edit that skips a gate or the merge node)
//! is a whole-graph check that no single key names; it stays with the landing checks.
//!
//! A heal run whose working copy is not known yet gets rules that refuse every edit (fail
//! closed).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_supervision_model::protected::{
    PROJECT_ADDITIONS_FILE, ProtectedRule, ProtectedSection, baked_in,
};
use bongos_unattended_model::edit_match::EditKeys;
use bongos_unattended_model::policy::{Action, Match, Mode, Rule};
use bongos_workflow::tool_policy::{ExtraPolicyRules, ExtraRuleSource, PolicyRun};
use bongos_workflow_model::record::StartedBy;
use gpui::App;

/// The node of a heal run that edits.
pub const FIX_NODE: &str = "fix";
/// The rule that refuses an edit of the protected section.
pub const HEALER_PROTECTED: &str = "healer-protected";
/// The rule that refuses an edit outside the heal's working copy.
pub const HEALER_OUTSIDE_COPY: &str = "healer-outside-copy";
/// The rule that refuses the shell on the fix node.
pub const HEALER_NO_SHELL: &str = "healer-no-shell";
/// What `healer-protected` tells the agent.
pub const PROTECTED_MESSAGE: &str = "caps are in the protected section; file a proposal instead";
/// The source the guard's rules are shown with.
pub const GUARD_SOURCE: &str = "supervision";

/// The [`ExtraRuleSource`] of heal runs.
#[derive(Debug, Clone, Copy, Default)]
pub struct HealGuard;

impl ExtraRuleSource for HealGuard {
    fn rules(&self, run: &PolicyRun, node: &str, _cx: &App) -> Vec<Rule> {
        heal_rules(run, node)
    }

    fn forced_mode(&self, run: &PolicyRun, _cx: &App) -> Option<Mode> {
        heal_mode(run)
    }
}

/// Adds the heal guard to the rules every step's policy reads.
pub fn register_heal_guard(cx: &mut App) {
    ExtraPolicyRules::register(Rc::new(HealGuard), cx);
}

/// Whether the healer started `run`.
pub fn is_heal(run: &PolicyRun) -> bool {
    run.started_by == Some(StartedBy::Healer)
}

/// The mode a heal run is forced into: `enforce`; no other run is forced.
pub fn heal_mode(run: &PolicyRun) -> Option<Mode> {
    is_heal(run).then_some(Mode::Enforce)
}

/// The rules the guard adds to node `node` of `run`: the three heal rules on a heal run's `fix`
/// node, none anywhere else.
pub fn heal_rules(run: &PolicyRun, node: &str) -> Vec<Rule> {
    if !is_heal(run) || node != FIX_NODE {
        return Vec::new();
    }
    let copy = run
        .working_copy
        .as_deref()
        .filter(|copy| copy.is_absolute());
    vec![
        protected_rule(copy),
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

/// The folders the protected globs are read under: the working copy and its `definitions/`.
fn anchors(copy: &Path) -> Vec<PathBuf> {
    vec![copy.to_path_buf(), copy.join(DEFINITIONS_DIR)]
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

/// `healer-protected`: the protected section's files and keys under the working copy.
fn protected_rule(copy: Option<&Path>) -> Rule {
    let Some(copy) = copy else {
        return rule(
            HEALER_PROTECTED,
            every_edit(),
            PROTECTED_MESSAGE.to_string(),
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
        HEALER_PROTECTED,
        matcher,
        PROTECTED_MESSAGE.to_string(),
        format!("{GUARD_SOURCE}: the protected section ({})", ids.join(", ")),
    )
}

/// `healer-outside-copy`: any edit outside the working copy.
fn outside_rule(copy: Option<&Path>) -> Rule {
    match copy {
        Some(copy) => rule(
            HEALER_OUTSIDE_COPY,
            Match {
                edit_outside: vec![copy.to_string_lossy().into_owned()],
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
