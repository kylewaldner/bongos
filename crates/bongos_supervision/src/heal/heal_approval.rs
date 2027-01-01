//! The approval hooks of heals' changes.
//!
//! Each looks the change up by its id in the heal coordinator's rows ([`crate::heal::heal_rows`]),
//! never in the author's claims:
//!
//! - `healer-protected` judges every change: a healer's change that touches the protected
//!   section waits for a person, whatever else approves it.
//! - `healer-review` (the `independent-review` rule) approves a heal's fix only when the heal's
//!   review said ship, in a session that is none of the heal's fix sessions, over exactly the
//!   files the change has now.
//! - `healer-notes` (the `independent-review` rule) approves a heal's change of its notes file
//!   alone.
//!
//! A proposal gets no approval from any of them, so it waits for a person. While supervision is
//! off every hook has no opinion.

use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_project_repo::{
    ApprovalHook, ApprovalHooks, ApprovalInput, ApprovalOpinion, AutomaticRule,
};
use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_supervision_model::FileSet;
use bongos_supervision_model::protected::{self, ProtectedSection, violations};
use gpui::App;

use crate::heal::heal_rows::{
    HealChangeKind, ProjectStateRows, SHIP, change_digest, has_symlink, safe_relative,
};

/// The name of the hook that holds a healer's protected change for a person.
pub(crate) const HEALER_PROTECTED_HOOK: &str = "healer-protected";
/// The name of the hook that approves a heal's reviewed fix.
pub(crate) const HEALER_REVIEW_HOOK: &str = "healer-review";
/// The name of the hook that approves a heal's notes change.
pub(crate) const HEALER_NOTES_HOOK: &str = "healer-notes";

/// Whether supervision is on, shared by the landing check and hooks and kept current by the
/// settings observer.
#[derive(Clone, Default)]
pub struct Switch(Arc<AtomicBool>);

impl Switch {
    pub fn new(on: bool) -> Self {
        Self(Arc::new(AtomicBool::new(on)))
    }

    pub fn set(&self, on: bool) {
        self.0.store(on, Ordering::SeqCst);
    }

