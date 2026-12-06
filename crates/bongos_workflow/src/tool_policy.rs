//! The tool-call policy of an agent step as the runner applies it while `unattended_runs.enabled`
//! is on: the node's effective rules (the project's `policy/` folder, the workflow's `[policy]`,
//! the node's `policy` and the built-in rules), its mode, the run's consents and the secret
//! patterns, compiled into the `policy.json` of each try.
//!
//! A Claude try runs with the `PreToolUse` hook of that file ([`crate::runner_claude`]); a Codex
//! try, which has no hook, refuses to start under a rule it cannot enforce ([`codex_refusal`]).
//! Nothing here is read while the setting is off.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use bongos_unattended_model::enforcement::{self, PolicyFiles, Tally};
use bongos_unattended_model::hook::{LogLine, read_log};
use bongos_unattended_model::node_policy::{node_policy_in, read_folder};
use bongos_unattended_model::policy::{Action, Builtins, Mode, PolicyFile, PolicyFolder, Rule};
use bongos_unattended_model::secrets::PatternList;
use bongos_workflow_model::definition::NodeKind;
use bongos_workflow_model::{Definition, Failure, FailureReason, NodeKey, RunState};

use crate::runtime::{NodeStart, RunBinding};

/// What the runner reads from the app for the tool-call policy.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PolicyInputs {
    /// `unattended_runs.enabled`: while false no step runs under a policy.
    pub enabled: bool,
    /// The app layer of `policy.mode`; `None` leaves it to the project and the workflow.
    pub mode: Option<Mode>,
    /// `project_repository.secret_patterns` and `unattended_runs.unattended.secret_patterns`.
    pub secret_patterns: Vec<PatternList>,
    /// The `definitions/` folder of each run's project, by run id, whose `policy/` files the
    /// run's steps take; a run with no entry (and no project subject) has none.
    pub definitions: BTreeMap<String, PathBuf>,
    /// The program the hook runs (`<program> --policy-hook <policy.json>`); this process's
    /// executable when `None`.
    pub hook_program: Option<PathBuf>,
}

impl PolicyInputs {
    /// The program the hook command runs.
    pub fn hook_program(&self) -> Option<PathBuf> {
        self.hook_program
            .clone()
            .or_else(|| std::env::current_exe().ok())
    }
}

/// The policy one try of a step runs under.
#[derive(Debug, Clone, PartialEq)]
pub struct StepPolicy {
    /// What the try's `policy.json` holds.
    pub file: PolicyFile,
    /// The program the hook command runs; `None` when this process's executable is unknown,
    /// which refuses an enforced start.
    pub hook_program: Option<PathBuf>,
}

impl StepPolicy {
    pub fn rules(&self) -> &[Rule] {
        &self.file.rules
    }

    pub fn mode(&self) -> Mode {
        self.file.mode
    }
}

/// The definitions folder whose `policy/` files the run of `binding` takes.
fn definitions_of(run: &str, binding: &RunBinding, inputs: &PolicyInputs) -> Option<PathBuf> {
    binding
        .setup
        .project
        .as_ref()
        .map(|source| source.definitions.clone())
        .or_else(|| inputs.definitions.get(run).cloned())
}

/// The policy try `node` runs under, for the runner whose own command is `runner_command`;
/// `None` while the policy is off. A policy that cannot be read refuses the start: a step never
/// runs under fewer rules than declared.
pub fn step_policy(
    node: &NodeStart<'_>,
    binding: &RunBinding,
    inputs: &PolicyInputs,
    runner_command: Option<&str>,
) -> Result<Option<StepPolicy>, Failure> {
    if !inputs.enabled {
        return Ok(None);
    }
    let refuse = |detail: String| {
        Failure::new(
            FailureReason::PolicyUnenforced,
            Some(node.key.clone()),
            detail,
        )
    };
    let folder = match definitions_of(node.run, binding, inputs) {
        Some(definitions) => read_folder(&definitions)
            .map_err(|problem| refuse(format!("the project's policy cannot be read: {problem}")))?,
        None => PolicyFolder::default(),
    };
    let unattended = binding.setup.facts.unattended;
    let builtins = Builtins {
        runner_command: runner_command.map(command_name),
        unattended,
        ..Builtins::default()
    };
    let policy = node_policy_in(&folder, node.definition, &node.key.node, &builtins)
        .map_err(|problem| refuse(format!("the step's policy cannot be read: {problem}")))?;
    // Consent belongs to an attended run: an unattended one has nobody to ask.
    let consent = if unattended {
        Vec::new()
    } else {
        node.state.policy_consents.iter().cloned().collect()
    };
    Ok(Some(StepPolicy {
        file: PolicyFile {
            mode: policy.mode(inputs.mode),
            unattended,
            rules: policy.rules,
            consent,
            secret_patterns: inputs.secret_patterns.clone(),
            log: None,
        },
        hook_program: inputs.hook_program(),
    }))
}

