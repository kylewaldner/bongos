//! The hand-off of a heal to a fresh healer (D15, PRD 30): after each agent try of a heal run the
//! coordinator reads the try's peak prompt size against its tier's `context_tokens`. A try that
//! ended past `heal.context_limit_percent` while the heal goes on to another agent step files an
//! interim notes entry from the try's `notes_so_far`, bumps the healer line's generation and
//! passes the entry to the next step as the file [`HANDOFF_FILE`] of the heal run's files. The heal
//! keeps its id, and its count and key rows are not touched, so it counts once.

use bongos_supervision_model::context::{
    context_percent, next_generation, peak_or_upper_bound, should_hand_off,
};
use bongos_supervision_model::heal::{HealLine, line_key};
use bongos_supervision_model::notes::{NotesEntry, TriedRound, entry_text};
use bongos_supervision_model::router_delivery::format_time;
use bongos_workflow_model::Tokens;

use crate::core::heal_store::HealOp;
use crate::heal::heal_coordinator::Coordinator;
use crate::heal::heal_coordinator::State;

/// The file of the heal run's files that carries the interim entry to the next step.
pub(crate) const HANDOFF_FILE: &str = "heal-handoff.md";

/// An agent try of a heal run that ended.
#[derive(Debug, Clone, Default)]
pub(crate) struct TryEnd {
    /// The node of the try (`fix`, `review`, ...).
    pub node: String,
    /// The lines of the try's `stream.jsonl`.
    pub stream: Vec<String>,
    /// The try's token totals (`NodeFinished.tokens`), the upper bound when the stream shows no
    /// per-turn usage.
    pub tokens: Option<Tokens>,
    /// The `context_tokens` of the try's tier; `None` when the tier states none.
    pub context_tokens: Option<u64>,
    /// What the try says it learned so far, when its result carries it.
    pub notes_so_far: Option<String>,
    /// The try's summary, used when it has no `notes_so_far`.
    pub summary: String,
    /// The heal goes on to another agent step.
    pub continues: bool,
}

/// A hand-off the coordinator made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct HandOff {
    /// The healer line's generation after the hand-off.
    pub generation: u64,
    /// The percent of the tier's context the try filled.
    pub percent: u32,
    /// The interim entry passed to the next step.
    pub entry: String,
}

impl Coordinator {
    /// An agent try of heal run `heal_run` of heal `heal_id` ended. The healer line records the
    /// largest context seen; past the limit, with another agent step to come, the heal is handed
    /// to a fresh healer. `None` when nothing is handed off (or `heal_id` is not in progress).
    pub fn agent_try_ended(&self, heal_id: &str, end: &TryEnd) -> Result<Option<HandOff>, String> {
        let _guard = self.lock();
        let now = (self.clock)();
        let state = State::load(self.store.as_ref())?;
        let Some(heal) = state
            .active
            .values()
            .find(|heal| heal.heal_id == heal_id)
            .cloned()
        else {
            return Ok(None);
        };
        let Some(peak) =
            peak_or_upper_bound(end.stream.iter().map(String::as_str), end.tokens.as_ref())
        else {
            return Ok(None);
        };
        let mut line: HealLine = state.lines.get(&heal.workflow).cloned().unwrap_or_default();
        line.context_peak = line
            .context_peak
            .max(u32::try_from(peak).unwrap_or(u32::MAX));
        let percent = context_percent(peak, end.context_tokens);
        let limit = self
            .seams
            .project
            .effective_heal(self.project(), &heal.workflow)
            .context_limit_percent
            .value;
        if !should_hand_off(percent, limit, end.continues) {
            self.store
                .commit(&[HealOp::put_heal(line_key(&heal.workflow), line.to_json())])?;
            return Ok(None);
        }
        let note = end
            .notes_so_far
            .clone()
            .filter(|text| !text.trim().is_empty())
            .unwrap_or_else(|| end.summary.clone());
        let entry = NotesEntry {
            date: format_time(now)
                .split(' ')
                .next()
                .unwrap_or_default()
                .to_string(),
            heal_id: heal.heal_id.clone(),
            key: heal.key.clone(),
            outcome: "handed off".to_string(),
            seen: heal.cause.clone().unwrap_or_default(),
            tried: vec![TriedRound {
                summary: note,
                review: Vec::new(),
            }],
            ..NotesEntry::default()
        };
        let text = entry_text(&entry);
        let mut next = next_generation(&line, now);
        if let Some(learning) = self.learning.clone() {
            let name = format!("{}-notes-g{}", heal.heal_id, next.generation);
            match self.land_notes(&learning, &heal, &name, entry) {
                Ok(lines) => next.notes_lines = lines,
                Err(error) => log::error!(
                    "supervision: filing the interim notes of {}: {error}; its working copy {name} is kept",
                    heal.heal_id
                ),
            }
        }
        self.store
            .commit(&[HealOp::put_heal(line_key(&heal.workflow), next.to_json())])?;
        if let Err(error) =
            self.seams
                .project
                .put_run_file(self.project(), &heal.heal_id, HANDOFF_FILE, &text)
        {
            log::error!(
                "supervision: passing the hand-off of {} to its next step: {error}",
                heal.heal_id
            );
        }
        Ok(Some(HandOff {
            generation: next.generation,
            percent: percent.unwrap_or_default(),
            entry: text,
        }))
    }
}
