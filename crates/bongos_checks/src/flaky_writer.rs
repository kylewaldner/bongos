//! The writer of the flaky test registry: one change to `checks/flaky.toml` (an entry added,
//! relinked to another fix queue item, or removed) becomes a landed change of master.
//!
//! [`RegistryWriter::apply`] reads master's registry, applies the change with `toml_edit` (so the
//! comments and the order of the file stay), and answers [`Applied::Unchanged`] when the result is
//! master's file: an add of an entry already there for the same check and key, a remove of an
//! absent entry, a relink to the item the entry already has. A relink of an absent entry is
//! refused, as there is nothing to link. Every change is refused while master has no registry
//! ([`NO_REGISTRY`]), and a change that would leave the file invalid is refused.
//!
//! Otherwise it makes a working copy as [`WRITER`], writes the file there, and lands it. A
//! landing refused because master moved is tried again from a fresh read of master, at most
//! `task_checks.flaky_land_retries` times; any other refusal or failure is the answer. The working
//! copy of a landing that did not land is discarded, and every working copy of [`WRITER`] still
//! open when an apply starts (one a crash left) is discarded first. Before each landing the proof
//! seam ([`RegistryProof`]) gets exactly the change about to land.
//!
//! Master, working copies and landings are reached through [`RegistryRepo`]; nothing here runs git
//! itself. One writer serves a project: its applies run one at a time.

use std::rc::Rc;

use bongos_checks_model::decl::Severity;
use bongos_checks_model::flaky::{self, Entry, FlakeId, Platform, Registry};
use bongos_project_repo::{LandingRefusal, LandingResult, LandingWait};
use bongos_project_repo_model::{Author, ChangeMeta};
use futures::lock::Mutex;
use gpui::{App, Task};
use toml_edit::{Array, ArrayOfTables, DocumentMut, Item, Table, value};

use crate::error::ChecksError;

/// The workflow name the writer's working copies are authored by.
pub const WRITER: &str = "checks-flaky";
/// The refusal of every change while master has no registry file.
pub const NO_REGISTRY: &str = "no flaky.toml in the definitions";

/// One change to the registry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegistryChange {
    /// Adds `Entry` (its `line` is not used).
    Add(Entry),
    /// Points the entry of `check` and `key` at the fix queue item `item`.
    Relink {
        check: String,
        key: String,
        item: String,
    },
    Remove {
        check: String,
        key: String,
    },
}

impl RegistryChange {
    pub fn check(&self) -> &str {
        match self {
            RegistryChange::Add(entry) => &entry.check,
            RegistryChange::Relink { check, .. } | RegistryChange::Remove { check, .. } => check,
        }
    }

    pub fn key(&self) -> &str {
        match self {
            RegistryChange::Add(entry) => &entry.key,
            RegistryChange::Relink { key, .. } | RegistryChange::Remove { key, .. } => key,
        }
    }

    /// The subject of the landed change.
    pub fn subject(&self) -> String {
        let (check, key) = (self.check(), self.key());
        match self {
            RegistryChange::Add(_) => format!("add the flaky test {key} of {check}"),
            RegistryChange::Relink { item, .. } => {
                format!("link the flaky test {key} of {check} to {item}")
            }
            RegistryChange::Remove { .. } => format!("remove the flaky test {key} of {check}"),
        }
    }
}

/// What an apply did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Applied {
    /// Master already is what the change asks for; nothing landed.
    Unchanged,
    /// The change landed as `commit`, through the change `change_id`.
    Landed { change_id: String, commit: String },
    /// The change `change_id` was sent to the remote main as a request, which lands it later.
    Sent { change_id: String, reason: String },
}

/// How a landing of the writer's working copy ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LandOutcome {
    Landed {
        commit: String,
    },
    /// Master moved since the working copy was made; landing it again may work.
    MasterMoved {
        reason: String,
    },
    /// Refused for any other reason.
    Refused {
        reason: String,
    },
    /// Sent to the remote main as a request (a pull request); not a failure, and its working
    /// copy stays until the request ends.
    Sent {
        reason: String,
    },
}

