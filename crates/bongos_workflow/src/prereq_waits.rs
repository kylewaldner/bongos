//! The engine's side of prerequisite waits (feature 53): while `unattended_runs.enabled` is on, a
//! step whose result reports a prerequisite (`bongos_prerequisite`) parks with no process, no
//! session and no run slot instead of going on ([`crate::runtime::Runtime::record_prereq_waits`],
//! at every publish). It is not a failure: nothing is retried and `retries` is not counted.
//!
//! Another crate decides when the target arrives and calls
//! [`WorkflowEngine::clear_prereq_wait`]; the step then resumes its agent session told the text
//! it is given (or reruns with it under "Prerequisite reached:"), and a program node reruns from
//! its start. [`PrereqGoals`] names a target in the wait as it starts; with none set the wait
//! names the target by its id. That crate also records a target that cannot arrive
//! ([`WorkflowEngine::record_prereq_cannot_arrive`]; the step stays parked) and a person's answer
//! ([`WorkflowEngine::answer_prereq_wait`], which clears the wait `by: Person`).

use std::rc::Rc;

use bongos_workflow_model::{CannotArrive, NodeKey, PrereqCleared, PrereqReport, PrereqWait};
use gpui::App;

use crate::WorkflowEngine;
use crate::extensions::EngineExtensions;
use crate::lifecycle::{Refusal, RunId};

type GoalOf = Rc<dyn Fn(&str, &PrereqReport, &App) -> String>;

/// Names the target of a prerequisite as the wait starts: its goal (and the todo's name), empty
/// when it is not found. Called with the engine locked, so it may not lock the engine. Held by
/// [`EngineExtensions::prereq_goals`].
pub struct PrereqGoals;

impl PrereqGoals {
    pub fn set(goal_of: impl Fn(&str, &PrereqReport, &App) -> String + 'static, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| {
            extensions.prereq_goals.set(Rc::new(goal_of))
        });
    }

    pub(crate) fn get(cx: &App) -> Option<GoalOf> {
        EngineExtensions::try_read(cx)?.prereq_goals.get()
    }
}

impl WorkflowEngine {
    /// The open prerequisite waits of `run`, by key; empty for a run not loaded here.
    pub fn prereq_waits(&self, run: &RunId) -> Vec<(NodeKey, PrereqWait)> {
        self.lifecycle()
            .state(run)
            .map(|state| {
                state
                    .prereq_waits
                    .iter()
                    .map(|(key, wait)| (key.clone(), wait.clone()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Ends `run`'s prerequisite wait at `key` because its target arrived: the key resumes its
    /// session told `text`, or reruns with `text` under "Prerequisite reached:" when it cannot;
    /// a program node reruns from its start. Refused when there is no such wait, so a second
    /// clear never reruns the key twice.
    pub fn clear_prereq_wait(
        &self,
        run: &RunId,
        key: &NodeKey,
        text: &str,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.clear_prereq_wait(run, key, text)
        })
    }

    /// Records that the prerequisite `run` waits on at `key` cannot arrive, for `why`: appends
    /// `PrereqCannotArrive` unless the log's last one for this wait says the same. Whether it
    /// appended. The step stays parked. Refused when there is no such wait.
    pub fn record_prereq_cannot_arrive(
        &self,
        run: &RunId,
        key: &NodeKey,
        why: &CannotArrive,
        cx: &mut App,
    ) -> Result<bool, Refusal> {
        self.act(cx, |lifecycle, _| {
            lifecycle.record_prereq_cannot_arrive(run, key, why)
        })
    }

    /// A person (`by`) answers `run`'s prerequisite wait at `key` with `text`: the wait clears
    /// `by: Person` and the key resumes its session told `text` (or reruns with it under
    /// "Answered:"). Refused when there is no such wait.
    pub fn answer_prereq_wait(
        &self,
        run: &RunId,
        key: &NodeKey,
        by: &str,
        text: &str,
        cx: &mut App,
    ) -> Result<(), Refusal> {
        let cleared = PrereqCleared::Person {
            by: by.to_string(),
            answer: text.to_string(),
        };
        self.act(cx, |lifecycle, _| {
            lifecycle.clear_prereq_wait_by(run, key, cleared, text)
        })
    }
}
