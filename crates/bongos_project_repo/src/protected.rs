//! The `protected-changes` check: the tables of `project.toml` only a person may change. The
//! `[authority]` table changes only by a person's handoff (the handoff number up by one, named by
//! the change's `Bongos-Handoff` trailer); while project authority is on, the `[release]` table
//! of a project under the `github` authority changes only by a person. Nothing else is
//! protected here. Pure over the two project files; it writes nothing.
//!
//! The `hosted-protected` check: the declarations of GitHub-hosted lanes only a person may
//! change (`definitions/github/**`, the code repositories, gates and token grants of
//! `project.toml`, the lane table's `runner` keys, `.github/workflows/bongos-*.yml`, and the
//! files of a profile with runner labels while the project declares hosted lanes). Pure over
//! both trees; it reads no setting and writes nothing.

use std::collections::{BTreeMap, BTreeSet};

use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::authority::{
    AuthorityChange, AuthorityRecord, GITHUB, classify_authority_change,
};
use bongos_project_repo_model::checks::CheckOutcome;
use bongos_project_repo_model::layout::{
    self, GITHUB_DIR, LANES_TABLE_FILE, PROFILES_DIR, PROJECT_FILE,
};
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

/// One tree as the `hosted-protected` check reads it.
#[derive(Clone, Debug, Default)]
pub(crate) struct HostedTree<'a> {
    /// Every entry of the tree, from the repository root, with what identifies it: its mode, its
    /// kind (`blob`, or `commit` for a submodule) and its object id. Two trees hold the same
    /// entry when the path and all three match, so a mode-only change or a submodule at a
    /// protected path is a change.
    pub(crate) files: BTreeMap<&'a str, (&'a str, &'a str, &'a str)>,
    /// The texts of the files the check parses, from the repository root:
    /// `definitions/project.toml`, `definitions/lanes/lanes.toml` and every
    /// `definitions/profiles/<name>/profile.toml`.
    pub(crate) texts: BTreeMap<&'a str, &'a str>,
}

/// What the `hosted-protected` check reads: both trees and the judged author. It takes no
/// setting; what it refuses never depends on the machine that lands the change.
pub(crate) struct HostedProtectedInput<'a> {
    pub(crate) master: HostedTree<'a>,
    pub(crate) new: HostedTree<'a>,
    /// The kind the change is judged by ([`judged_kind`]).
    pub(crate) author: AuthorKind,
}

/// What stands for the text of a file that is not valid UTF-8: it parses as nothing, so a check
/// that parses the file reports a parse error instead of treating the file as missing.
pub(crate) const NOT_UTF8: &str = "\0 not valid UTF-8";

/// Whether `path` (from the repository root) is one of the texts [`HostedTree::texts`] holds.
pub(crate) fn is_hosted_text(path: &str) -> bool {
    let Some(relative) = path.strip_prefix(DEFINITIONS_PREFIX) else {
        return false;
    };
    if relative == PROJECT_FILE || relative == LANES_TABLE_FILE {
        return true;
    }
    profile_of(path).is_some_and(|(_, file)| file == layout::PROFILE_FILE)
}

const DEFINITIONS_PREFIX: &str = "definitions/";
const CODE_REPOSITORY_TABLE: &str = "code_repository";
const GATES_ARRAY: &str = "gates";
const TOKEN_GRANTS_ARRAY: &str = "token_grants";
const APPROVAL: &str = "only a person can change it; the owner's own commit is the approval";

/// The refusal of a change to the one file `path` (from the repository root) judged as `author`,
/// by the `hosted-protected` rule; `None` when the author may make it. A window command asks it
/// before writing a hosted setting.
pub fn hosted_settings_refusal(author: AuthorKind, path: &str) -> Option<String> {
    let mut new = HostedTree::default();
    new.files.insert(path, ("100644", "blob", "changed"));
    let input = HostedProtectedInput {
        master: HostedTree::default(),
        new,
        author,
    };
    match hosted_protected(&input) {
        CheckOutcome::Pass => None,
        CheckOutcome::Fail { message, .. } => Some(message),
        CheckOutcome::NoVerdict { reason, .. } => Some(reason),
    }
}

