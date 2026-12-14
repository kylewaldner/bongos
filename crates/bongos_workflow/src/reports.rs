//! What the engine does with the engine-owned fields of an agent's result and with the stops of
//! unattended runs (feature 53, D9 and D10), while `unattended_runs.enabled` is on.
//!
//! - `bongos_question`: in an unattended run with policy `default`, a decision whose default is
//!   the recommended option (else the first); the key then resumes its session told to take it,
//!   at most `unattended.max_questions_per_node` times per node. With no default, or past that
//!   bound, the step stops. In an attended run, or with policy `ask`, the question is held for a
//!   person with no process and no session.
//! - `bongos_decisions`: in an unattended run with policy `default`, each entry is a decision.
//! - `bongos_stop`: the step stops on the reported item (`secret` for a missing secret).
//! - A stop of the tool-call policy hook (a secret pattern in a command or a written file, or a
//!   `stop` rule) stops the step on `secret`, naming the pattern, never its value.
//! - In an unattended run: more deleted files than the task allows stops the step (`deletions`),
//!   `permission denied` stops it (`permission-no-route`, quoting the denial) while that item is on
//!   the list, and the start of fix round `unattended.max_fix_rounds + 1` stops it
//!   (`fix-rounds`).
//!
//! A stop is a `Blocked` event: the step ends blocked, not failed, and waits for a person.

use bongos_unattended_model::stop_list::{
    self, DELETIONS, FIX_ROUNDS, PERMISSION_NO_ROUTE, QUESTION_WITH_NO_DEFAULT, StopList,
    TOO_MANY_QUESTIONS,
};
use bongos_workflow_model::definition::{NodeKind, Target};
use bongos_workflow_model::{
    DecisionEntry, Definition, Event, FailureReason, NodeKey, Question, RunState,
    record::FinishedNode,
};
use serde_json::Value;

/// The engine-owned fields read here.
pub const QUESTION_FIELD: &str = "bongos_question";
pub const DECISIONS_FIELD: &str = "bongos_decisions";
pub const STOP_FIELD: &str = "bongos_stop";

/// The `unattended.*` values the engine acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnattendedRules {
    /// `unattended.policy = "ask"`: an unattended run's questions are held for a person too.
    pub ask: bool,
    pub max_questions_per_node: u32,
    pub max_fix_rounds: u32,
    pub max_deletions: u32,
    pub stop_list: StopList,
}

impl Default for UnattendedRules {
    fn default() -> Self {
        Self {
            ask: false,
            max_questions_per_node: 5,
            max_fix_rounds: 2,
            max_deletions: 20,
            stop_list: StopList::shipped(),
        }
    }
}

/// The files an agent's try left deleted in its tree against the run's start, and what the task
/// allows (`max_deletions` in its `task.toml`) when it says.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Deletions {
    pub count: u32,
    pub allowed: Option<u32>,
}

/// What the run is and what it was told, for [`finish_events`].
pub struct FinishFacts<'a> {
    pub definition: &'a Definition,
    pub state: &'a RunState,
    pub unattended: bool,
    pub rules: &'a UnattendedRules,
    pub deletions: Option<Deletions>,
    /// The stop the tool-call policy hook made in the finished try (a secret pattern or a
    /// `stop` rule), never a matched value.
    pub policy_stop: Option<String>,
}

