//! Test mode and scripted agent nodes in the runtime.
//!
//! A test-mode run ([`Runtime::set_test_mode`], else its binding's facts) refuses everything that
//! would leave the machine and records each refusal as `TestModeRefused` in its log:
//! - a `merge` program node merges nothing: its try succeeds with `{ result = "merged",
//!   bongos_test_mode = true }` and the graph goes on (`merge`); the marker is an engine-owned
//!   field, so no output schema rejects it and nothing routes on it;
//! - a `group-update` program node fetches, merges and pushes nothing: its try succeeds with
//!   `{ result = "up-to-date", bongos_test_mode = true }` (`group-update`);
//! - a `land-group` program node fetches, merges and pushes nothing: its try succeeds with
//!   `{ result = "landed", group_branch = "test-mode", bongos_test_mode = true }` (`land-group`);
//! - a `group-give-back` program node lands and pushes nothing: its try succeeds with
//!   `{ result = "up-to-date", bongos_test_mode = true }` (`group-give-back`);
//! - a `group-finish-guard` program node fetches and reads nothing: its try succeeds with
//!   `{ result = "passed", bongos_test_mode = true }` (`group-finish-guard`);
//! - a `wait` on `pr_merged`, `ci_green` or `deploy` runs nothing and is satisfied
//!   (`wait:<condition>`); a `command` wait runs its command unless one of the test-mode rules
//!   refuses it, when it is recorded under the rule's id and satisfied without running; with no
//!   test-mode rules loaded no command wait runs (`no-test-mode-rules`);
//! - a program node's network denial is recorded (`network`) and still fails the node;
//! - each call the test-mode tool-call rules refused in an agent step is recorded under the
//!   rule's id ([`Runtime::set_test_mode_rules`]);
//! - a `graph_edits` field is refused (`graph-edits`) and fails the try: a test run lands nothing.
//!
//! Scripted nodes ([`Runtime::set_script`]): a try of an agent node with a script finishes at
//! once with the script's next result, checked against the node's output, and runs no process,
//! so it holds no session slot. A node with no result left fails `node output invalid`. Agent
//! nodes with no script run as any other, but in a test-mode run with no test-mode rules loaded
//! they fail `permission denied` without starting (a run resumed, retried, restarted or reloaded
//! while the rules are missing).

use std::collections::VecDeque;

use bongos_unattended_model::enforcement::Tally;
use bongos_unattended_model::policy::{self, Decision, Rule, Rules, ToolCall};
use bongos_workflow_model::definition::{Node, NodeKind};
use bongos_workflow_model::{Event, Failure, FailureReason, NodeKey, schema};
use serde_json::{Value, json};

use super::{Finish, Runner, Runtime};
use crate::builtin_group_give_back::GROUP_GIVE_BACK_USE;
use crate::builtin_group_guard::GROUP_FINISH_GUARD_USE;
use crate::builtin_group_update::GROUP_UPDATE_USE;
use crate::builtin_land_group::LAND_GROUP_USE;
use crate::builtin_publish::{GroupLanding, PUBLISH_USE, finished_group_branch, group_landing};
use crate::builtin_wait::{SATISFIED, WaitCondition};
use crate::merge_repos::MERGE_USE;
use crate::runtime::RunBinding;

/// `what` of a refused merge.
pub const MERGE: &str = "merge";
/// `what` of a refused publish.
pub const PUBLISH: &str = "publish";
/// `what` of a refused group branch update.
pub const GROUP_UPDATE: &str = "group-update";
/// `what` of a refused landing on a group branch.
pub const LAND_GROUP: &str = "land-group";
/// `what` of a refused give-back of a group run.
pub const GROUP_GIVE_BACK: &str = "group-give-back";
/// `what` of a skipped finish guard of a group run.
pub const GROUP_FINISH_GUARD: &str = "group-finish-guard";
/// `what` of a refused network connection of a program node.
pub const NETWORK: &str = "network";
/// `what` of refused graph edits.
pub const GRAPH_EDITS: &str = "graph-edits";
/// The prefix of `what` for a refused wait: `wait:<condition>`.
pub const WAIT_PREFIX: &str = "wait:";
/// `what` of a `command` wait not run because no test-mode rules are loaded.
pub const NO_RULES: &str = "no-test-mode-rules";

