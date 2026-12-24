//! The actions the generated workflows use, each pinned to a full 40-hex commit SHA, never a tag.
//!
//! The workflows are checkout-free: they clone the project repository with the headless binary as
//! git's credential helper, so the only actions are the two halves of the cache action, and only
//! when the plan has a cache. [`pinned_actions`] gives the ones a plan uses, for the requirements
//! list to show.

use crate::plan::HostedPlan;

/// An action and the commit it is pinned to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinnedAction {
    /// `owner/name` or `owner/name/path`.
    pub action: &'static str,
    /// The full commit SHA of the action's repository.
    pub sha: &'static str,
    /// The release that commit is, for a person.
    pub release: &'static str,
    pub purpose: &'static str,
}

impl PinnedAction {
    /// The value of `uses:`.
    pub fn uses(&self) -> String {
        format!("{}@{}", self.action, self.sha)
    }
}

/// The commit of `actions/cache` both cache actions are pinned to (release v4.2.3).
pub const CACHE_SHA: &str = "5a3ec84eff668545956fd18022155c47e93e2684";

/// Restores a cache before the job.
pub const CACHE_RESTORE: PinnedAction = PinnedAction {
    action: "actions/cache/restore",
    sha: CACHE_SHA,
    release: "v4.2.3",
    purpose: "restores a profile's cache before the job",
};

/// Saves a cache after the job, for the kinds that save it.
pub const CACHE_SAVE: PinnedAction = PinnedAction {
    action: "actions/cache/save",
    sha: CACHE_SHA,
    release: "v4.2.3",
    purpose: "saves a profile's cache after the job",
};

/// Every action a generated workflow may use.
pub const ALL: &[PinnedAction] = &[CACHE_RESTORE, CACHE_SAVE];

/// The actions the workflows of `plan` use: the cache actions when it has a cache (the save half
/// only when some kind saves one or a warm run does), else none.
pub fn pinned_actions(plan: &HostedPlan) -> Vec<PinnedAction> {
    let mut out = Vec::new();
    if !plan.caches.is_empty() {
        out.push(CACHE_RESTORE);
    }
    if !plan.warm.is_empty() || plan.caches.iter().any(|cache| !cache.saved_by.is_empty()) {
        out.push(CACHE_SAVE);
    }
    out
}

/// Whether `uses` (the value of a `uses:` key) is an action pinned to a 40-hex commit:
/// `owner/name@<sha>` or `owner/name/path@<sha>`.
pub fn is_pinned(uses: &str) -> bool {
    let Some((action, sha)) = uses.split_once('@') else {
        return false;
    };
    let segments: Vec<&str> = action.split('/').collect();
    let names_ok = segments.len() >= 2
        && segments.iter().all(|segment| {
            !segment.is_empty()
                && segment
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        });
    names_ok
        && sha.len() == 40
        && sha
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plan::fixtures::{host_is_project, private_with_host};

    #[test]
    fn actions_every_constant_is_pinned() {
        for action in ALL {
            assert!(is_pinned(&action.uses()), "{action:?}");
        }
    }

    #[test]
    fn actions_is_pinned_refuses_tags_branches_and_short_shas() {
        assert!(!is_pinned("actions/cache@v4"));
        assert!(!is_pinned("actions/cache@main"));
        assert!(!is_pinned("actions/cache@5a3ec84"));
        assert!(!is_pinned("actions/cache"));
        assert!(!is_pinned("cache@5a3ec84eff668545956fd18022155c47e93e2684"));
        assert!(!is_pinned(
            "actions/cache@5A3EC84EFF668545956FD18022155C47E93E2684"
        ));
        assert!(is_pinned(
            "actions/cache@5a3ec84eff668545956fd18022155c47e93e2684"
        ));
    }

    #[test]
    fn actions_a_plan_uses_the_cache_halves_it_needs() {
        let plan = host_is_project().build().unwrap();
        assert_eq!(pinned_actions(&plan), [CACHE_RESTORE, CACHE_SAVE]);
        // The private fixture's only cache is never saved.
        let plan = private_with_host().build().unwrap();
        assert_eq!(pinned_actions(&plan), [CACHE_RESTORE]);
        assert!(pinned_actions(&HostedPlan::default()).is_empty());
    }
}