/// The events that follow the finish `finished` of `key` (already in `facts.state`): a question
/// held, decisions recorded, or a stop. `new_id` names each decision.
pub fn finish_events(
    facts: &FinishFacts<'_>,
    finished: &FinishedNode,
    new_id: &mut dyn FnMut() -> String,
) -> Vec<Event> {
    let key = &finished.key;
    let state = facts.state;
    let rules = facts.rules;
    let blocked = |id: &str, detail: String| {
        vec![Event::Blocked {
            key: key.clone(),
            stop: rules.stop_list.stop(id, detail),
        }]
    };
    let let_go = state.unblocked.contains(key);
    // The hook's stop belongs to this try alone (each try has its own log), and it ended the
    // session, so the try is blocked whether it finished or failed.
    if let Some(detail) = &facts.policy_stop {
        return blocked(stop_list::SECRET, format!("{}: {detail}", key.node));
    }
    if let Some(failure) = &finished.failure {
        if facts.unattended
            && !let_go
            && failure.reason == FailureReason::PermissionDenied
            && rules.stop_list.contains(PERMISSION_NO_ROUTE)
        {
            let denial = if failure.detail.starts_with("permission denied") {
                failure.detail.clone()
            } else {
                format!("permission denied: {}", failure.detail)
            };
            return blocked(PERMISSION_NO_ROUTE, format!("{}: \"{denial}\"", key.node));
        }
        return Vec::new();
    }
    let is_agent = facts
        .definition
        .node(&key.node)
        .is_some_and(|node| node.kind.value == NodeKind::Agent);
    let Some(result) = finished.result.as_ref().filter(|_| is_agent) else {
        return Vec::new();
    };
    if let Some(stop) = result.get(STOP_FIELD).filter(|stop| stop.is_object()) {
        let text = |field: &str| {
            stop.get(field)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim()
                .to_string()
        };
        let item = text("item");
        let item = if item.is_empty() {
            stop_list::SECRET.to_string()
        } else {
            item
        };
        return blocked(&item, text("detail"));
    }
    if facts.unattended
        && !let_go
        && let Some(deletions) = facts.deletions
    {
        let allowed = deletions.allowed.unwrap_or(rules.max_deletions);
        if deletions.count > allowed {
            return blocked(
                DELETIONS,
                format!(
                    "{}: deleted {} files, plan allows {allowed}",
                    key.node, deletions.count
                ),
            );
        }
    }
    let decides = facts.unattended && !rules.ask;
    let mut events = Vec::new();
    if decides && let Some(entries) = result.get(DECISIONS_FIELD) {
        for decision in DecisionEntry::list_from_value(entries) {
            events.push(Event::DecisionRecorded {
                key: key.clone(),
                decision_id: new_id(),
                decision,
                resumes: false,
            });
        }
    }
    let Some(question) = result.get(QUESTION_FIELD).and_then(Question::from_value) else {
        return events;
    };
    if !decides {
        events.push(Event::QuestionHeld {
            key: key.clone(),
            question,
        });
        return events;
    }
    let asked = state
        .question_decisions
        .get(&key.node)
        .copied()
        .unwrap_or(0);
    if asked >= rules.max_questions_per_node {
        events.extend(blocked(
            TOO_MANY_QUESTIONS,
            format!(
                "{} asked more than {} questions; the last: {}",
                key.node, rules.max_questions_per_node, question.question
            ),
        ));
        return events;
    }
    let Some(default) = question.default_option().map(str::to_string) else {
        events.extend(blocked(
            QUESTION_WITH_NO_DEFAULT,
            format!("question with no default: {}", question.question),
        ));
        return events;
    };
    events.push(Event::DecisionRecorded {
        key: key.clone(),
        decision_id: new_id(),
        decision: DecisionEntry {
            question: question.question,
            options: question.options,
            default,
            why: question.why,
        },
        resumes: true,
    });
    events
}

/// The stop that replaces the start of `key` in an unattended run: its pass is past
/// `unattended.max_fix_rounds` and its node is the target of a bounded route (`max_passes`), so
/// this start would be fix round `max_fix_rounds + 1`. The stop names the node and the last two
/// results of the node whose result routed back to it.
pub fn fix_round_stop(
    definition: &Definition,
    state: &RunState,
    key: &NodeKey,
    rules: &UnattendedRules,
) -> Option<Event> {
    if key.pass <= rules.max_fix_rounds || state.unblocked.contains(key) {
        return None;
    }
    let from = definition.nodes.iter().find(|node| {
        node.routes.iter().any(|route| {
            route.max_passes.is_some()
                && matches!(&route.to, Some(Target::One(target)) if *target == key.node)
        })
    })?;
    let results: Vec<String> = state
        .finished
        .iter()
        .rev()
        .filter(|finished| finished.key.node == from.name && finished.key.branch == key.branch)
        .take(2)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|finished| {
            let said = match (&finished.result, &finished.failure) {
                (Some(result), _) => short(&result.to_string()),
                (None, Some(failure)) => short(&failure.detail),
                (None, None) => String::new(),
            };
            format!("{}: {said}", finished.key)
        })
        .collect();
    let detail = format!(
        "{} would start fix round {} after {}",
        key.node,
        key.pass,
        if results.is_empty() {
            from.name.clone()
        } else {
            results.join("; ")
        }
    );
    Some(Event::Blocked {
        key: key.clone(),
        stop: rules.stop_list.stop(FIX_ROUNDS, detail),
    })
}

/// `text` cut to 200 characters.
fn short(text: &str) -> String {
    const MAX: usize = 200;
    if text.chars().count() <= MAX {
        return text.to_string();
    }
    let mut cut: String = text.chars().take(MAX).collect();
    cut.push('…');
    cut
}

impl crate::WorkflowEngine {
    /// Answers the question held at `key` of `run` with `answer`, as `by`: appends
    /// `QuestionAnswered` and the key resumes its session told "Answer: <answer>", or reruns with
    /// the question and answer under "Answered:" when its session cannot resume. Refused when no
    /// question is held there.
    pub fn answer(
        &self,
        run: &crate::lifecycle::RunId,
        key: &NodeKey,
        answer: &str,
        by: &str,
        cx: &mut gpui::App,
    ) -> Result<(), crate::lifecycle::Refusal> {
        self.act(cx, |lifecycle, _| lifecycle.answer(run, key, answer, by))
    }

    /// Lets the blocked step `key` of `run` go on, as `by`; an `answer` resumes it as an answered
    /// question does. `workflow: cancel` ends a blocked run instead, and `workflow: retry step`
    /// reruns the step from its start. Refused when the step is not blocked.
    pub fn unblock(
        &self,
        run: &crate::lifecycle::RunId,
        key: &NodeKey,
        by: &str,
        answer: Option<&str>,
        cx: &mut gpui::App,
    ) -> Result<(), crate::lifecycle::Refusal> {
        self.refuse_deferred(run, cx)?;
        self.act(cx, |lifecycle, _| lifecycle.unblock(run, key, by, answer))
    }
}
