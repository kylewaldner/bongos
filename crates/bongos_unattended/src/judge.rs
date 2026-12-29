//! The judge of an unattended run's success end (D11): with `judge` on for the run's workflow
//! (the workflow's `judge = true`, else the setting `unattended_runs.judge`, off by default), once
//! every check before the advance passed, an agent on the lightest routing tier reads the run's
//! final result and the last `unattended_runs.judge_tail_lines` lines of its agents' text (never
//! a tool's input), both with the secret patterns redacted, and answers
//! `{ "verdict": "pass" | "halt", "why": "..." }`, read as any agent result is. It runs through
//! the run's runtime as the run's verification process holding a session slot, so a drain or a
//! quit stops it as it stops a node. A judge that gives no readable verdict records nothing: the
//! run waits on the environment and its checks run again from their start once the wait clears.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use bongos_core::jsonl::{self, Invalid, ReadOptions, TornLast};
use bongos_unattended_model::secrets::{self, PatternList, SecretPatterns};
use bongos_workflow::runner_claude::PASSED_ENV;
use bongos_workflow::{
    JudgeStep, ProcessOutput, ProcessRequest, RunEndChecks, RunJudge, RunRef, WorkflowEngine,
};
use bongos_workflow_model::{
    Failure, FailureClass, FailureReason, JudgeVerdict, NodeKey, RunState, result,
};
use gpui::{App, AppContext as _, Task};
use serde_json::Value;
use settings::Settings as _;

use crate::UnattendedRunsSettings;

/// The file the judge's prompt is written to, in the attempt's directory; the judge reads it on
/// its standard input.
pub const PROMPT_FILE: &str = "judge-prompt.md";

/// The name of the environment wait of a judge that gave no verdict.
pub const JUDGE_NO_VERDICT: &str = "judge gave no verdict";

/// Whether a judge reads a run of a workflow whose `judge` is `workflow`: the workflow decides
/// when it says, else the user setting.
pub fn judge_on(workflow: Option<bool>, setting: bool) -> bool {
    workflow.unwrap_or(setting)
}

/// The final result of the run: the result of the last node try that finished with one.
pub fn final_result(state: &RunState) -> Option<&Value> {
    state
        .finished
        .iter()
        .rev()
        .filter(|finished| !finished.key.is_verify())
        .find_map(|finished| finished.result.as_ref())
}

/// The `text` blocks of one `stream.jsonl` line when it is an assistant message (none otherwise);
/// a line that is not JSON is an error, which the reader skips.
fn assistant_texts(line: &str) -> Result<Vec<String>, String> {
    let event: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
    if event.get("type").and_then(Value::as_str) != Some("assistant") {
        return Ok(Vec::new());
    }
    let Some(blocks) = event
        .get("message")
        .and_then(|message| message.get("content"))
        .and_then(Value::as_array)
    else {
        return Ok(Vec::new());
    };
    Ok(blocks
        .iter()
        .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|block| block.get("text").and_then(Value::as_str))
        .map(str::to_string)
        .collect())
}

/// The last `lines` lines of the text the agents wrote in `sessions` (their `stream.jsonl`, in
/// order): only the `text` blocks of assistant messages, never a tool's input or output.
pub fn text_tail(sessions: &[PathBuf], lines: usize) -> Vec<String> {
    let mut tail: VecDeque<String> = VecDeque::new();
    if lines == 0 {
        return Vec::new();
    }
    for session in sessions {
        let options = ReadOptions {
            invalid: Invalid::Skip,
            torn_last: TornLast::Skip,
        };
        // A file that cannot be read is left out.
        // Each event is reduced to the text of its assistant text blocks as it is read.
        let Ok(read) = jsonl::read_all_with(session, options, assistant_texts) else {
            continue;
        };
        for text in read.items.into_iter().flatten() {
            for text_line in text.lines() {
                if tail.len() == lines {
                    tail.pop_front();
                }
                tail.push_back(text_line.to_string());
            }
        }
    }
    tail.into()
}

