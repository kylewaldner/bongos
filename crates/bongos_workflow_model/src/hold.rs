//! What holds a run, as one list: [`RunState::holds`] names each hold of the run state, and the
//! checks of the run's status, its scheduling and what it waits on are folds over that list.
//!
//! Each fold keeps the answer of the check it stands for, including where those checks differ: a
//! prerequisite wait stops scheduling but does not need a person, an open gate and the success
//! end's landing need a person but do not stop scheduling, and a paused run is not held at all
//! (pausing is a phase, which [`lifecycle_by`] reads beside the holds). Nothing here reads a clock
//! or does I/O.

use crate::failure::{Failure, FailureReason};
use crate::prereq::{CannotArrive, PrereqWait};
use crate::record::{
    Attention, EndState, EnvWait, Judgment, Lifecycle, NodeKey, Question, RunState, StopItem,
    WaitAction,
};

/// One thing that holds a run, borrowed from its [`RunState`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Hold<'a> {
    /// The attempt was cancelled.
    Cancelled,
    /// The attempt ended, succeeded or failed.
    Ended(EndState),
    /// The run is halted (by a person, the cost cap or the judge).
    Halted,
    /// An open gate and its question.
    Gate(&'a NodeKey, &'a str),
    /// A question held for a person.
    Question(&'a NodeKey, &'a Question),
    /// A step blocked on a stop-list item.
    Blocked(&'a NodeKey, &'a StopItem),
    /// A key held on a failure until a resume or a new try.
    Held(&'a NodeKey, &'a Failure),
    /// An open environment wait, of a key or (`None`) of the whole run.
    EnvWait(Option<&'a NodeKey>, &'a EnvWait),
    /// The judge's halt the run is still halted on.
    JudgeHalt(&'a Judgment),
    /// A step parked on a prerequisite.
    Prereq(&'a NodeKey, &'a PrereqWait),
    /// A key interrupted and not started again.
    Interrupted(&'a NodeKey),
    /// The run waits at its success end while its staged graph edits land.
    Ending,
    /// An ask to run without an OS sandbox waits for its answer.
    ConsentPending,
}

impl Hold<'_> {
    /// Whether the hold stops the scheduler starting work: every hold but an open gate, the
    /// judge's halt (the run is halted anyway), the success end's landing and a pending consent.
    pub fn stops_scheduling(&self) -> bool {
        matches!(
            self,
            Self::Cancelled
                | Self::Ended(_)
                | Self::Halted
                | Self::Interrupted(_)
                | Self::Held(..)
                | Self::EnvWait(..)
                | Self::Question(..)
                | Self::Blocked(..)
                | Self::Prereq(..)
        )
    }

    /// Whether the hold waits on a person: an interrupted key, an open gate, a held key, a
    /// question, a blocked step, the success end's landing, or an environment wait only a person
    /// can clear.
    pub fn needs_person(&self) -> bool {
        match self {
            Self::Interrupted(_)
            | Self::Gate(..)
            | Self::Held(..)
            | Self::Question(..)
            | Self::Blocked(..)
            | Self::Ending => true,
            Self::EnvWait(_, wait) => wait.action == WaitAction::Ask,
            _ => false,
        }
    }
}