/// The outcome of a landing's result. A refusal is a moved master when one of its reasons is the
/// landing's "master moved to ..." refusal; a conflict counts as a moved master too, as the
/// working copy was made from master and only a change landed since can conflict with it. A
/// landing sent to the remote main as a pull request is [`LandOutcome::Sent`].
pub fn land_outcome(result: LandingResult) -> LandOutcome {
    match result {
        LandingResult::Landed { commit } => LandOutcome::Landed { commit },
        LandingResult::Refused { reasons } => {
            let texts: Vec<String> = reasons.iter().map(ToString::to_string).collect();
            let reason = texts.join("; ");
            if reasons
                .iter()
                .any(|reason| matches!(reason, LandingRefusal::MasterMoved { .. }))
            {
                LandOutcome::MasterMoved { reason }
            } else {
                LandOutcome::Refused { reason }
            }
        }
        LandingResult::Conflict { files } => LandOutcome::MasterMoved {
            reason: format!("conflict in {}", files.join(", ")),
        },
        LandingResult::NoVerdict {
            reason: reason @ LandingWait::SentAsPullRequest { .. },
        } => LandOutcome::Sent {
            reason: reason.to_string(),
        },
        LandingResult::NoVerdict { reason } => LandOutcome::Refused {
            reason: reason.to_string(),
        },
        LandingResult::Abandoned => LandOutcome::Refused {
            reason: "the change was abandoned".to_string(),
        },
        LandingResult::NotRequested => LandOutcome::Refused {
            reason: "the change was not requested for landing".to_string(),
        },
        LandingResult::Checked { .. } => LandOutcome::Refused {
            reason: "the change was only checked".to_string(),
        },
    }
}

/// Master, the writer's working copies and their landings, for a project named by its id.
pub trait RegistryRepo: 'static {
    /// The text of `definitions/checks/flaky.toml` at master; `None` when there is none.
    fn master_registry(
        &self,
        project: &str,
        cx: &mut App,
    ) -> Task<Result<Option<String>, ChecksError>>;
    /// The change ids of the open (not landing) working copies `author` made.
    fn open_copies(
        &self,
        project: &str,
        author: &Author,
        cx: &mut App,
    ) -> Result<Vec<String>, ChecksError>;
    /// Makes a working copy from master as `author`; its change id.
    fn create_copy(
        &self,
        project: &str,
        author: &Author,
        cx: &mut App,
    ) -> Task<Result<String, ChecksError>>;
    /// Writes `text` as the registry file of the working copy of `change_id`.
    fn write_registry(&self, project: &str, change_id: &str, text: &str)
    -> Result<(), ChecksError>;
    /// Lands the working copy of `change_id` (`LandMode::Land`).
    fn land(
        &self,
        project: &str,
        change_id: &str,
        meta: ChangeMeta,
        cx: &mut App,
    ) -> Task<Result<LandOutcome, ChecksError>>;
    /// Abandons the change `change_id` and removes its working copy.
    fn discard(
        &self,
        project: &str,
        change_id: &str,
        cx: &mut App,
    ) -> Task<Result<(), ChecksError>>;
    /// Whether the change `change_id`, sent as a pull request, still waits for it (neither
    /// landed nor abandoned). Answered from what the project keeps, so it holds across restarts.
    fn waits_for_request(
        &self,
        project: &str,
        change_id: &str,
        cx: &mut App,
    ) -> Result<bool, ChecksError>;
}

/// Writes the proof rows of a registry change; called before each landing of it.
pub trait RegistryProof: 'static {
    fn put_proof(&self, change: &RegistryChange, cx: &mut App) -> Result<(), ChecksError>;
}

/// The proof seam until the engine supplies one: it writes nothing.
pub struct NoProof;

impl RegistryProof for NoProof {
    fn put_proof(&self, _change: &RegistryChange, _cx: &mut App) -> Result<(), ChecksError> {
        Ok(())
    }
}