/// The `use` of the `wait` built-in.
const WAIT_USE: &str = "wait";

/// How a try that runs no process ends.
enum Shortcut {
    /// Refused by test mode: recorded as `what` with `detail`, then succeeded with `result`.
    Refused {
        what: String,
        detail: String,
        result: Value,
    },
    /// A scripted result, or why there is none.
    Scripted(Result<Value, Failure>),
}

impl<R: Runner> Runtime<R> {
    /// Records whether run `id` is a test-mode run, over what its binding says.
    pub fn set_test_mode(&mut self, id: &str, test_mode: bool) {
        if let Some(index) = self.find(id) {
            self.runs[index].test_mode = Some(test_mode);
        }
    }

    /// Whether run `id` is a test-mode run; `false` for a run that is not loaded.
    pub fn is_test_mode(&self, id: &str) -> bool {
        self.find(id).is_some_and(|index| self.run_test_mode(index))
    }

    /// Whether run `index` is a test-mode run: what [`Runtime::set_test_mode`] said, else its
    /// binding's facts; an unbound run is not.
    pub(super) fn run_test_mode(&self, index: usize) -> bool {
        let run = &self.runs[index];
        run.test_mode.unwrap_or_else(|| {
            run.binding
                .as_ref()
                .is_some_and(|binding| binding.setup.facts.test_mode)
        })
    }

    /// The tool-call rules test-mode runs get: a refusal under one of them is recorded as
    /// `TestModeRefused` with the rule's id, and a `command` wait they refuse never runs.
    pub fn set_test_mode_rules(&mut self, rules: Vec<Rule>) {
        self.test_mode_rules = rules;
    }

    pub fn test_mode_rules(&self) -> &[Rule] {
        &self.test_mode_rules
    }

    /// Scripts the agent node `node` of run `id`: its tries finish, in order, with `results`,
    /// with no process and no session. Replaces an earlier script of the node.
    pub fn set_script(&mut self, id: &str, node: &str, results: Vec<Value>) {
        if let Some(index) = self.find(id) {
            self.runs[index]
                .scripts
                .insert(node.to_string(), VecDeque::from(results));
        }
    }

    /// Ends the try of `key` that is starting without any process when it is scripted or test
    /// mode refuses it: appends its start (pid 0), the refusal and its finish. Whether it did.
    pub(super) fn finish_without_process(&mut self, index: usize, key: &NodeKey) -> bool {
        let test_mode = self.run_test_mode(index);
        let rules = &self.test_mode_rules;
        let run = &mut self.runs[index];
        let Some(node) = run.definition.node(&key.node) else {
            return false;
        };
        let shortcut = match node.kind.value {
            NodeKind::Agent => match run.scripts.get_mut(&key.node) {
                Some(script) => Shortcut::Scripted(match script.pop_front() {
                    Some(value) => scripted_result(node, key, value),
                    None => Err(Failure::new(
                        FailureReason::NodeOutputInvalid,
                        Some(key.clone()),
                        format!("the script of node '{}' has no result left", key.node),
                    )),
                }),
                // Fail closed: with no test-mode rules its tool calls would be refused nothing,
                // so a live agent of a test run never starts, however the run got here.
                None if test_mode && rules.is_empty() => Shortcut::Scripted(Err(Failure::new(
                    FailureReason::PermissionDenied,
                    Some(key.clone()),
                    format!(
                        "test-mode rules are not loaded, so agent node '{}' of a test run was \
                         not started",
                        key.node
                    ),
                ))),
                None => return false,
            },
            NodeKind::Program if test_mode => {
                match program_refusal(node, rules, run.binding.as_ref()) {
                    Some(shortcut) => shortcut,
                    None => return false,
                }
            }
            _ => return false,
        };
        let try_number = run.next_try(key);
        run.append(Event::NodeStarted {
            key: key.clone(),
            try_number,
            pid: 0,
            pid_start_time: 0,
        });
        let outcome = match shortcut {
            Shortcut::Refused {
                what,
                detail,
                result,
            } => {
                log::info!(
                    "workflows: test run {} refused {what} at {key}: {detail}",
                    run.id
                );
                run.append(Event::TestModeRefused {
                    key: key.clone(),
                    what,
                    detail,
                });
                Ok(result)
            }
            Shortcut::Scripted(outcome) => outcome,
        };
        let id = run.id.clone();
        self.admission_finished(&id, key);
        let finish = Finish {
            outcome,
            ..Finish::ok(id, key.clone(), try_number, Value::Null)
        };
        self.finish_try(index, finish);
        true
    }
}