    pub fn on(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// Registers the three hooks over `rows`, judging while `switch` is on.
pub(crate) fn register_heal_hooks(switch: &Switch, rows: Arc<ProjectStateRows>, cx: &mut App) {
    for hook in heal_hooks(switch, rows) {
        ApprovalHooks::register(hook, cx);
    }
}

/// The three hooks over `rows`, judging while `switch` is on.
pub(crate) fn heal_hooks(
    switch: &Switch,
    rows: Arc<ProjectStateRows>,
) -> Vec<Arc<dyn ApprovalHook>> {
    vec![
        Arc::new(HealerProtected {
            switch: switch.clone(),
        }),
        Arc::new(HealerReview {
            switch: switch.clone(),
            rows: rows.clone(),
        }),
        Arc::new(HealerNotes {
            switch: switch.clone(),
            rows,
        }),
    ]
}

/// Reads the files at `paths` (relative to `definitions/`) under the checkout `root`; a path
/// with no file is left out. Non-UTF-8 bytes are replaced, so a changed binary still differs.
pub(crate) fn read_files<'a>(root: &Path, paths: impl IntoIterator<Item = &'a str>) -> FileSet {
    let definitions = root.join(DEFINITIONS_DIR);
    let mut set = FileSet::new(Vec::<(String, String)>::new());
    for path in paths {
        if !safe_relative(path) || has_symlink(root, path) {
            continue;
        }
        if let Ok(bytes) = std::fs::read(definitions.join(path)) {
            set.insert(path, String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    set
}

/// `healer-protected`: a change by the healer that touches the protected section (the built-in
/// one with master's `supervision/protected.toml` additions) waits for a person.
pub(crate) struct HealerProtected {
    switch: Switch,
}

impl ApprovalHook for HealerProtected {
    fn name(&self) -> &str {
        HEALER_PROTECTED_HOOK
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        if !self.switch.on() || input.meta.author.kind() != AuthorKind::Healer {
            return ApprovalOpinion::NoOpinion;
        }
        protected_section_opinion(input)
    }
}

/// `NeedsPerson` naming what a change touches of the protected section (the built-in one with
/// master's `supervision/protected.toml` additions), or a symlink on a changed path; no opinion
/// for a change that touches none of it.
pub(crate) fn protected_section_opinion(input: &ApprovalInput) -> ApprovalOpinion {
    let additions = std::fs::read_to_string(
        input
            .master_root
            .join(DEFINITIONS_DIR)
            .join(protected::PROJECT_ADDITIONS_FILE),
    )
    .ok();
    let section = match ProtectedSection::new(additions.as_deref()) {
        Ok(section) => section,
        Err(error) => {
            return ApprovalOpinion::NeedsPerson(format!(
                "the protected section cannot be read: {error}"
            ));
        }
    };
    let paths: BTreeSet<&str> = input
        .summary
        .files
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    let master = read_files(input.master_root, paths.iter().copied());
    let change = read_files(input.change_root, paths.iter().copied());
    let found = violations(&master, &change, &section);
    let mut shown: Vec<String> = paths
        .iter()
        .filter(|path| has_symlink(input.change_root, path))
        .map(|path| format!("contains a symlink on a changed path: {path}"))
        .collect();
    shown.extend(found.iter().map(|violation| {
        let mut text = format!(
            "touches the protected section: {}: {}",
            violation.rule, violation.path
        );
        if let Some(key) = &violation.key {
            text.push_str(": ");
            text.push_str(key);
        }
        text
    }));
    if shown.is_empty() {
        return ApprovalOpinion::NoOpinion;
    }
    ApprovalOpinion::NeedsPerson(shown.join("; "))
}

/// `healer-review`: a heal's fix is approved when its review row says ship, the review ran in a
/// session none of the heal's fix tries ran in, and the change's files are the ones reviewed.
pub(crate) struct HealerReview {
    switch: Switch,
    rows: Arc<ProjectStateRows>,
}

impl ApprovalHook for HealerReview {
    fn name(&self) -> &str {
        HEALER_REVIEW_HOOK
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::IndependentReview)
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        if !self.switch.on() || input.meta.author.kind() != AuthorKind::Healer {
            return ApprovalOpinion::NoOpinion;
        }
        let Some(change) = self.rows.change(input.project_id, input.change_id) else {
            return ApprovalOpinion::NoOpinion;
        };
        if change.kind != HealChangeKind::Fix {
            return ApprovalOpinion::NoOpinion;
        }
        let Some(review) = self.rows.review(input.project_id, input.change_id) else {
            return ApprovalOpinion::NoOpinion;
        };
        let reviewer = review.reviewer_session.trim();
        let independent = !reviewer.is_empty()
            && !review
                .fix_sessions
                .iter()
                .any(|session| session.trim() == reviewer);
        if review.heal_id != change.heal_id || review.verdict != SHIP || !independent {
            return ApprovalOpinion::NoOpinion;
        }
        if input
            .summary
            .files
            .iter()
            .any(|(path, _)| has_symlink(input.change_root, path))
        {
            return ApprovalOpinion::NoOpinion;
        }
        if change_digest(input.change_root, &input.summary.files) != review.reviewed_digest {
            return ApprovalOpinion::NoOpinion;
        }
        ApprovalOpinion::Approve(format!(
            "independent review said ship (heal {}, review round {})",
            change.heal_id, review.round
        ))
    }
}

/// `healer-notes`: a heal's notes change is approved when it changes the heal's notes file and
/// nothing else.
pub(crate) struct HealerNotes {
    switch: Switch,
    rows: Arc<ProjectStateRows>,
}

impl ApprovalHook for HealerNotes {
    fn name(&self) -> &str {
        HEALER_NOTES_HOOK
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::IndependentReview)
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        if !self.switch.on() || input.meta.author.kind() != AuthorKind::Healer {
            return ApprovalOpinion::NoOpinion;
        }
        let Some(change) = self.rows.change(input.project_id, input.change_id) else {
            return ApprovalOpinion::NoOpinion;
        };
        let files = &input.summary.files;
        let only_notes =
            !files.is_empty() && files.iter().all(|(path, _)| *path == change.notes_path);
        if change.kind != HealChangeKind::Notes || !only_notes {
            return ApprovalOpinion::NoOpinion;
        }
        ApprovalOpinion::Approve(format!("notes-only change of heal {}", change.heal_id))
    }
}
