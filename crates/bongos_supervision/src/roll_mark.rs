//! Who may mark a change safe to run beside the old version, as pure decisions: the person's own
//! open working copy (the mark goes into the landing's metadata) and a landed change no lane has
//! taken yet (a person mark row `roll/mark/<seq>` the classifier reads beside the trailer). The
//! mark is set by the change's author, as the project repository recorded the author, never by a
//! commit trailer.

use bongos_project_repo_model::{CompatibilityMark, author_kind_word};
use bongos_supervision_model::compat::{Mark, kind_of};
use bongos_supervision_model::roll::{ChangeRow, MarkRow, SetBy};
use bongos_supervision_model::snapshot::Timestamp;
use bongos_work_model::AuthorKind;

use crate::compatibility_mark::never_safe_message;

/// The author of a change as the project repository recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedAuthor {
    pub kind: AuthorKind,
    pub name: String,
}

impl RecordedAuthor {
    // A row read back from storage is always PersonClaimed, so it is accepted here. The caller
    // only compares it to a person name the host already attested (may_attest_person).
    fn is_person(&self, person: &str) -> bool {
        matches!(self.kind, AuthorKind::Person | AuthorKind::PersonClaimed)
            && !person.trim().is_empty()
            && self.name == person
    }
}

/// What the commands say when the reason is missing.
pub const REASON_NEEDED: &str = "say why the change is safe to run beside the old version";

/// What a mark of a change someone else wrote says.
pub fn not_the_author(author: Option<&RecordedAuthor>) -> String {
    let who = match author {
        Some(author) => format!("{} {}", author_kind_word(author.kind), author.name),
        None => "nobody".to_string(),
    };
    format!(
        "this change was written by {who}; its author sets the mark. It needs every lane \
         stopped, or land a revert"
    )
}

/// The mark `roll: mark safe` puts on the person's open working copy when it lands, or why not:
/// the working copy must be open and written by `person`.
pub fn decide_open_mark(
    author: &RecordedAuthor,
    open: bool,
    person: &str,
    reason: &str,
) -> Result<CompatibilityMark, String> {
    if reason.trim().is_empty() {
        return Err(REASON_NEEDED.to_string());
    }
    if !open || !author.is_person(person) {
        return Err(format!(
            "this working copy is not yours (written by {} {}); its author sets the mark",
            author_kind_word(author.kind),
            author.name
        ));
    }
    Ok(CompatibilityMark {
        safe: true,
        reason: reason.trim().to_string(),
    })
}

/// The mark row `roll: mark safe` records on the landed change `change`, or why not. `taken_by`
/// are the lanes whose job commit is at or after the change, `existing` the person mark row it
/// has.
pub fn decide_landed_mark(
    change: &ChangeRow,
    existing: Option<&MarkRow>,
    taken_by: &[String],
    author: Option<&RecordedAuthor>,
    person: &str,
    reason: &str,
    now: Timestamp,
) -> Result<MarkRow, String> {
    if reason.trim().is_empty() {
        return Err(REASON_NEEDED.to_string());
    }
    if existing.is_some() || change.mark != Mark::None {
        return Err(format!(
            "change {} is marked already ({:?})",
            change.seq, change.mark
        ));
    }
    if !taken_by.is_empty() {
        return Err(format!(
            "change {} is taken by {} already; a mark cannot change what a lane runs",
            change.seq,
            taken_by.join(", ")
        ));
    }
    if !author.is_some_and(|author| author.is_person(person)) {
        return Err(not_the_author(author));
    }
    if let (_, Some(never_safe)) = kind_of(&change.files, Mark::Safe) {
        return Err(never_safe_message(&never_safe));
    }
    if matches!(
        change.kind,
        bongos_supervision_model::compat::Kind::Outside
            | bongos_supervision_model::compat::Kind::Live
    ) {
        return Err(format!("change {} rolls without a mark", change.seq));
    }
    Ok(MarkRow {
        mark: Mark::Safe,
        reason: reason.trim().to_string(),
        by: SetBy {
            kind: "person".to_string(),
            name: person.to_string(),
        },
        at: now,
    })
}