/// The result of the refused `publish`: like the real one, a task in a branch group has a `target`
/// by its landing (the group's or its project's, else direct, as test mode reads no settings), so
/// a group leaf never reaches the rebase.
pub(crate) fn publish_result(binding: Option<&RunBinding>, with: &toml::Table) -> Value {
    let mut result = json!({
        "pr": "https://example.invalid/test-mode/pull/0",
        "bongos_test_mode": true
    });
    // A group's own finish opens its pull request into the default branch: `pr` alone.
    if binding.is_some_and(|binding| finished_group_branch(binding, with).is_some()) {
        return result;
    }
    match binding.and_then(|binding| group_landing(binding, false)) {
        Some(GroupLanding::Direct) => {
            result["pr"] = json!("");
            result["target"] = json!("direct");
        }
        Some(GroupLanding::PullRequest(_)) => result["target"] = json!("group"),
        None => {}
    }
    result
}

/// A scripted result of `node`, checked against its output.
fn scripted_result(node: &Node, key: &NodeKey, value: Value) -> Result<Value, Failure> {
    match schema::validate(&node.schema, &value) {
        Ok(()) => Ok(value),
        Err(errors) => Err(Failure::new(
            FailureReason::NodeOutputInvalid,
            Some(key.clone()),
            format!(
                "a scripted result does not match the output: {}",
                schema::format_errors(&errors)
            ),
        )),
    }
}