pub struct RegistryWriter {
    repo: Rc<dyn RegistryRepo>,
    proof: Rc<dyn RegistryProof>,
    land_retries: u32,
    serial: Rc<Mutex<()>>,
}

impl RegistryWriter {
    /// A writer whose landings are tried again at most `land_retries` times after master moved.
    pub fn new(repo: Rc<dyn RegistryRepo>, land_retries: u32) -> Self {
        Self {
            repo,
            proof: Rc::new(NoProof),
            land_retries,
            serial: Rc::new(Mutex::new(())),
        }
    }

    /// A writer with `task_checks.flaky_land_retries`.
    pub fn from_settings(repo: Rc<dyn RegistryRepo>, cx: &App) -> Self {
        use ::settings::Settings as _;
        Self::new(
            repo,
            crate::TaskChecksSettings::get_global(cx).flaky_land_retries,
        )
    }

    pub fn with_proof(mut self, proof: Rc<dyn RegistryProof>) -> Self {
        self.proof = proof;
        self
    }

    /// Applies `change` to master's registry of `project` (see the module docs).
    pub fn apply(
        &self,
        project: &str,
        change: RegistryChange,
        cx: &mut App,
    ) -> Task<Result<Applied, ChecksError>> {
        let repo = self.repo.clone();
        let proof = self.proof.clone();
        let serial = self.serial.clone();
        let retries = self.land_retries;
        let project = project.to_string();
        cx.spawn(async move |cx| {
            let _turn = serial.lock().await;
            let author = Author::workflow(WRITER);
            let leftovers = cx.update(|cx| repo.open_copies(&project, &author, cx))?;
            for change_id in leftovers {
                discard(&*repo, &project, &change_id, cx).await;
            }
            let mut retried = 0u32;
            loop {
                let master = cx
                    .update(|cx| repo.master_registry(&project, cx))
                    .await?
                    .ok_or(ChecksError::NoRegistry)?;
                let Some(text) = edit_registry(&master, &change).map_err(failed)? else {
                    return Ok(Applied::Unchanged);
                };
                let change_id = cx
                    .update(|cx| repo.create_copy(&project, &author, cx))
                    .await?;
                let prepared = repo
                    .write_registry(&project, &change_id, &text)
                    .and_then(|()| cx.update(|cx| proof.put_proof(&change, cx)));
                if let Err(error) = prepared {
                    discard(&*repo, &project, &change_id, cx).await;
                    return Err(error);
                }
                let meta = ChangeMeta::new(change.subject(), author.clone());
                let landed = cx
                    .update(|cx| repo.land(&project, &change_id, meta, cx))
                    .await;
                let reason = match landed {
                    Ok(LandOutcome::Landed { commit }) => {
                        return Ok(Applied::Landed { change_id, commit });
                    }
                    Ok(LandOutcome::Sent { reason }) => {
                        return Ok(Applied::Sent { change_id, reason });
                    }
                    Ok(LandOutcome::MasterMoved { reason }) => reason,
                    Ok(LandOutcome::Refused { reason }) => {
                        discard(&*repo, &project, &change_id, cx).await;
                        return Err(ChecksError::LandRefused(reason));
                    }
                    Err(error) => {
                        discard(&*repo, &project, &change_id, cx).await;
                        return Err(error);
                    }
                };
                discard(&*repo, &project, &change_id, cx).await;
                if retried >= retries {
                    return Err(ChecksError::MasterMoved {
                        tries: retried as usize + 1,
                        reason,
                    });
                }
                retried += 1;
            }
        })
    }
}

/// A registry text refusal as an error.
fn failed(message: String) -> ChecksError {
    ChecksError::Failed(anyhow::anyhow!(message))
}

/// Discards the working copy of `change_id`; a failure is logged, and the copy is found again at
/// the next apply.
async fn discard(repo: &dyn RegistryRepo, project: &str, change_id: &str, cx: &mut gpui::AsyncApp) {
    if let Err(error) = cx.update(|cx| repo.discard(project, change_id, cx)).await {
        log::warn!("checks: discarding the flaky registry change {change_id}: {error}");
    }
}

