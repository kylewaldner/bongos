//! What a heal learned, filed when it ends (D15): the entry of the heal in its workflow's notes
//! file, written in a second working copy and landed as a `Notes` change that only
//! `healer-notes` approves, and the recurrence of a failure key.
//!
//! No model writes the file: the entry is built from the heal run's structured results and the
//! heal's log row, and put through [`bongos_supervision_model::notes`]. A landing that fails never
//! fails the heal: it is logged and the working copy is kept and listed.
//!
//! The notes are read from master ([`HealLearning::master_notes`]), so a person's landed edit is
//! what the next brief holds.

use std::path::Path;
use std::sync::Arc;

use bongos_project_repo_model::ChangeMeta;
use bongos_supervision_model::bookkeeping::recurring;
use bongos_supervision_model::bounds::EffectiveHeal;
use bongos_supervision_model::heal::{ActiveHeal, HealLogRow, KeptCopy, LOG_PREFIX, kept_key};
use bongos_supervision_model::heal_run::{HealEnding, TRIAGE_NODE, fix_results, review_results};
use bongos_supervision_model::notes::{
    HealRecord, Notes, NotesEntry, append, compact, entry_from_heal, parse, render,
    rounds_from_results,
};
use bongos_supervision_model::router_delivery::format_time;
use bongos_supervision_model::snapshot::Timestamp;
use bongos_supervision_model::triage::{Triage, TriageAction};
use bongos_work_model::Author;
use bongos_workflow_model::RunState;
use serde_json::Value;

use crate::core::heal_store::{HEAL_NAMESPACE, HealOp, json_of};
use crate::heal::heal_coordinator::Coordinator;
use crate::heal::heal_rows::{HealChangeKind, HealChangeRow, change_key};

/// What filing learnings reads from and writes to the project besides the working-copy and
/// landing seams the fix already uses.
pub(crate) trait HealLearning: Send + Sync {
    /// The text of the file `path` (relative to `definitions/`) on master; `None` when master
    /// has none.
    fn master_notes(&self, project: &str, path: &str) -> Result<Option<String>, String>;
    /// Appends `text` to the failure detail of `run` that the run view and the waiting list show.
    fn attach_to_failure(&self, project: &str, run: &str, text: &str) -> Result<(), String>;
}

/// The notes file of `workflow`, relative to `definitions/`: `heal.notes_path` with its
/// `{workflow}` token filled.
pub(crate) fn notes_file(effective: &EffectiveHeal, workflow: &str) -> String {
    effective.notes_path.value.replace("{workflow}", workflow)
}

fn date_of(at: Timestamp) -> String {
    format_time(at)
        .split(' ')
        .next()
        .unwrap_or_default()
        .to_string()
}

