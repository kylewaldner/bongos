//! `github: switch`: the window half. The person picks one switch of `[switches]` in
//! `definitions/github/github.toml`, confirms, and the one-key change is committed as the
//! person's own change (a job's same change is refused by the `hosted-protected` rule, which this
//! module asks before it writes). Afterwards the workflows follow the switches: while `dispatch`
//! or `health_actions` is on they are enabled and the dispatcher is dispatched once; when both are
//! off they are disabled. `dispatch` is not turned on before the verify passed.
//!
//! The pure logic (the edit of the text, the choice of workflow calls) is in plain functions; the
//! forge and the git write are behind `Forge` and `Writes`.

use bongos_forge::{CallOptions, Forge, RepoRef};
use bongos_hosted::dispatch::{PassOptions, Records, Stored, VERIFY_RECORD, may_turn_on_dispatch};
use bongos_hosted::set_up::{Proposal, Writes};
use bongos_hosted_model::generate::{DISPATCH_FILE, FileTarget, GeneratedFile, TIMER_FILE};
use bongos_hosted_model::{HostedSettings, Switches};
use bongos_project_repo::{ProjectRepo, hosted_settings_refusal};
use bongos_project_repo_model::authority::RecordKey;
use bongos_work_model::Author;

/// The title of the report buffer.
pub const SWITCH_TITLE: &str = "GitHub switch";

/// The file the switches are in, from the root of the project repository.
pub const SETTINGS_PATH: &str = "definitions/github/github.toml";

/// The switches, as `[switches]` names them.
pub const SWITCH_KEYS: [&str; 5] = [
    "dispatch",
    "health_actions",
    "two_lanes",
    "stacking",
    "cancel",
];

/// Whether `key` is on in `switches`; `None` for a key that is not a switch.
pub fn switch_value(switches: &Switches, key: &str) -> Option<bool> {
    Some(match key {
        "dispatch" => switches.dispatch,
        "health_actions" => switches.health_actions,
        "two_lanes" => switches.two_lanes,
        "stacking" => switches.stacking,
        "cancel" => switches.cancel,
        _ => return None,
    })
}

/// What the confirmation asks.
pub fn confirm_question(key: &str, on: bool) -> String {
    let word = if on { "on" } else { "off" };
    format!(
        "Turn the switch {key} {word}? definitions/github/github.toml is changed and committed."
    )
}

/// `text` with `[switches] key` set to `on`, and nothing else changed: the key's line is
/// rewritten, or added to the table, or the table is added. The result is parsed again.
pub fn with_switch(text: &str, key: &str, on: bool) -> Result<String, String> {
    if !SWITCH_KEYS.contains(&key) {
        return Err(format!("{key} is not a switch"));
    }
    let value = if on { "true" } else { "false" };
    let new_line = format!("{key} = {value}");
    let lines: Vec<&str> = text.lines().collect();
    let header = lines.iter().position(|line| line.trim() == "[switches]");
    let mut out: Vec<String> = lines.iter().map(|line| line.to_string()).collect();
    match header {
        Some(start) => {
            let end = lines[start + 1..]
                .iter()
                .position(|line| line.trim_start().starts_with('['))
                .map_or(lines.len(), |offset| start + 1 + offset);
            let existing = (start + 1..end).find(|&index| {
                lines[index]
                    .split('=')
                    .next()
                    .is_some_and(|name| name.trim() == key && lines[index].contains('='))
            });
            match existing {
                Some(index) => out[index] = new_line,
                None => {
                    // After the last non-blank line of the table.
                    let mut at = start + 1;
                    for index in start + 1..end {
                        if !lines[index].trim().is_empty() {
                            at = index + 1;
                        }
                    }
                    out.insert(at, new_line);
                }
            }
        }
        None => {
            if out.last().is_some_and(|line| !line.trim().is_empty()) {
                out.push(String::new());
            }
            out.push("[switches]".to_string());
            out.push(new_line);
        }
    }
    let mut result = out.join("\n");
    result.push('\n');
    HostedSettings::parse(&result).map_err(|problems| {
        let reasons: Vec<String> = problems.iter().map(|p| p.message.clone()).collect();
        format!(
            "the changed {SETTINGS_PATH} does not parse: {}",
            reasons.join("; ")
        )
    })?;
    Ok(result)
}

/// The workflow calls a change of one switch asks for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkflowSteps {
    /// Enable the timer and dispatcher workflows.
    pub enable: bool,
    /// Disable them.
    pub disable: bool,
    /// Dispatch the dispatcher once.
    pub dispatch: bool,
}