impl RunState {
    /// Every hold of the run: cancelled, ended and halted first, then by [`RunState::attention`]'s
    /// precedence (open gates, questions, blocked steps, held keys, environment waits a person
    /// clears, the judge's halt, the other environment waits, prerequisite waits), then the
    /// interrupted keys, the success end's landing and a pending consent. Each kind is in its
    /// map's order.
    pub fn holds(&self) -> impl Iterator<Item = Hold<'_>> {
        fn ask(wait: &EnvWait) -> bool {
            wait.action == WaitAction::Ask
        }
        let env_waits = |asks: bool| {
            self.env_waits
                .iter()
                .filter(move |(_, wait)| ask(wait) == asks)
                .map(|(key, wait)| Hold::EnvWait(key.as_ref(), wait))
        };
        self.cancelled
            .then_some(Hold::Cancelled)
            .into_iter()
            .chain(self.ended.as_ref().map(|(end, _)| Hold::Ended(*end)))
            .chain(self.halted.then_some(Hold::Halted))
            .chain(
                self.open_gates
                    .iter()
                    .map(|(key, question)| Hold::Gate(key, question)),
            )
            .chain(
                self.questions
                    .iter()
                    .map(|(key, question)| Hold::Question(key, question)),
            )
            .chain(
                self.blocked
                    .iter()
                    .map(|(key, stop)| Hold::Blocked(key, stop)),
            )
            .chain(
                self.held
                    .iter()
                    .map(|(key, failure)| Hold::Held(key, failure)),
            )
            .chain(env_waits(true))
            .chain(self.judge_halt().map(Hold::JudgeHalt))
            .chain(env_waits(false))
            .chain(
                self.prereq_waits
                    .iter()
                    .map(|(key, wait)| Hold::Prereq(key, wait)),
            )
            .chain(self.interrupted.keys().map(Hold::Interrupted))
            .chain(self.ending.is_some().then_some(Hold::Ending))
            .chain(
                self.consent_pending
                    .is_some()
                    .then_some(Hold::ConsentPending),
            )
    }
}

/// The status a run's holds give it, before its phase (paused, queued or running) is read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HoldStatus {
    Cancelled,
    Succeeded,
    Failed,
    Halted,
    WaitingOnYou,
}

/// The run's status from its holds: cancelled, ended or halted first, then waiting on you when
/// any hold needs a person. `None` when the holds give no status and the phase decides.
pub fn status_holds(state: &RunState) -> Option<HoldStatus> {
    state.holds().find_map(|hold| match hold {
        Hold::Cancelled => Some(HoldStatus::Cancelled),
        Hold::Ended(EndState::Succeeded) => Some(HoldStatus::Succeeded),
        Hold::Ended(EndState::Failed) => Some(HoldStatus::Failed),
        Hold::Halted => Some(HoldStatus::Halted),
        hold if hold.needs_person() => Some(HoldStatus::WaitingOnYou),
        _ => None,
    })
}

/// Whether anything stops the scheduler starting work for the run.
pub fn is_held_by(state: &RunState) -> bool {
    state.holds().any(|hold| hold.stops_scheduling())
}

/// Whether the run is held, given the keys waiting for their admission after a resume or a retry
/// step (`forced`, and `any_forced` whether there are any): a run held only by a failed end and
/// by interrupted keys that are all forced is not held while any key is forced, so the retry can
/// start them.
pub fn held_by(state: &RunState, forced: &dyn Fn(&NodeKey) -> bool, any_forced: bool) -> bool {
    let mut held = false;
    for hold in state.holds().filter(Hold::stops_scheduling) {
        match hold {
            Hold::Ended(EndState::Failed) => held = true,
            Hold::Interrupted(key) if forced(key) => held = true,
            _ => return true,
        }
    }
    held && !any_forced
}

/// Whether the run is held only on an ask to run without an OS sandbox: a consent is pending,
/// every held key is held for want of a sandbox, and the run is not cancelled, ended, halted or
/// interrupted.
pub fn held_on_ask_only_by(state: &RunState) -> bool {
    let mut consent = false;
    for hold in state.holds() {
        match hold {
            Hold::Cancelled | Hold::Ended(_) | Hold::Halted | Hold::Interrupted(_) => return false,
            Hold::Held(_, failure) if failure.reason != FailureReason::SandboxRequired => {
                return false;
            }
            Hold::ConsentPending => consent = true,
            _ => {}
        }
    }
    consent
}