/// The `hosted-protected` verdict: a change judged as anything but a person is refused when it
/// changes `definitions/github/**`, a `[code_repository.<name>]` table, `[[gates]]` or
/// `[[token_grants]]` of `project.toml`, a `runner` key of the lane table, a `.github/workflows/bongos-*.yml` file,
/// or (only while either tree declares hosted lanes) any file of a profile with runner labels
/// before or after the change. Each refusal names the path.
pub(crate) fn hosted_protected(input: &HostedProtectedInput) -> CheckOutcome {
    if input.author == AuthorKind::Person {
        return CheckOutcome::Pass;
    }
    let (master, new) = (&input.master, &input.new);
    let changed: Vec<&str> = master
        .files
        .keys()
        .chain(new.files.keys())
        .copied()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|path| master.files.get(path) != new.files.get(path))
        .collect();
    let by = author_word(input.author);
    let mut refusals = Vec::new();
    let mut refuse = |path: &str, what: &str| {
        refusals.push(format!("{path}: {by} cannot change {what}; {APPROVAL}"));
    };

    let github_prefix = format!("{DEFINITIONS_PREFIX}{GITHUB_DIR}/");
    for path in &changed {
        if path.starts_with(&github_prefix) {
            refuse(path, "the GitHub-hosted settings");
        } else if layout::is_hosted_workflow_file(path) {
            refuse(path, "a hosted workflow");
        }
    }

    let project_path = format!("{DEFINITIONS_PREFIX}{PROJECT_FILE}");
    if changed.contains(&project_path.as_str()) {
        match (
            parse_root(master.texts.get(project_path.as_str()).copied()),
            parse_root(new.texts.get(project_path.as_str()).copied()),
        ) {
            (Ok(old), Ok(now)) => {
                for name in changed_code_repositories(&old, &now) {
                    refuse(
                        &format!("{project_path} [{CODE_REPOSITORY_TABLE}.{name}]"),
                        "a code repository",
                    );
                }
                if old.get(GATES_ARRAY) != now.get(GATES_ARRAY) {
                    refuse(&format!("{project_path} [[{GATES_ARRAY}]]"), "the gates");
                }
                if old.get(TOKEN_GRANTS_ARRAY) != now.get(TOKEN_GRANTS_ARRAY) {
                    refuse(
                        &format!("{project_path} [[{TOKEN_GRANTS_ARRAY}]]"),
                        "the token grants",
                    );
                }
            }
            _ => refuse(
                &project_path,
                "a project file that does not parse (its code repositories, gates and token grants are protected)",
            ),
        }
    }

    let lanes_path = format!("{DEFINITIONS_PREFIX}{LANES_TABLE_FILE}");
    let master_runners = runners_of(master.texts.get(lanes_path.as_str()).copied());
    let new_runners = runners_of(new.texts.get(lanes_path.as_str()).copied());
    if changed.contains(&lanes_path.as_str()) {
        match (&master_runners, &new_runners) {
            (Ok(old), Ok(now)) => {
                let kinds: BTreeSet<&String> = old.keys().chain(now.keys()).collect();
                for kind in kinds {
                    if old.get(kind) != now.get(kind) {
                        refuse(
                            &format!("{lanes_path} kind {kind} runner"),
                            "a lane kind's runner",
                        );
                    }
                }
            }
            _ => refuse(
                &lanes_path,
                "a lane table that does not parse (its runner keys are protected)",
            ),
        }
    }

    let declares_hosted = |tree: &HostedTree, runners: &Result<BTreeMap<String, Value>, ()>| {
        tree.files
            .keys()
            .any(|path| path.starts_with(&github_prefix))
            || runners.as_ref().is_ok_and(|runners| !runners.is_empty())
    };
    if declares_hosted(master, &master_runners) || declares_hosted(new, &new_runners) {
        let profiles: BTreeSet<&str> = changed
            .iter()
            .filter_map(|path| profile_of(path).map(|(name, _)| name))
            .collect();
        for name in profiles {
            let file = format!(
                "{DEFINITIONS_PREFIX}{PROFILES_DIR}/{name}/{}",
                layout::PROFILE_FILE
            );
            let labelled = [master, new].into_iter().map(|tree| {
                tree.texts
                    .get(file.as_str())
                    .map_or(Ok(false), |text| has_runner_labels(text))
            });
            let labelled: Result<Vec<bool>, ()> = labelled.collect();
            let what = match labelled {
                Ok(labelled) if !labelled.contains(&true) => continue,
                Ok(_) => "a profile with runner labels",
                Err(()) => {
                    "a profile whose profile.toml does not parse (its runner labels are protected)"
                }
            };
            for path in changed
                .iter()
                .filter(|path| profile_of(path).is_some_and(|(of, _)| of == name))
            {
                refuse(path, what);
            }
        }
    }

    CheckOutcome::from_refusals(refusals)
}