/// What the workflows need after `key` changed from `before` to `after`. Only `dispatch` and
/// `health_actions` move the workflows: while either is on they are enabled and the dispatcher is
/// dispatched once; when both are off they are disabled.
pub fn workflow_steps(key: &str, before: &Switches, after: &Switches) -> WorkflowSteps {
    if !matches!(key, "dispatch" | "health_actions") || before == after {
        return WorkflowSteps::default();
    }
    if after.dispatch || after.health_actions {
        WorkflowSteps {
            enable: true,
            disable: false,
            dispatch: true,
        }
    } else {
        WorkflowSteps {
            enable: false,
            disable: true,
            dispatch: false,
        }
    }
}

fn file_name(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

/// The workflows the switches enable and disable: the timer and the dispatcher.
pub fn switched_workflows() -> [&'static str; 2] {
    [file_name(TIMER_FILE), file_name(DISPATCH_FILE)]
}

/// Everything one change of a switch reads.
pub struct SwitchInput<'a> {
    /// The text of `definitions/github/github.toml` now.
    pub text: &'a str,
    /// Who makes the change; a window speaks for a person.
    pub author: Author,
    /// The records of the shared state, with `hosted/verify`.
    pub records: &'a Records,
    /// The repository, ref and call the workflows are used with, and the lane kinds.
    pub options: &'a PassOptions,
}

/// Changes one switch: refuses a job's change, refuses `dispatch` on before the verify passed,
/// writes the one-key change, then makes the workflows follow. The lines of the report buffer.
pub fn change_switch(
    input: &SwitchInput,
    key: &str,
    on: bool,
    forge: &dyn Forge,
    writes: &dyn Writes,
) -> Vec<String> {
    if let Some(refusal) = hosted_settings_refusal(input.author.kind(), SETTINGS_PATH) {
        return vec![format!("refused: {refusal}")];
    }
    let before = match HostedSettings::parse(input.text) {
        Ok(settings) => settings.switches,
        Err(_) => return vec![format!("refused: {SETTINGS_PATH} does not parse")],
    };
    let Some(current) = switch_value(&before, key) else {
        return vec![format!("refused: {key} is not a switch")];
    };
    if current == on {
        return vec![format!("{key} is already {}; nothing changed", word(on))];
    }
    if key == "dispatch" && on {
        if let Err(reason) = may_turn_on_dispatch(input.records, input.options, forge) {
            return vec![format!("refused: dispatch stays off: {reason}")];
        }
    }
    let text = match with_switch(input.text, key, on) {
        Ok(text) => text,
        Err(error) => return vec![format!("refused: {error}")],
    };
    let after = match HostedSettings::parse(&text) {
        Ok(settings) => settings.switches,
        Err(_) => {
            return vec![format!(
                "refused: the changed {SETTINGS_PATH} does not parse"
            )];
        }
    };
    let file = GeneratedFile {
        path: SETTINGS_PATH.to_string(),
        content: text,
        target: FileTarget::ProjectRepository,
    };
    let message = format!("turn the {key} switch {}", word(on));
    let mut steps = workflow_steps(key, &before, &after);
    let mut lines = Vec::new();
    if steps.enable {
        // A disabled workflow ignores every trigger: enable first, and leave the setting alone
        // when that is refused, so the project never says dispatch is on while nothing can run.
        let (enable_lines, enabled) = enable_workflows(input.options, forge);
        lines.extend(enable_lines);
        if !enabled {
            lines.push(format!(
                "{key} stays {}: an admin must enable {} and {} on {}; nothing was written",
                word(current),
                switched_workflows()[0],
                switched_workflows()[1],
                input.options.repo
            ));
            return lines;
        }
        steps.enable = false;
    }
    if let Err(error) = writes.land(&[file], &message) {
        lines.push(format!("FAILED, writing {SETTINGS_PATH}: {error}"));
        return lines;
    }
    lines.push(format!("{key} is now {} in {SETTINGS_PATH}", word(on)));
    lines.extend(apply_steps(steps, input.options, forge));
    lines
}

/// Enables the timer and dispatcher workflows; every one is tried. The lines, and whether all
/// were enabled.
fn enable_workflows(options: &PassOptions, forge: &dyn Forge) -> (Vec<String>, bool) {
    let repo: &RepoRef = &options.repo;
    let mut all = true;
    let mut lines = Vec::new();
    for workflow in switched_workflows() {
        lines.push(match forge.workflow_enable(&options.call, repo, workflow) {
            Ok(()) => format!("{workflow} enabled on {repo}"),
            Err(error) => {
                all = false;
                format!("FAILED, enabling {workflow} on {repo}: {error}")
            }
        });
    }
    (lines, all)
}

