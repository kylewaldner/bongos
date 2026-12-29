//! How an agent step runs under its tool-call policy, and the proof that it did.
//!
//! - Where a try's policy files are ([`PolicyFiles`]): `policy.json`, which the hook reads, the
//!   CLI settings file holding the `PreToolUse` hook, and `policy.jsonl`, the hook's log.
//! - What refuses a start (fail closed): an extra argument that turns hooks off
//!   ([`disabling_extra_arg`]) under any rule, and a runner that cannot run the hook under a rule
//!   that refuses, asks or stops ([`codex_blocker`]); built-in rules count for both.
//! - The proof at node end ([`prove`]): every `tool_use` of the try's `stream.jsonl` that ran
//!   (any `tool_result` but the CLI's pre-hook rejection answers it, or it has no id to tell)
//!   pairs with a line of `policy.jsonl`, by
//!   `tool_use_id` when the line has one, else by order and tool name. A call that ran with no
//!   line ran without the hook. The lines are summed into a [`Tally`].
//!
//! A rule "is declared" when a project, workflow or node states it; a refusal names a declared
//! rule when one applies, else a built-in one.

use std::collections::BTreeMap;
use std::fs::File;
use std::io::BufRead as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::hook::{HOOK_FLAG, LOG_FILE, LogLine, POLICY_FILE, read_log};
use crate::policy::{Action, Mode, PolicyFile, Rule};

/// The flag that hands the CLI its settings file.
pub const SETTINGS_FLAG: &str = "--settings";

/// The extra arguments that would turn the hook off: `--bare` and `--safe-mode` skip hooks, and a
/// second `--settings` could replace the runner's.
pub const HOOK_DISABLING_FLAGS: [&str; 3] = ["--bare", "--safe-mode", SETTINGS_FLAG];

/// Tools whose `tool_use` is the CLI's own way of handing over the structured result: it runs
/// nothing, and the proof does not ask for a hook line for it.
pub const EXEMPT_TOOLS: [&str; 1] = ["StructuredOutput"];

/// Where the policy files of a try are. `policy.json` is where [`PolicyFiles::location`] says
/// (the seam a sandbox uses to move it out of the agent's reach); the hook's log stays in the try
/// directory, and so does the CLI's settings file, which the runner names.
pub struct PolicyFiles;

impl PolicyFiles {
    /// The `policy.json` the runner writes for the try whose record directory is `try_dir`.
    pub fn location(try_dir: &Path) -> PathBuf {
        try_dir.join(POLICY_FILE)
    }

    /// The hook's log of the try.
    pub fn log(try_dir: &Path) -> PathBuf {
        try_dir.join(LOG_FILE)
    }
}

/// The hook command of a settings file: `<program> --policy-hook <policy.json>`, each part
/// quoted for the shell the CLI runs it with.
pub fn hook_command(program: &Path, policy: &Path) -> String {
    format!(
        "{} {HOOK_FLAG} {}",
        shell_quote(program),
        shell_quote(policy)
    )
}

fn shell_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    shlex::try_quote(&text)
        .map(|quoted| quoted.into_owned())
        .unwrap_or_else(|_| format!("'{}'", text.replace('\'', "'\\''")))
}

/// The flag of the work-ahead hook mode: `bongos --work-ahead-hook <try dir>`.
pub const WORK_AHEAD_HOOK_FLAG: &str = "--work-ahead-hook";

/// The work-ahead hook command of a settings file: `<program> --work-ahead-hook <try dir>`, each
/// part quoted for the shell the CLI runs it with.
pub fn work_ahead_command(program: &Path, try_dir: &Path) -> String {
    format!(
        "{} {WORK_AHEAD_HOOK_FLAG} {}",
        shell_quote(program),
        shell_quote(try_dir)
    )
}