/// What the run waits on a person, the environment or other work for: the text of its first hold
/// that has one, as [`RunState::attention`] gives it. A held key counts only when its check gave
/// no verdict and it has no environment wait of its own.
pub fn attention_by(state: &RunState) -> Option<Attention> {
    state.holds().find_map(|hold| match hold {
        Hold::Gate(key, question) => {
            let mut text = format!("Waiting on you: gate at {}", key.node);
            if !question.is_empty() {
                text.push_str(&format!(": {question}"));
            }
            Some(Attention::WaitingOnYou(text))
        }
        Hold::Question(_, question) => Some(Attention::WaitingOnYou(format!(
            "Waiting on you: question: {}",
            question.question
        ))),
        Hold::Blocked(_, stop) => Some(Attention::WaitingOnYou(format!(
            "Waiting on you: stop list, {}",
            stop.label()
        ))),
        Hold::Held(key, failure)
            if failure.reason == FailureReason::CheckNoVerdict
                && !state.env_waits.contains_key(&Some(key.clone())) =>
        {
            let mut text = format!("Waiting on you: {}, {}", failure.reason.label(), key.node);
            if !failure.detail.is_empty() {
                text.push_str(&format!(": {}", failure.detail));
            }
            Some(Attention::WaitingOnYou(text))
        }
        Hold::EnvWait(key, wait) if wait.action == WaitAction::Ask => {
            Some(Attention::WaitingOnYou(wait.text(key)))
        }
        Hold::JudgeHalt(judgment) => Some(Attention::WaitingOnYou(judgment.halt_text())),
        Hold::EnvWait(key, wait) => Some(Attention::WaitingOnEnvironment(wait.text(key))),
        Hold::Prereq(_, wait) => Some(Attention::WaitingOnWork(wait.text())),
        _ => None,
    })
}

/// The run's lifecycle: cancelled, ended or halted from its holds, otherwise its phase (paused,
/// running, queued, created or new). Pausing is a phase, not a hold.
pub fn lifecycle_by(state: &RunState) -> Lifecycle {
    let held = state.holds().find_map(|hold| match hold {
        Hold::Cancelled => Some(Lifecycle::Cancelled),
        Hold::Ended(end) => Some(Lifecycle::Ended(end)),
        Hold::Halted => Some(Lifecycle::Halted),
        _ => None,
    });
    held.unwrap_or(if state.paused {
        Lifecycle::Paused
    } else if !state.running.is_empty() || !state.finished.is_empty() {
        Lifecycle::Running
    } else if state.queued {
        Lifecycle::Queued
    } else if state.created {
        Lifecycle::Created
    } else {
        Lifecycle::New
    })
}

/// What a wait graph reads of one run state: its gates, questions, stops and prerequisite waits,
/// and whether it is halted, on the judge or at all.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WaitLists {
    /// The keys of the open gates.
    pub gates: Vec<String>,
    /// The keys of the held questions.
    pub questions: Vec<String>,
    /// The ids of the stop-list items the blocked steps stopped on.
    pub stops: Vec<String>,
    /// Whether the run is halted on the judge.
    pub judge_halt: bool,
    /// Whether the run is halted.
    pub halted: bool,
    /// The prerequisite waits.
    pub prereqs: Vec<WaitPrereq>,
}

/// One prerequisite wait of [`WaitLists`]: its target and what the log last said of why it cannot
/// arrive.
#[derive(Debug, Clone, PartialEq)]
pub struct WaitPrereq {
    /// The task the step waits on.
    pub target: String,
    /// The wait's last `PrereqCannotArrive`, if any.
    pub cannot: Option<CannotArrive>,
}

/// The wait lists of a run, gathered from its holds.
pub fn wait_lists_by(state: &RunState) -> WaitLists {
    let mut lists = WaitLists::default();
    for hold in state.holds() {
        match hold {
            Hold::Gate(key, _) => lists.gates.push(key.to_string()),
            Hold::Question(key, _) => lists.questions.push(key.to_string()),
            Hold::Blocked(_, stop) => lists.stops.push(stop.id.clone()),
            Hold::JudgeHalt(_) => lists.judge_halt = true,
            Hold::Halted => lists.halted = true,
            Hold::Prereq(key, wait) => lists.prereqs.push(WaitPrereq {
                target: wait.target.clone(),
                cannot: state.prereq_cannot_arrive.get(key).cloned(),
            }),
            _ => {}
        }
    }
    lists
}