/// The profile name and the rest of the path of a file under `definitions/profiles/<name>/`.
fn profile_of(path: &str) -> Option<(&str, &str)> {
    let relative = path
        .strip_prefix(DEFINITIONS_PREFIX)?
        .strip_prefix(PROFILES_DIR)?
        .strip_prefix('/')?;
    relative.split_once('/')
}

fn author_word(kind: AuthorKind) -> &'static str {
    match kind {
        AuthorKind::Person => "a person",
        AuthorKind::Agent => "an agent",
        AuthorKind::Workflow => "a workflow",
        AuthorKind::Healer => "the healer",
        AuthorKind::Unattributed => "an unattributed change",
        AuthorKind::PersonClaimed => "a claimed person",
    }
}

/// The names of the `[code_repository.<name>]` tables added, removed or changed. A
/// `code_repository` key that is not a table is reported whole, as `*`.
fn changed_code_repositories(old: &Table, new: &Table) -> Vec<String> {
    let (before, after) = (
        old.get(CODE_REPOSITORY_TABLE),
        new.get(CODE_REPOSITORY_TABLE),
    );
    if before == after {
        return Vec::new();
    }
    match (before.map(Value::as_table), after.map(Value::as_table)) {
        (Some(None), _) | (_, Some(None)) => vec!["*".to_string()],
        (before, after) => {
            let empty = Table::new();
            let before = before.flatten().unwrap_or(&empty);
            let after = after.flatten().unwrap_or(&empty);
            before
                .keys()
                .chain(after.keys())
                .collect::<BTreeSet<_>>()
                .into_iter()
                .filter(|name| before.get(*name) != after.get(*name))
                .cloned()
                .collect()
        }
    }
}

/// The `runner` value of every `[[kind]]` that sets one, by the kind's name (its position when
/// it has none). No text is no kinds; text that does not parse is an error.
fn runners_of(text: Option<&str>) -> Result<BTreeMap<String, Value>, ()> {
    let root = parse_root(text).map_err(|_| ())?;
    let mut runners = BTreeMap::new();
    let Some(kinds) = root.get("kind") else {
        return Ok(runners);
    };
    let kinds = kinds.as_array().ok_or(())?;
    for (position, kind) in kinds.iter().enumerate() {
        let kind = kind.as_table().ok_or(())?;
        if let Some(runner) = kind.get("runner") {
            let name = kind
                .get("name")
                .and_then(Value::as_str)
                .map_or_else(|| format!("#{}", position + 1), str::to_string);
            runners.insert(name, runner.clone());
        }
    }
    Ok(runners)
}

/// Whether a profile's `[runner] labels` is non-empty; text that does not parse is an error.
fn has_runner_labels(text: &str) -> Result<bool, ()> {
    let root: Table = text.parse().map_err(|_| ())?;
    Ok(
        match root.get("runner").and_then(|runner| runner.get("labels")) {
            None => false,
            Some(Value::Array(labels)) => !labels.is_empty(),
            Some(_) => true,
        },
    )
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