/// The CLI settings that run the policy command before every tool call (matcher `*`) and the
/// work-ahead command before every tool call and when the agent stops, with `disableAllHooks`
/// set false so a user or project setting cannot turn the hooks off. A `None` leaves its entries
/// out; with no work-ahead command the file is the policy's alone.
pub fn settings_json(policy: Option<&str>, work_ahead: Option<&str>) -> Value {
    let entry = |command: &str| json!({ "type": "command", "command": command });
    let mut pre_tool_use = Vec::new();
    if let Some(command) = policy {
        pre_tool_use.push(json!({ "matcher": "*", "hooks": [entry(command)] }));
    }
    if let Some(command) = work_ahead {
        pre_tool_use.push(json!({ "matcher": "*", "hooks": [entry(command)] }));
    }
    let mut hooks = serde_json::Map::new();
    hooks.insert("PreToolUse".to_string(), Value::Array(pre_tool_use));
    if let Some(command) = work_ahead {
        hooks.insert("Stop".to_string(), json!([{ "hooks": [entry(command)] }]));
    }
    json!({ "disableAllHooks": false, "hooks": hooks })
}

/// Writes the policy files of a try: `file` at [`PolicyFiles::location`] (its log set to the try
/// directory's `policy.jsonl`) and, at `settings`, the CLI settings file whose hook runs
/// `program` (the file the runner passes with `--settings`). Returns the runner's record of the
/// start, which the proof at node end checks the files against.
pub fn write_try_files(
    try_dir: &Path,
    file: &PolicyFile,
    program: &Path,
    settings: &Path,
) -> std::io::Result<PolicyStart> {
    write_policy_files(try_dir, file, program, None, settings)
}

/// [`write_try_files`], the settings file also holding the work-ahead hook entries when
/// `work_ahead` names the program that runs them.
pub fn write_policy_files(
    try_dir: &Path,
    file: &PolicyFile,
    program: &Path,
    work_ahead: Option<&Path>,
    settings: &Path,
) -> std::io::Result<PolicyStart> {
    let location = PolicyFiles::location(try_dir);
    if let Some(parent) = location.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut file = file.clone();
    let log = PolicyFiles::log(try_dir);
    file.log = Some(log.clone());
    let policy = serde_json::to_string_pretty(&file).map_err(std::io::Error::other)?;
    std::fs::write(&location, &policy)?;
    let command = hook_command(program, &location);
    let work_ahead = work_ahead.map(|program| work_ahead_command(program, try_dir));
    let text = serde_json::to_string_pretty(&settings_json(Some(&command), work_ahead.as_deref()))
        .map_err(std::io::Error::other)?;
    std::fs::write(settings, text)?;
    Ok(PolicyStart {
        mode: file.mode,
        log,
        policy,
    })
}

/// Writes the CLI settings file of a try with no policy: only the work-ahead hook entries, run by
/// `program`.
pub fn write_work_ahead_settings(
    try_dir: &Path,
    program: &Path,
    settings: &Path,
) -> std::io::Result<()> {
    let command = work_ahead_command(program, try_dir);
    let text = serde_json::to_string_pretty(&settings_json(None, Some(&command)))
        .map_err(std::io::Error::other)?;
    std::fs::write(settings, text)
}

/// The rules a project, workflow or node declared, in order.
pub fn declared_rules(rules: &[Rule]) -> impl Iterator<Item = &Rule> {
    rules.iter().filter(|rule| !rule.is_built_in())
}

/// The rule a refusal names among those `pick` holds: the first declared one, else the first
/// built-in one.
fn named_rule(rules: &[Rule], pick: impl Fn(&Rule) -> bool) -> Option<&Rule> {
    declared_rules(rules)
        .find(|rule| pick(rule))
        .or_else(|| rules.iter().find(|rule| pick(rule)))
}

/// The first extra argument that would turn the hook off (`--bare`, `--safe-mode`, or a
/// `--settings`, also as `--settings=<value>`).
pub fn disabling_extra_arg(extra_args: &[String]) -> Option<&'static str> {
    extra_args.iter().find_map(|arg| {
        HOOK_DISABLING_FLAGS.iter().copied().find(|flag| {
            arg == flag
                || arg
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('='))
        })
    })
}

/// Why a step under rules in `enforce` mode refuses to start for its extra argument `flag`,
/// naming rule `id`.
pub fn extra_arg_message(flag: &str, id: &str) -> String {
    format!("extra argument {flag} would disable workflow policy `{id}`")
}