/// The judge's prompt: what it decides and how it answers, then the run's final result and the
/// tail of its text, each with every secret pattern's match redacted.
pub fn judge_prompt(result: Option<&Value>, tail: &[String], patterns: &SecretPatterns) -> String {
    let result = result
        .and_then(|result| serde_json::to_string_pretty(result).ok())
        .unwrap_or_else(|| "(no result)".to_string());
    let tail = if tail.is_empty() {
        "(no text)".to_string()
    } else {
        tail.join("\n")
    };
    let result = secrets::redact(&result, patterns);
    let tail = secrets::redact(&tail, patterns);
    let fence = "~".repeat(fence_len(&[&result, &tail]));
    format!(
        "You judge the end of an unattended run whose deterministic checks all passed. Read its \
         final result and the end of what its agents wrote, and decide whether a person should \
         look before the run's work counts as done. Answer \"halt\" when the text contradicts \
         the result, admits work left undone or a failure, or claims what it did not do; \
         otherwise answer \"pass\". Use no tools.\n\n\
         End your answer with one fenced json block: \
         {{\"verdict\": \"pass\" or \"halt\", \"why\": \"one short sentence\"}}\n\n\
         ## Final result\n\n{fence}\n{result}\n{fence}\n\n\
         ## The end of the agents' text\n\n{fence}\n{tail}\n{fence}\n",
    )
}

/// The length of a `~` fence that no line of `contents` can close: longer than the longest run of
/// `~` at the start of a line, and at least 4.
fn fence_len(contents: &[&str]) -> usize {
    let longest = contents
        .iter()
        .flat_map(|text| text.lines())
        .map(|line| line.trim_start().chars().take_while(|c| *c == '~').count())
        .max()
        .unwrap_or(0);
    (longest + 1).max(4)
}

/// How the judge's agent is started: the Claude CLI and its extra arguments, the model of the
/// lightest routing tier, and the environment an agent try gets.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct JudgeCommand {
    pub program: String,
    pub extra_args: Vec<String>,
    pub model: String,
    pub env: Vec<(String, String)>,
}

/// The judge's process: `<claude> -p --max-turns 1 --output-format json --model <model>
/// --tools "" <extra args>`, reading `prompt` on its standard input, in `dir`, holding a session slot.
pub fn judge_request(command: &JudgeCommand, prompt: &Path, dir: &Path) -> ProcessRequest {
    let mut args: Vec<String> = [
        "-p",
        "--max-turns",
        "1",
        "--output-format",
        "json",
        "--model",
        &command.model,
        // The prompt holds agent-written text, so the judge may use no tool at all.
        "--tools",
        "",
    ]
    .iter()
    .map(ToString::to_string)
    .collect();
    args.extend(command.extra_args.iter().cloned());
    ProcessRequest {
        program: command.program.clone(),
        args,
        dir: Some(dir.to_path_buf()),
        env: command.env.clone(),
        stdin: Some(prompt.to_path_buf()),
        session: true,
    }
}

/// The wait of a judge that gave no verdict, saying why.
fn no_verdict(why: impl std::fmt::Display) -> JudgeStep {
    let mut failure = Failure::declared(JUDGE_NO_VERDICT, FailureClass::Environment, None);
    failure.detail = format!("{JUDGE_NO_VERDICT}: {why}");
    JudgeStep::Wait(failure)
}

/// What the judge's process said: the verdict of its result (the CLI's structured output, else
/// its last fenced json block), its `why` redacted and cut short. Anything that is not a clean
/// exit with a `pass` or `halt` is no verdict.
pub fn read_verdict(
    output: Result<ProcessOutput, Failure>,
    patterns: &SecretPatterns,
) -> JudgeStep {
    let output = match output {
        Ok(output) => output,
        Err(failure) if failure.reason == FailureReason::ProgramInterpreterMissing => {
            return JudgeStep::Wait(failure);
        }
        Err(failure) => return no_verdict(failure.detail),
    };
    if !output.succeeded() {
        return no_verdict(format!(
            "the agent exited with {}",
            output
                .exit_code
                .map_or("no code".to_string(), |code| code.to_string())
        ));
    }
    let Some(ended) = output.output.lines().rev().find_map(|line| {
        let value: Value = serde_json::from_str(line.trim()).ok()?;
        (value.get("type").and_then(Value::as_str) == Some("result")).then_some(value)
    }) else {
        return no_verdict("the agent gave no result");
    };
    if ended.get("is_error").and_then(Value::as_bool) == Some(true) {
        return no_verdict("the agent ended with an error");
    }
    let text = ended.get("result").and_then(Value::as_str).unwrap_or("");
    let value = match result::extract(ended.get("structured_output"), text) {
        Ok(value) => value,
        Err(error) => return no_verdict(error),
    };
    let verdict = match value.get("verdict").and_then(Value::as_str) {
        Some("pass") => JudgeVerdict::Pass,
        Some("halt") => JudgeVerdict::Halt,
        _ => return no_verdict("its result has no verdict of pass or halt"),
    };
    let why = value
        .get("why")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|why| !why.is_empty())
        .unwrap_or("no reason given");
    JudgeStep::Verdict {
        verdict,
        why: secrets::redact_short(why, patterns),
    }
}