fn first_error(text: &str) -> Option<String> {
    let (_, findings) = flaky::parse(text);
    findings
        .iter()
        .find(|finding| finding.severity == Severity::Error)
        .map(|finding| format!("line {}: {}", finding.line.unwrap_or(1), finding.message))
}

/// Matches the `[[test]]` table of `check` and `key`.
fn is_entry(table: &Table, id: &FlakeId) -> bool {
    table.get("check").and_then(Item::as_str) == Some(id.check.as_str())
        && table.get("key").and_then(Item::as_str) == Some(id.key.as_str())
}

fn entry_table(entry: &Entry, spaced: bool) -> Table {
    let mut table = Table::new();
    table.insert("check", value(entry.check.as_str()));
    table.insert("key", value(entry.key.as_str()));
    if let Some(group) = &entry.group {
        table.insert("group", value(group.as_str()));
    }
    if let Some(first_seen) = &entry.first_seen {
        table.insert("first_seen", value(first_seen.as_str()));
    }
    if !entry.evidence.is_empty() {
        let evidence: Array = entry.evidence.iter().map(String::as_str).collect();
        table.insert("evidence", value(evidence));
    }
    if let Some(item) = &entry.item {
        table.insert("item", value(item.as_str()));
    }
    if spaced {
        table.decor_mut().set_prefix("\n");
    }
    table
}

fn tests_mut(doc: &mut DocumentMut) -> Result<&mut ArrayOfTables, String> {
    if !doc.contains_key("test") {
        doc.insert("test", Item::ArrayOfTables(ArrayOfTables::new()));
    }
    doc.get_mut("test")
        .and_then(Item::as_array_of_tables_mut)
        .ok_or_else(|| "`test` in flaky.toml is not an array of [[test]] tables".to_string())
}

/// The registry text `master` becomes with `change`, keeping its comments and order; `None` when
/// that is `master` itself. Refused when `master` is invalid, when a relink names an absent entry,
/// or when the result would be invalid.
pub fn edit_registry(master: &str, change: &RegistryChange) -> Result<Option<String>, String> {
    if let Some(error) = first_error(master) {
        return Err(format!("flaky.toml is invalid: {error}"));
    }
    let (registry, _) = flaky::parse(master);
    let (check, key) = (change.check(), change.key());
    let id = FlakeId::new(check, key);
    let current = registry.lookup(&id, Platform::default());
    let mut doc: DocumentMut = master
        .parse()
        .map_err(|error| format!("flaky.toml is invalid: {error}"))?;
    match change {
        RegistryChange::Add(entry) => {
            if current.is_some() {
                return Ok(None);
            }
            let spaced = !master.trim().is_empty();
            tests_mut(&mut doc)?.push(entry_table(entry, spaced));
        }
        RegistryChange::Relink { item, .. } => {
            let Some(current) = current else {
                return Err(format!(
                    "no flaky entry for check `{check}` and key `{key}` to relink"
                ));
            };
            if current.item.as_deref() == Some(item.as_str()) {
                return Ok(None);
            }
            let table = tests_mut(&mut doc)?
                .iter_mut()
                .find(|table| is_entry(table, &id))
                .ok_or_else(|| format!("no [[test]] table for check `{check}` and key `{key}`"))?;
            table.insert("item", value(item.as_str()));
        }
        RegistryChange::Remove { .. } => {
            if current.is_none() {
                return Ok(None);
            }
            let tests = tests_mut(&mut doc)?;
            let index = tests
                .iter()
                .position(|table| is_entry(table, &id))
                .ok_or_else(|| format!("no [[test]] table for check `{check}` and key `{key}`"))?;
            tests.remove(index);
        }
    }
    let text = doc.to_string();
    if text == master {
        return Ok(None);
    }
    if let Some(error) = first_error(&text) {
        return Err(format!("the change would make flaky.toml invalid: {error}"));
    }
    Ok(Some(text))
}