/// What test mode does instead of running the program node `node`: `None` when it runs.
fn program_refusal(node: &Node, rules: &[Rule], binding: Option<&RunBinding>) -> Option<Shortcut> {
    let used = node.use_node.as_ref()?.value.as_str();
    if used == MERGE_USE {
        return Some(Shortcut::Refused {
            what: MERGE.to_string(),
            detail: "the run branch was not merged".to_string(),
            result: json!({ "result": "merged", "bongos_test_mode": true }),
        });
    }
    if used == PUBLISH_USE {
        return Some(Shortcut::Refused {
            what: PUBLISH.to_string(),
            detail: "the branch was not pushed and no pull request was opened".to_string(),
            result: publish_result(binding, &node.with),
        });
    }
    if used == GROUP_UPDATE_USE {
        return Some(Shortcut::Refused {
            what: GROUP_UPDATE.to_string(),
            detail: "the group branch was not fetched, merged or pushed".to_string(),
            result: json!({ "result": "up-to-date", "bongos_test_mode": true }),
        });
    }
    if used == LAND_GROUP_USE {
        return Some(Shortcut::Refused {
            what: LAND_GROUP.to_string(),
            detail: "the branch was not merged into the group branch".to_string(),
            result: json!({
                "result": "landed",
                "group_branch": "test-mode",
                "bongos_test_mode": true
            }),
        });
    }
    if used == GROUP_GIVE_BACK_USE {
        return Some(Shortcut::Refused {
            what: GROUP_GIVE_BACK.to_string(),
            detail: "the run branch was not landed on the group branch or pushed".to_string(),
            result: json!({ "result": "up-to-date", "bongos_test_mode": true }),
        });
    }
    if used == GROUP_FINISH_GUARD_USE {
        return Some(Shortcut::Refused {
            what: GROUP_FINISH_GUARD.to_string(),
            detail: "the group branch was not fetched and the steps were not read".to_string(),
            // `head` is required text: no head was fetched, so it is empty.
            result: json!({ "result": "passed", "head": "", "bongos_test_mode": true }),
        });
    }
    if used != WAIT_USE {
        return None;
    }
    let condition_text = node
        .with
        .get("condition")
        .and_then(toml::Value::as_str)
        .unwrap_or_default();
    let satisfied = json!({ "result": SATISFIED, "bongos_test_mode": true });
    match WaitCondition::parse(condition_text)? {
        WaitCondition::Command => {
            let argv: Vec<String> = node
                .with
                .get("command")
                .and_then(toml::Value::as_array)?
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect();
            let command = command_text(&argv);
            // Fail closed: with no rules loaded nothing says the command stays on the machine.
            let (rule, message) = if rules.is_empty() {
                (
                    NO_RULES.to_string(),
                    "no test-mode rules are loaded".to_string(),
                )
            } else {
                command_refusal(rules, &command)?
            };
            Some(Shortcut::Refused {
                what: rule,
                detail: format!("wait command `{command}` not run: {message}"),
                result: satisfied,
            })
        }
        WaitCondition::PrMerged | WaitCondition::CiGreen | WaitCondition::Deploy => {
            Some(Shortcut::Refused {
                what: format!("{WAIT_PREFIX}{condition_text}"),
                detail: "nothing was asked of the forge or the deploy".to_string(),
                result: satisfied,
            })
        }
    }
}

/// `argv` as one shell command line, each word quoted when it needs it.
pub fn command_text(argv: &[String]) -> String {
    argv.iter()
        .map(|word| {
            let plain = !word.is_empty()
                && word
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./=:@,+%".contains(c));
            if plain {
                word.clone()
            } else {
                format!("'{}'", word.replace('\'', r"'\''"))
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The rule of `rules` that refuses (or stops) the shell command `command`, with its message;
/// `None` when they let it run.
pub fn command_refusal(rules: &[Rule], command: &str) -> Option<(String, String)> {
    match policy::decide(&Rules::plain(rules), &ToolCall::bash(command)) {
        Decision::Refuse { rule, message } | Decision::AskOnce { rule, message } => {
            Some((rule, message))
        }
        Decision::Stop { rule, item } => Some((rule, item)),
        Decision::Allow | Decision::Count { .. } => None,
    }
}

/// The denial of a network connection a program node's try failed with (`PermissionDenied`
/// naming `network <address>`), as its detail.
pub fn network_denial(failure: &Failure) -> Option<String> {
    (failure.reason == FailureReason::PermissionDenied && failure.detail.starts_with("network "))
        .then(|| failure.detail.clone())
}

/// The `TestModeRefused` events of a finished try of `key` in a test-mode run: its network
/// denial, then each test-mode rule (`rules`) that refused a call in the try's policy tally.
pub fn finish_refusals(
    key: &NodeKey,
    network: Option<&String>,
    tally: Option<&Tally>,
    rules: &[Rule],
) -> Vec<Event> {
    let mut events = Vec::new();
    if let Some(detail) = network {
        events.push(Event::TestModeRefused {
            key: key.clone(),
            what: NETWORK.to_string(),
            detail: detail.clone(),
        });
    }
    for (rule, count) in tally.map(|tally| &tally.by_rule).into_iter().flatten() {
        let refused = count.refused + count.stopped;
        if refused == 0 || !rules.iter().any(|known| &known.id == rule) {
            continue;
        }
        events.push(Event::TestModeRefused {
            key: key.clone(),
            what: rule.clone(),
            detail: format!(
                "{refused} tool call{} refused by the test-mode policy",
                if refused == 1 { "" } else { "s" }
            ),
        });
    }
    events
}