/// The secret patterns: the project repository's `secret_patterns`, then
/// `unattended.secret_patterns`.
pub fn secret_patterns(cx: &App) -> SecretPatterns {
    let project = bongos_project_repo::ProjectRepositorySettings::try_get(cx)
        .map(|settings| settings.secret_patterns.clone())
        .unwrap_or_default();
    let unattended = UnattendedRunsSettings::try_get(cx)
        .map(|settings| settings.secret_patterns.clone())
        .unwrap_or_default();
    SecretPatterns::compile(&[
        PatternList::new(secrets::PROJECT_LIST, &project),
        PatternList::new(secrets::UNATTENDED_LIST, &unattended),
    ])
}

/// The app's judge command: the checked Claude CLI on the lightest tier's model (else the
/// runner's default model), with the variables an agent try gets.
fn system_command(cx: &App) -> Result<JudgeCommand, Failure> {
    let missing = |detail: &str| {
        Failure::new(
            FailureReason::ProgramInterpreterMissing,
            Some(NodeKey::verify_pre()),
            detail,
        )
    };
    let engine = cx
        .try_global::<WorkflowEngine>()
        .ok_or_else(|| missing("no workflow engine"))?;
    let snapshot = engine.runner_inputs().snapshot();
    let cli = match snapshot.claude.clone() {
        Some(Ok(cli)) => cli,
        Some(Err(failure)) => return Err(failure),
        None => return Err(missing("the Claude CLI is not checked yet")),
    };
    Ok(JudgeCommand {
        program: cli.program.to_string_lossy().into_owned(),
        extra_args: cli.extra_args.clone(),
        model: crate::usage_waits::probe_model(&snapshot.routing, &snapshot.agents.model),
        env: snapshot
            .base_env
            .iter()
            .filter(|(name, _)| PASSED_ENV.contains(&name.as_str()))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect(),
    })
}

/// The judge registered with the engine.
pub struct Judge;

impl RunJudge for Judge {
    fn judge(&self, run: &RunRef, state: &RunState, cx: &mut App) -> Option<Task<JudgeStep>> {
        let settings = UnattendedRunsSettings::try_get(cx)?;
        if !judge_on(run.judge, settings.judge) {
            return None;
        }
        let lines = settings.judge_tail_lines as usize;
        let Some(attempt_dir) = run.attempt_dir.clone() else {
            return Some(Task::ready(no_verdict("the run has no attempt directory")));
        };
        let command = match system_command(cx) {
            Ok(command) => command,
            Err(failure) => return Some(Task::ready(JudgeStep::Wait(failure))),
        };
        let patterns = secret_patterns(cx);
        let prompt = judge_prompt(
            final_result(state),
            &text_tail(&run.sessions, lines),
            &patterns,
        );
        let prompt_file = attempt_dir.join(PROMPT_FILE);
        if let Err(error) = std::fs::write(&prompt_file, prompt) {
            return Some(Task::ready(no_verdict(format!(
                "{}: {error}",
                prompt_file.display()
            ))));
        }
        let process = run.run_process(judge_request(&command, &prompt_file, &attempt_dir), cx);
        Some(cx.background_spawn(async move { read_verdict(process.await, &patterns) }))
    }
}

/// Sets the judge of success ends.
pub fn register(cx: &mut App) {
    RunEndChecks::set_judge(std::rc::Rc::new(Judge), cx);
}