/// The program name of a configured command: its first word's basename.
fn command_name(command: &str) -> String {
    let first = command.split_whitespace().next().unwrap_or(command);
    Path::new(first)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| first.to_string())
}

/// The refusal of a Codex try under `policy` (enforce mode and a rule, built-in `secret-pattern`
/// among them, that refuses, asks once or stops); a declared `count` rule is logged as not
/// observable and refuses nothing.
pub fn codex_refusal(node: &NodeStart<'_>, policy: &StepPolicy) -> Option<Failure> {
    for rule in
        enforcement::declared_rules(policy.rules()).filter(|rule| rule.action == Action::Count)
    {
        log::info!(
            "workflows: run {} step {}: {}",
            node.run,
            node.key,
            enforcement::not_observable_message(&rule.id)
        );
    }
    enforcement::codex_refusal(policy.rules(), policy.mode()).map(|detail| {
        Failure::new(
            FailureReason::PolicyUnenforced,
            Some(node.key.clone()),
            detail,
        )
    })
}

// ---------------------------------------------------------------------------------------------
// `workflow: tool policy`
// ---------------------------------------------------------------------------------------------

/// What one try of an agent step left of its policy: the `policy.json` it ran under and the
/// hook's lines.
#[derive(Debug, Clone, PartialEq)]
pub struct PolicyTry {
    pub key: NodeKey,
    pub try_number: u32,
    pub file: Option<PolicyFile>,
    pub lines: Vec<LogLine>,
}

/// The refusals of a run's finished tries as the ledger keeps them, by the text of the node key,
/// as the lines of a `policy.jsonl`.
pub type FinishedRefusals = BTreeMap<String, Vec<LogLine>>;

type RefusalReader = std::rc::Rc<dyn Fn(&str, &gpui::App) -> FinishedRefusals>;

/// Reads the refusals of a run's finished tries from the ledger; set by the unattended runs. Unset,
/// or for a run the ledger does not know, the buffer reads every try's `policy.jsonl`.
#[derive(Clone)]
pub struct LedgerRefusals(RefusalReader);

impl gpui::Global for LedgerRefusals {}

impl LedgerRefusals {
    pub fn set(read: impl Fn(&str, &gpui::App) -> FinishedRefusals + 'static, cx: &mut gpui::App) {
        cx.set_global(Self(std::rc::Rc::new(read)));
    }

    /// The finished refusals of `run`; empty when nothing is set.
    pub fn read(run: &str, cx: &gpui::App) -> FinishedRefusals {
        cx.try_global::<Self>()
            .map(|seam| (seam.0)(run, cx))
            .unwrap_or_default()
    }
}

/// Whether the hook refused (or stopped) the call of `line`, as the ledger keeps refusals.
fn is_refusal(line: &LogLine) -> bool {
    matches!(line.decision.as_str(), "refuse" | "ask_once" | "stop")
}

/// The policy tries of the run whose definition is `definition`, whose state is `state` and whose
/// attempt is at `attempt_dir`: each finished or running try of an agent step, in the order they
/// started, that ran under a policy. (A program's try directory holds a `policy.json` of its own,
/// the sandbox's, which is no tool-call policy.)
///
/// The refusals of a finished try are the ledger's rows (`finished`, which hold each key's
/// refusals across its tries, so they go with the key's last finished try) when it has any for the
/// key, else the try's own `policy.jsonl`; a running try reads its `policy.jsonl`, which the
/// ledger does not have yet. The lines that are no refusal (counted calls, audited ones) always
/// come from `policy.jsonl`.
pub fn read_tries(
    definition: &Definition,
    state: &RunState,
    attempt_dir: &Path,
    finished: &FinishedRefusals,
) -> Vec<PolicyTry> {
    let mut tries = read_policy_files(definition, state, attempt_dir);
    let done: BTreeSet<(&NodeKey, u32)> = state
        .finished
        .iter()
        .map(|entry| (&entry.key, entry.try_number))
        .collect();
    for (key, rows) in finished {
        // The ledger's rows of a key that is running now include its live try's refusals, which
        // its `policy.jsonl` has as well: such a key is read from the files alone.
        if state
            .running
            .keys()
            .any(|running| running.to_string() == *key)
        {
            continue;
        }
        let mine: Vec<usize> = tries
            .iter()
            .enumerate()
            .filter(|(_, entry)| {
                entry.key.to_string() == *key && done.contains(&(&entry.key, entry.try_number))
            })
            .map(|(index, _)| index)
            .collect();
        let Some(&last) = mine.last() else {
            continue;
        };
        for &index in &mine {
            tries[index].lines.retain(|line| !is_refusal(line));
        }
        tries[last].lines.extend(rows.iter().cloned());
    }
    tries
}