fn word(on: bool) -> &'static str {
    if on { "on" } else { "off" }
}

/// Makes the calls of `steps`; a failed call is a line, not a stop.
pub fn apply_steps(steps: WorkflowSteps, options: &PassOptions, forge: &dyn Forge) -> Vec<String> {
    let mut lines = Vec::new();
    let repo: &RepoRef = &options.repo;
    for workflow in switched_workflows() {
        if steps.enable {
            lines.push(match forge.workflow_enable(&options.call, repo, workflow) {
                Ok(()) => format!("{workflow} enabled on {repo}"),
                Err(error) => format!("FAILED, enabling {workflow} on {repo}: {error}"),
            });
        }
        if steps.disable {
            lines.push(
                match forge.workflow_disable(&options.call, repo, workflow) {
                    Ok(()) => format!("{workflow} disabled on {repo}"),
                    Err(error) => format!("FAILED, disabling {workflow} on {repo}: {error}"),
                },
            );
        }
    }
    if steps.dispatch {
        let dispatcher = file_name(DISPATCH_FILE);
        lines.push(
            match forge.workflow_dispatch(&options.call, repo, dispatcher, &options.git_ref, &[]) {
                Ok(()) => format!("{dispatcher} dispatched once on {repo}"),
                Err(error) => format!("FAILED, dispatching {dispatcher} on {repo}: {error}"),
            },
        );
    }
    lines
}

/// The report buffer's text.
pub fn report_text(lines: &[String]) -> String {
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// The records of the shared state the switch reads: `hosted/verify`, fresh.
pub async fn read_verify_records(repo: &ProjectRepo) -> Result<Records, String> {
    let key = RecordKey::Hosted(VERIFY_RECORD.to_string());
    let fresh = repo
        .read_fresh(std::slice::from_ref(&key))
        .await
        .map_err(|error| format!("reading the verify record: {error:#}"))?;
    Ok(fresh
        .records
        .into_iter()
        .map(|(key, record)| {
            (
                key,
                Stored {
                    version: record.version,
                    body: record.body,
                },
            )
        })
        .collect())
}

/// What the window reads before it asks anything.
pub struct SwitchContext {
    pub text: String,
    pub records: Records,
    pub options: PassOptions,
    pub writes: crate::git_writes::GitWrites,
}

/// Reads the settings file, the verify record and the host's default branch, for `proposal` (the
/// set up proposal of `repo`) and with `call` for the forge. Blocks; use it off the main thread.
pub fn read_context(
    repo: &ProjectRepo,
    proposal: Proposal,
    call: CallOptions,
) -> Result<SwitchContext, String> {
    use bongos_forge::{Forge as _, GhForge};

    let project = proposal
        .project
        .clone()
        .ok_or_else(|| "the project repository is not known\n".to_string())?;
    let forge = GhForge::new();
    let default_branch = forge
        .repo_view(&call, &project)
        .map_err(|error| format!("reading the default branch of {project}: {error}\n"))?
        .default_branch;
    let text = forge
        .file_view(&call, &project, SETTINGS_PATH, &default_branch)
        .map_err(|error| format!("reading {SETTINGS_PATH} of {project}: {error}\n"))?
        .text;
    let settings = HostedSettings::parse(&text)
        .map_err(|_| format!("{SETTINGS_PATH} does not parse; fix it first\n"))?;
    let records =
        smol::block_on(read_verify_records(repo)).map_err(|error| format!("{error}\n"))?;
    let host_branch = forge
        .repo_view(&call, &proposal.host)
        .map_err(|error| format!("reading the default branch of {}: {error}\n", proposal.host))?
        .default_branch;
    let options = PassOptions {
        engine: String::new(),
        report_only: false,
        now: 0,
        settings,
        kinds: proposal.plan.kinds.iter().map(|k| k.name.clone()).collect(),
        task_ids: Vec::new(),
        repo: proposal.host.clone(),
        git_ref: host_branch,
        call,
        queues: Vec::new(),
        budget: false,
    };
    Ok(SwitchContext {
        text,
        records,
        options,
        writes: crate::git_writes::GitWrites::for_proposal(&proposal),
    })
}