/// The refusal of an enforce-mode step whose extra arguments turn the hook off while any rule,
/// built-in or declared, is in force (naming the first declared one, else the first built-in
/// one); `None` when it may start. A step with no rule at all has nothing to disable.
pub fn extra_arg_refusal(rules: &[Rule], mode: Mode, extra_args: &[String]) -> Option<String> {
    if mode != Mode::Enforce {
        return None;
    }
    let rule = named_rule(rules, |_| true)?;
    disabling_extra_arg(extra_args).map(|flag| extra_arg_message(flag, &rule.id))
}

/// The rule a runner with no hook cannot enforce: one that refuses, asks once or stops, built-in
/// rules among them (the first declared one, else the first built-in one). A `count` rule is
/// only not observable there.
pub fn codex_blocker(rules: &[Rule]) -> Option<&Rule> {
    named_rule(rules, |rule| rule.action != Action::Count)
}

/// Why a Codex step refuses to start in `enforce` mode under rule `id`.
pub fn codex_message(id: &str) -> String {
    format!(
        "the codex runner cannot enforce policy `{id}`; run this step on claude or set policy.mode = audit"
    )
}

/// What is said of a declared `count` rule of a Codex step, which does not refuse it.
pub fn not_observable_message(id: &str) -> String {
    format!("policy `{id}` is not observable on codex")
}

/// The refusal of a Codex step: `Some` in `enforce` mode when a rule (built-in `secret-pattern`
/// among them) refuses, asks once or stops.
pub fn codex_refusal(rules: &[Rule], mode: Mode) -> Option<String> {
    if mode != Mode::Enforce {
        return None;
    }
    codex_blocker(rules).map(|rule| codex_message(&rule.id))
}

/// Whether a person's answer to an `ask_once` question allows the rule for the run: it starts
/// with yes (or allow, ok, approve).
pub fn consents(answer: &str) -> bool {
    let first = answer
        .split(|c: char| c.is_whitespace() || c == ',' || c == '.' || c == '!' || c == ':')
        .find(|word| !word.is_empty())
        .unwrap_or_default()
        .to_lowercase();
    matches!(
        first.as_str(),
        "yes" | "y" | "allow" | "allowed" | "ok" | "okay" | "approve" | "approved"
    )
}

// ---------------------------------------------------------------------------------------------
// The proof at node end
// ---------------------------------------------------------------------------------------------

/// One `tool_use` of a try's stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamToolUse {
    pub id: Option<String>,
    pub name: String,
    /// A call of a Task-tool child agent (its event names a parent tool use).
    pub child: bool,
    /// The call ran: the stream answers it with a result, an error result among them (a command
    /// that exits nonzero ran), or it has no id to tell. A call the CLI rejected before its hooks
    /// (an error result starting with `<tool_use_error>`) or one cut off by a kill (no result) did not.
    pub ran: bool,
}

/// The `tool_use` blocks of the assistant events of a stream, in order, each marked `ran` as
/// [`StreamToolUse::ran`] says; lines that are not JSON are skipped. Read
/// line by line, so a long stream is never held whole.
pub fn stream_tool_uses(stream: &Path) -> Vec<StreamToolUse> {
    let Ok(file) = File::open(stream) else {
        return Vec::new();
    };
    let mut uses = Vec::new();
    let mut ran = std::collections::BTreeSet::new();
    let mut reader = std::io::BufReader::new(file);
    let mut buffer = Vec::new();
    loop {
        buffer.clear();
        match reader.read_until(b'\n', &mut buffer) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buffer);
        let Ok(event) = serde_json::from_str::<Value>(line.trim_end()) else {
            continue;
        };
        uses.extend(tool_uses_of_event(&event));
        ran.extend(ran_results_of_event(&event));
    }
    for tool_use in &mut uses {
        // A call with no id cannot be matched to its result: it counts as ran (fail closed).
        tool_use.ran = tool_use.id.as_ref().is_none_or(|id| ran.contains(id));
    }
    uses
}

