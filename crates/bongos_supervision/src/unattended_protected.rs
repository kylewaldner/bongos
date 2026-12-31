//! `unattended-protected`: while master's unattended-approvals setting is on, a change by any
//! author that touches the protected section waits for a person, so no job's change to it lands
//! unattended. It implements no rule, so its `NeedsPerson` holds the change for a person's
//! approval alone. It is asked only while approvals are given elsewhere; with the setting off it
//! has no opinion.

use std::sync::Arc;

use bongos_project_repo::{ApprovalHook, ApprovalHooks, ApprovalInput, ApprovalOpinion};
use bongos_project_repo_model::hosted_approvals::unattended_approvals;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, GITHUB_DIR};
use gpui::App;

use crate::heal::heal_approval::protected_section_opinion;

/// The name of the hook that keeps protected-section changes person-only under unattended
/// approvals.
pub const UNATTENDED_PROTECTED_HOOK: &str = "unattended-protected";

/// The settings file under `definitions/github/` that holds `[approvals] unattended`.
const HOSTED_SETTINGS_FILE: &str = "github.toml";

/// Registers [`UnattendedProtected`].
pub fn register_unattended_protected(cx: &mut App) {
    ApprovalHooks::register(Arc::new(UnattendedProtected), cx);
}

/// The `unattended-protected` hook.
pub struct UnattendedProtected;

impl ApprovalHook for UnattendedProtected {
    fn name(&self) -> &str {
        UNATTENDED_PROTECTED_HOOK
    }

    fn deferred_only(&self) -> bool {
        true
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        // The setting is master's, never the change's; a file that cannot be read leaves it off.
        let text = std::fs::read_to_string(
            input
                .master_root
                .join(DEFINITIONS_DIR)
                .join(GITHUB_DIR)
                .join(HOSTED_SETTINGS_FILE),
        )
        .ok();
        if !unattended_approvals(text.as_deref()).on {
            return ApprovalOpinion::NoOpinion;
        }
        protected_section_opinion(input)
    }
}