fn read_policy_files(
    definition: &Definition,
    state: &RunState,
    attempt_dir: &Path,
) -> Vec<PolicyTry> {
    let is_agent = |key: &NodeKey| {
        definition
            .node(&key.node)
            .is_some_and(|node| node.kind.value == NodeKind::Agent)
    };
    let mut tries: Vec<(NodeKey, u32)> = state
        .finished
        .iter()
        .map(|finished| (finished.key.clone(), finished.try_number))
        .collect();
    tries.extend(
        state
            .running
            .iter()
            .map(|(key, running)| (key.clone(), running.try_number)),
    );
    let mut seen = BTreeSet::new();
    tries
        .into_iter()
        .filter(|entry| is_agent(&entry.0) && seen.insert(entry.clone()))
        .filter_map(|(key, try_number)| {
            let dir = crate::run_view::try_dir(attempt_dir, &key, try_number);
            let text = std::fs::read_to_string(PolicyFiles::location(&dir)).ok()?;
            let file: Option<PolicyFile> = serde_json::from_str(&text).ok();
            let log = file
                .as_ref()
                .and_then(|file| file.log.clone())
                .unwrap_or_else(|| PolicyFiles::log(&dir));
            Some(PolicyTry {
                key,
                try_number,
                file,
                lines: read_log(&log),
            })
        })
        .collect()
}

/// What a rule matches, in a few words.
fn matches_text(rule: &Rule) -> String {
    let matcher = &rule.matcher;
    if let Some(tool) = &matcher.tool {
        return format!("tool {tool}");
    }
    if !matcher.command.is_empty() {
        return format!("command {}", matcher.command.join(", "));
    }
    "secret patterns".to_string()
}

/// The text of `workflow: tool policy` for run `run`: the rules each agent step ran under (its
/// last try's) with their source, every refusal (time, step, tool, redacted command, rule id),
/// the counts of each rule, and each `count` rule as a compliance line.
pub fn report(run: &str, tries: &[PolicyTry]) -> String {
    let mut text = format!("Tool policy of run {run}\n");
    if tries.is_empty() {
        text.push_str("\nNo step of this run ran under a tool-call policy.\n");
        return text;
    }
    text.push_str("\nRules\n");
    let mut last: BTreeMap<&NodeKey, &PolicyTry> = BTreeMap::new();
    for entry in tries {
        last.insert(&entry.key, entry);
    }
    let mut count_rules: Vec<&Rule> = Vec::new();
    for (key, entry) in &last {
        let Some(file) = &entry.file else {
            text.push_str(&format!(
                "  {key} (try {}): its policy file cannot be read\n",
                entry.try_number
            ));
            continue;
        };
        text.push_str(&format!(
            "  {key} (try {}, {}{})\n",
            entry.try_number,
            file.mode.word(),
            if file.unattended { ", unattended" } else { "" }
        ));
        for rule in &file.rules {
            text.push_str(&format!(
                "    {}  {}  {}  [{}]\n",
                rule.id,
                rule.action.word(),
                matches_text(rule),
                rule.source
            ));
            if rule.action == Action::Count && !count_rules.iter().any(|seen| seen.id == rule.id) {
                count_rules.push(rule);
            }
        }
        if !file.consent.is_empty() {
            text.push_str(&format!(
                "    consented for this run: {}\n",
                file.consent.join(", ")
            ));
        }
    }

    text.push_str("\nRefusals\n");
    let mut any = false;
    for entry in tries {
        for line in &entry.lines {
            let word = line.would.as_deref().unwrap_or(&line.decision);
            if !matches!(word, "refuse" | "ask_once" | "stop") {
                continue;
            }
            any = true;
            let audit = if line.would.is_some() {
                " (audit: allowed)"
            } else {
                ""
            };
            text.push_str(&format!(
                "  {}  {}  {}  {}  {}{audit}\n",
                line.at,
                entry.key,
                line.tool,
                if line.command.is_empty() {
                    "-"
                } else {
                    &line.command
                },
                line.rule.as_deref().unwrap_or("-"),
            ));
        }
    }
    if !any {
        text.push_str("  none\n");
    }

    let lines: Vec<LogLine> = tries
        .iter()
        .flat_map(|entry| entry.lines.iter().cloned())
        .collect();
    let tally = Tally::of(&lines);
    text.push_str("\nCounts\n");
    if tally.by_rule.is_empty() {
        text.push_str("  none\n");
    }
    for (rule, count) in &tally.by_rule {
        let mut parts = Vec::new();
        for (n, word) in [
            (count.refused, "refused"),
            (count.counted, "counted"),
            (count.stopped, "stopped"),
        ] {
            if n > 0 {
                parts.push(format!("{word} {n}"));
            }
        }
        text.push_str(&format!("  {rule}: {}\n", parts.join(", ")));
    }
    if !count_rules.is_empty() {
        text.push_str("\nCompliance\n");
        for rule in count_rules {
            let used = tally.by_rule.get(&rule.id).map_or(0, |count| count.counted);
            text.push_str(&format!(
                "  {}: preferred used {used}, refused tool tried {}\n",
                rule.id, tally.refused
            ));
        }
    }
    text
}

#[cfg(test)]
#[path = "tool_policy_tests.rs"]
mod tests;