/// The marker of the CLI's own rejection of a call before its hooks run (an unknown tool,
/// invalid input, an edit of a file not read first): the error result's content holds it.
const PRE_HOOK_REJECTION: &str = "<tool_use_error>";

/// Whether a `tool_result` block says its call ran: any result but an error in the CLI's
/// pre-hook rejection form ([`PRE_HOOK_REJECTION`]). A command that exits nonzero ran.
fn result_ran(block: &Value) -> bool {
    let is_error = block
        .get("is_error")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    if !is_error {
        return true;
    }
    // Only a result that starts with the marker is the CLI's own: a command's output can hold
    // the marker anywhere else, and that call ran.
    let starts_rejected = |text: &str| text.trim_start().starts_with(PRE_HOOK_REJECTION);
    let rejected = match block.get("content") {
        Some(Value::String(text)) => starts_rejected(text),
        Some(Value::Array(parts)) => parts
            .iter()
            .find_map(|part| part.get("text").and_then(Value::as_str))
            .is_some_and(starts_rejected),
        _ => false,
    };
    !rejected
}

/// The `tool_use_id`s of the `tool_result` blocks of a user event whose calls ran
/// ([`result_ran`]).
fn ran_results_of_event(event: &Value) -> Vec<String> {
    if event.get("type").and_then(Value::as_str) != Some("user") {
        return Vec::new();
    }
    event
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .map(|content| {
            content
                .iter()
                .filter(|block| {
                    block.get("type").and_then(Value::as_str) == Some("tool_result")
                        && result_ran(block)
                })
                .filter_map(|block| block.get("tool_use_id").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// The `tool_use` blocks of one assistant event, none marked `ran` yet.
fn tool_uses_of_event(event: &Value) -> Vec<StreamToolUse> {
    if event.get("type").and_then(Value::as_str) != Some("assistant") {
        return Vec::new();
    }
    let child = event
        .get("parent_tool_use_id")
        .is_some_and(|parent| !parent.is_null());
    event
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
        .map(|content| {
            content
                .iter()
                .filter(|block| block.get("type").and_then(Value::as_str) == Some("tool_use"))
                .map(|block| StreamToolUse {
                    id: block.get("id").and_then(Value::as_str).map(str::to_string),
                    name: block
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string(),
                    child,
                    ran: false,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The stream's tool uses that ran ([`StreamToolUse::ran`]) and pair with no line of the hook's
/// log: first by `tool_use_id`, then the rest in order, each with the first later unused line
/// naming the same tool. Exempt tools ([`EXEMPT_TOOLS`]) need no line, and neither does a call
/// that did not run (the CLI rejected it before its hooks, or a kill cut it off). A call with
/// no id pairs only by order and tool name.
pub fn unpaired(uses: &[StreamToolUse], lines: &[LogLine]) -> Vec<StreamToolUse> {
    let mut used = vec![false; lines.len()];
    let mut pending = Vec::new();
    for tool_use in uses {
        if EXEMPT_TOOLS.contains(&tool_use.name.as_str()) {
            continue;
        }
        let by_id = tool_use.id.as_ref().and_then(|id| {
            lines.iter().enumerate().position(|(index, line)| {
                !used[index] && line.tool_use_id.as_deref() == Some(id.as_str())
            })
        });
        match by_id {
            Some(index) => used[index] = true,
            None => pending.push(tool_use),
        }
    }
    let mut missing = Vec::new();
    let mut cursor = 0;
    for tool_use in pending {
        let found = (cursor..lines.len()).find(|index| {
            !used[*index]
                && lines[*index].tool_use_id.is_none()
                && lines[*index].tool == tool_use.name
        });
        match found {
            Some(index) => {
                used[index] = true;
                cursor = index + 1;
            }
            None if tool_use.ran => missing.push(tool_use.clone()),
            None => {}
        }
    }
    missing
}

/// What one rule did in a try.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RuleCount {
    pub refused: u32,
    pub counted: u32,
    pub stopped: u32,
}

/// The hook's lines of a try, summed. In audit mode a line counts what enforce would have done
/// (its `would`), so the numbers show what the policy holds either way.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Tally {
    /// Calls refused, `ask_once` refusals among them.
    pub refused: u32,
    pub counted: u32,
    pub stopped: u32,
    /// The `ask_once` rules that refused a call for want of consent (enforce mode only), in
    /// first-seen order.
    pub asked: Vec<String>,
    pub by_rule: BTreeMap<String, RuleCount>,
}

impl Tally {
    pub fn of(lines: &[LogLine]) -> Self {
        let mut tally = Self::default();
        for line in lines {
            let word = line.would.as_deref().unwrap_or(&line.decision);
            let rule = line.rule.clone().unwrap_or_default();
            let count = tally.by_rule.entry(rule.clone()).or_default();
            match word {
                "refuse" | "ask_once" => {
                    count.refused += 1;
                    tally.refused += 1;
                }
                "count" => {
                    count.counted += 1;
                    tally.counted += 1;
                }
                "stop" => {
                    count.stopped += 1;
                    tally.stopped += 1;
                }
                _ => {}
            }
            if line.decision == "ask_once" && !rule.is_empty() && !tally.asked.contains(&rule) {
                tally.asked.push(rule);
            }
        }
        tally
            .by_rule
            .retain(|_, count| *count != RuleCount::default());
        tally
    }
}

/// What the runner itself recorded when it started a try under a policy ([`write_try_files`]):
/// the mode it wrote, the hook's log and the full text of the `policy.json` it wrote. The proof
/// takes these from the runner, never from the `policy.json` the agent could have rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyStart {
    pub mode: Mode,
    pub log: PathBuf,
    pub policy: String,
}

/// The proof of one try that ran under a policy.
#[derive(Debug, Clone, PartialEq)]
pub struct Proof {
    pub mode: Mode,
    pub tally: Tally,
    /// The tool uses of the stream with no hook line.
    pub unpaired: Vec<StreamToolUse>,
    /// Why the try's `policy.json` cannot be trusted at its end (missing, unreadable, or not
    /// the text the runner wrote); the hook it ran was not the runner's.
    pub file_problem: Option<String>,
}

impl Proof {
    /// The failure detail naming what ran without the hook: a policy file that is not the one
    /// the runner wrote, else the first call with no hook line.
    pub fn unenforced_detail(&self) -> Option<String> {
        if let Some(problem) = &self.file_problem {
            return Some(problem.clone());
        }
        let first = self.unpaired.first()?;
        let child = if first.child { " of a child agent" } else { "" };
        Some(match &first.id {
            Some(id) => format!(
                "tool {}{child} ran with no policy hook line (tool use {id})",
                first.name
            ),
            None => format!("tool {}{child} ran with no policy hook line", first.name),
        })
    }
}

/// The proof of the try the runner started as `start`, whose record directory is `try_dir` and
/// whose stream is `stream`. The mode and the log are the runner's own; `policy.json` is only
/// checked: missing, unreadable or any other text than the runner wrote (rules emptied, another
/// mode), it is a [`Proof::file_problem`].
pub fn prove(start: &PolicyStart, try_dir: &Path, stream: &Path) -> Proof {
    let location = PolicyFiles::location(try_dir);
    let file_problem = match std::fs::read_to_string(&location) {
        Err(error) => Some(format!(
            "the try's policy file {} cannot be read: {error}",
            location.display()
        )),
        Ok(text) if text == start.policy => None,
        Ok(text) => match serde_json::from_str::<PolicyFile>(&text) {
            Err(error) => Some(format!(
                "the try's policy file {} cannot be read: {error}",
                location.display()
            )),
            Ok(file) if file.mode != start.mode => Some(format!(
                "the try's policy file {} was changed to {} mode",
                location.display(),
                file.mode.word()
            )),
            Ok(_) => Some(format!(
                "the try's policy file {} was changed from what the runner wrote",
                location.display()
            )),
        },
    };
    let lines = read_log(&start.log);
    Proof {
        mode: start.mode,
        tally: Tally::of(&lines),
        unpaired: unpaired(&stream_tool_uses(stream), &lines),
        file_problem,
    }
}
