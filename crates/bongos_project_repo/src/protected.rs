//! The `protected-changes` check: the tables of `project.toml` only a person may change. The
//! `[authority]` table changes only by a person's handoff (the handoff number up by one, named by
//! the change's `Bongos-Handoff` trailer); while project authority is on, the `[release]` table
//! of a project under the `github` authority changes only by a person. Nothing else is
//! protected here. Pure over the two project files; it writes nothing.

use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::authority::{
    AuthorityChange, AuthorityRecord, GITHUB, classify_authority_change,
};
use bongos_project_repo_model::checks::CheckOutcome;
use toml::{Table, Value};

const AUTHORITY_TABLE: &str = "authority";
const RELEASE_TABLE: &str = "release";

/// What the check reads.
pub(crate) struct ProtectedInput<'a> {
    /// The text of master's `project.toml`, `None` when master has none.
    pub(crate) master_project: Option<&'a str>,
    /// The text of the change's `project.toml`, `None` when the change has none.
    pub(crate) new_project: Option<&'a str>,
    /// Who the change is by, as far as the landing trusts it.
    pub(crate) author: AuthorKind,
    /// The handoff the change's `Bongos-Handoff` trailer names.
    pub(crate) trailer: Option<u64>,
    /// Whether project authority is on; the `[release]` rule exists only then.
    pub(crate) authority_enabled: bool,
}

/// The kind the check judges a change by: the author of the change when that is a job (an
/// agent, a workflow, the healer, nobody named), otherwise the one asking for the landing. A
/// person landing a job's change does not make it a person's change.
pub(crate) fn judged_kind(change_author: Option<AuthorKind>, lander: AuthorKind) -> AuthorKind {
    match change_author {
        Some(
            kind @ (AuthorKind::Agent
            | AuthorKind::Workflow
            | AuthorKind::Healer
            | AuthorKind::Unattributed),
        ) => kind,
        _ => lander,
    }
}

/// The `protected-changes` verdict on a change.
pub(crate) fn protected_changes(input: &ProtectedInput) -> CheckOutcome {
    let (old, new) = match (
        parse_root(input.master_project),
        parse_root(input.new_project),
    ) {
        (Ok(old), Ok(new)) => (old, new),
        _ => {
            return CheckOutcome::no_verdict(
                "the project file does not parse (see the schema check)",
            );
        }
    };
    let mut refusals = Vec::new();

    let old_authority = authority_of(&old);
    if old.get(AUTHORITY_TABLE) != new.get(AUTHORITY_TABLE) {
        match (old_authority.as_ref(), authority_of(&new).as_ref()) {
            (Ok(old_record), Ok(new_record)) => {
                if let AuthorityChange::Refused(reason) =
                    classify_authority_change(old_record, new_record, input.author, input.trailer)
                {
                    refusals.push(format!("[{AUTHORITY_TABLE}]: {reason}"));
                }
            }
            (Err(error), _) | (_, Err(error)) => {
                refusals.push(format!("[{AUTHORITY_TABLE}]: {error}"));
            }
        }
    }

    let under_github = old_authority
        .as_ref()
        .is_ok_and(|record| record.system == GITHUB);
    if input.authority_enabled
        && under_github
        && input.author != AuthorKind::Person
        && old.get(RELEASE_TABLE) != new.get(RELEASE_TABLE)
    {
        refusals.push(format!(
            "[{RELEASE_TABLE}]: under the {GITHUB} authority only a person can change the release settings"
        ));
    }

    CheckOutcome::from_refusals(refusals)
}

fn parse_root(text: Option<&str>) -> Result<Table, toml::de::Error> {
    text.unwrap_or_default().parse()
}

fn authority_of(root: &Table) -> Result<AuthorityRecord, String> {
    match root.get(AUTHORITY_TABLE) {
        None => Ok(AuthorityRecord::default()),
        Some(Value::Table(table)) => {
            AuthorityRecord::from_table(table).map_err(|error| error.to_string())
        }
        Some(_) => Err(format!("the key `{AUTHORITY_TABLE}` must be a table")),
    }
}