fn list(value: &Value, field: &str) -> Vec<String> {
    value
        .get(field)
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// What triage said, from the heal run's replayed state.
fn triage_of(state: &RunState, fallback_cause: &str) -> Triage {
    let result = state
        .finished
        .iter()
        .rev()
        .find(|finished| finished.key.node == TRIAGE_NODE && finished.succeeded())
        .and_then(|finished| finished.result.as_ref());
    Triage {
        cause: result
            .and_then(|value| value.get("cause"))
            .and_then(Value::as_str)
            .unwrap_or(fallback_cause)
            .to_string(),
        evidence: result
            .map(|value| list(value, "evidence"))
            .unwrap_or_default(),
        layer: String::new(),
        action: TriageAction::Edit,
        revise_comment: None,
        suspicions: result
            .map(|value| list(value, "suspicions"))
            .unwrap_or_default(),
    }
}

/// The words a heal's end is told in: its outcome, or, for a heal that ended in triage, its
/// action.
fn outcome_text(row: &HealLogRow) -> &str {
    if row.outcome.is_empty() {
        &row.action
    } else {
        &row.outcome
    }
}

/// How the heal ended, as the notes file reads it, from the words of its log row.
fn ending_of(outcome: &str) -> HealEnding {
    let why = outcome.to_string();
    if outcome.starts_with("proposal") {
        HealEnding::Proposal { why }
    } else if outcome.starts_with("refused") {
        HealEnding::Refused { why }
    } else if outcome.starts_with("healed")
        || outcome.starts_with("landed")
        || outcome.starts_with("awaiting rollout")
    {
        HealEnding::Landable
    } else {
        HealEnding::Escalated { why }
    }
}

/// The short word of an outcome for the file: what is before the first `:` or `;`.
fn outcome_word(row: &HealLogRow) -> String {
    let word = outcome_text(row)
        .split([':', ';', '('])
        .next()
        .unwrap_or_default()
        .trim()
        .to_string();
    if row.recurring && word == "proposal" {
        format!(
            "{} proposal",
            bongos_supervision_model::heal::RECURRING_MARK
        )
    } else {
        word
    }
}

/// The notes of a heal that ended as a proposal go to its failed run.
fn left_for_a_person(row: &HealLogRow) -> bool {
    let outcome = outcome_text(row);
    outcome.starts_with("proposal") || (row.change_id.is_some() && outcome.starts_with("escalated"))
}

impl Coordinator {
    /// The notes file of `workflow`, relative to `definitions/`.
    pub(crate) fn notes_file(&self, workflow: &str) -> String {
        notes_file(
            &self.seams.project.effective_heal(self.project(), workflow),
            workflow,
        )
    }

    /// Whether the key of a heal about to start recurred: healed in `recurrence_runs` distinct
    /// runs within `recurrence_days`, this run counted.
    pub(crate) fn recurs(&self, workflow: &str, run: &str, key: &str, now: Timestamp) -> bool {
        let effective = self.seams.project.effective_heal(self.project(), workflow);
        let mut rows = self.heal_rows();
        rows.push(HealLogRow {
            at: now,
            run: run.to_string(),
            key: key.to_string(),
            ..HealLogRow::default()
        });
        recurring(
            &rows,
            key,
            now,
            effective.recurrence_runs.value,
            effective.recurrence_days.value,
        )
    }

    /// The log rows of heals that ran: not the triggers handed to a person.
    fn heal_rows(&self) -> Vec<HealLogRow> {
        self.store
            .scan(HEAL_NAMESPACE, LOG_PREFIX)
            .unwrap_or_default()
            .iter()
            .filter_map(|(_, value)| HealLogRow::from_json(json_of(value)?).ok())
            .filter(|row| {
                !row.action.starts_with("person")
                    && !row.action.starts_with("refused")
                    && !row.is_overrun_record()
            })
            .collect()
    }

    /// The newest log row of `heal`.
    pub(crate) fn latest_log_row(&self, heal: &ActiveHeal) -> Option<HealLogRow> {
        let mut rows: Vec<(u64, HealLogRow)> = self
            .store
            .scan(HEAL_NAMESPACE, LOG_PREFIX)
            .unwrap_or_default()
            .iter()
            .filter_map(|(key, value)| {
                let n = key.strip_prefix(LOG_PREFIX)?.parse::<u64>().ok()?;
                Some((n, HealLogRow::from_json(json_of(value)?).ok()?))
            })
            .filter(|(_, row)| {
                row.run == heal.run && row.key == heal.key && !row.is_overrun_record()
            })
            .collect();
        rows.sort_by_key(|(n, _)| *n);
        rows.pop().map(|(_, row)| row)
    }

    /// The heal run of `heal`, when one is known.
    fn heal_run_of(&self, heal: &ActiveHeal) -> Option<String> {
        heal.landing
            .as_ref()
            .map(|landing| landing.heal_run.clone())
            .filter(|run| !run.is_empty())
            .or_else(|| {
                self.seams
                    .landing
                    .heal_run_of(self.project(), &heal.heal_id)
            })
    }

    /// The entry of the heal that ended with `row`.
    pub(crate) fn entry_of(&self, heal: &ActiveHeal, row: &HealLogRow) -> NotesEntry {
        let fallback = heal.cause.clone().unwrap_or_else(|| row.cause.clone());
        let state = self
            .heal_run_of(heal)
            .and_then(|run| self.seams.landing.run(self.project(), &run).ok())
            .map(|record| record.state);
        let (triage, rounds) = match &state {
            Some(state) => (
                triage_of(state, &fallback),
                rounds_from_results(&fix_results(state), &review_results(state)),
            ),
            None => (triage_of(&RunState::default(), &fallback), Vec::new()),
        };
        entry_from_heal(HealRecord {
            date: &date_of((self.clock)()),
            heal_id: &heal.heal_id,
            key: &heal.key,
            outcome: &outcome_word(row),
            triage: &triage,
            rounds,
            ending: &ending_of(outcome_text(row)),
        })
    }

    /// Files what the heal that ended with `row` learned (every end that reached triage). A
    /// proposal's notes are also attached to its failed run. Nothing here fails the heal: an
    /// error is logged. The number of lines of the file as landed, for the healer's line.
    pub(crate) fn file_notes(&self, heal: &ActiveHeal, row: &HealLogRow) -> Option<u32> {
        let learning = self.learning.clone()?;
        let entry = self.entry_of(heal, row);
        if left_for_a_person(row) {
            let text = bongos_supervision_model::notes::entry_text(&entry);
            if let Err(error) = learning.attach_to_failure(self.project(), &heal.run, &text) {
                log::error!(
                    "supervision: attaching the notes of {} to run {}: {error}",
                    heal.heal_id,
                    heal.run
                );
            }
        }
        let name = format!("{}-notes", heal.heal_id);
        match self.land_notes(&learning, heal, &name, entry) {
            Ok(lines) => Some(lines),
            Err(error) => {
                log::error!(
                    "supervision: filing the notes of {}: {error}; its working copy {name} is kept",
                    heal.heal_id
                );
                None
            }
        }
    }

    /// Writes `entry` into the notes file in a working copy named `name` and requests landing
    /// of it as a `Notes` change. Returns the file's line count. A failure after the copy was
    /// made keeps the copy and lists it.
    pub(crate) fn land_notes(
        &self,
        learning: &Arc<dyn HealLearning>,
        heal: &ActiveHeal,
        name: &str,
        entry: NotesEntry,
    ) -> Result<u32, String> {
        let run = heal.run.clone();
        self.land_notes_with(learning, heal, name, move |notes| {
            append(&notes, entry, &run, None)
        })
    }

    /// [`Self::land_notes`] with `edit` making the new notes from master's.
    pub(crate) fn land_notes_with(
        &self,
        learning: &Arc<dyn HealLearning>,
        heal: &ActiveHeal,
        name: &str,
        edit: impl FnOnce(Notes) -> Notes,
    ) -> Result<u32, String> {
        let project = self.project();
        let effective = self.seams.project.effective_heal(project, &heal.workflow);
        let path = notes_file(&effective, &heal.workflow);
        let master = learning.master_notes(project, &path)?;
        let notes = parse(master.as_deref().unwrap_or_default(), &heal.workflow);
        let max_lines = effective.notes_max_lines.value as usize;
        let notes = compact(&edit(notes), max_lines);
        let text = render(&notes);
        let mut author = Author::healer("healer");
        author.run = Some(heal.run.clone());
        let copy = self.seams.project.create_copy(project, name, &author)?;
        let landed = self.write_and_land(heal, name, &copy, &path, &text, &author);
        if let Err(error) = &landed {
            self.keep_copy(heal, name, error);
        }
        landed.map(|()| text.lines().count() as u32)
    }

    fn write_and_land(
        &self,
        heal: &ActiveHeal,
        name: &str,
        copy: &Path,
        path: &str,
        text: &str,
        author: &Author,
    ) -> Result<(), String> {
        let file = copy
            .join(bongos_project_repo_model::layout::DEFINITIONS_DIR)
            .join(path);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("making {}: {error}", parent.display()))?;
        }
        std::fs::write(&file, text)
            .map_err(|error| format!("writing {}: {error}", file.display()))?;
        let project = self.project();
        let change = self.seams.landing.change(project, name)?;
        self.store
            .commit(&[HealOp::Put {
                namespace: HEAL_NAMESPACE,
                key: change_key(&change.change_id),
                value: HealChangeRow {
                    heal_id: heal.heal_id.clone(),
                    kind: HealChangeKind::Notes,
                    workflow: heal.workflow.clone(),
                    notes_path: path.to_string(),
                }
                .to_value(),
            }])
            .map_err(|error| format!("recording the notes change: {error}"))?;
        let mut meta = ChangeMeta::new(
            format!("Heal notes: {} {}", heal.workflow, heal.heal_id),
            author.clone(),
        );
        meta.body = format!(
            "Failure key: {}\nFailed run: {}\nHeal: {}",
            heal.key, heal.run, heal.heal_id
        );
        Ok(self.seams.landing.land(project, &change.change_id, meta)?)
    }

    /// Lists the working copy `name` of a notes change that was not landed.
    fn keep_copy(&self, heal: &ActiveHeal, name: &str, error: &str) {
        let kept = KeptCopy {
            heal_id: heal.heal_id.clone(),
            working_copy: name.to_string(),
            workflow: heal.workflow.clone(),
            run: heal.run.clone(),
            why: format!("the notes were not landed: {error}"),
            at: (self.clock)(),
        };
        if let Err(error) = self
            .store
            .commit(&[HealOp::put_heal(kept_key(name), kept.to_json())])
        {
            log::error!("supervision: listing the kept working copy {name}: {error}");
        }
    }
}
