//! The check of a project's definitions when the project opens, behind
//! `project_check.refuse_at_start` (on by default).
//!
//! While the setting is on, a project opens only when the definitions at the commit it shows pass
//! the pass `bongos-headless project check` runs, with no machine facts and the shipped settings.
//! Only the problems of the definitions refuse: a problem that depends on this machine, and one
//! of the offline hosted rules, never does. While the setting is off, or no check is installed,
//! a project opens as it always did.
//!
//! The check runs on a background thread with no app, so it reads a flag that an observer of the
//! settings keeps current.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_definitions_check::{LOAD_RULE, MachineFacts, check};
use bongos_definitions_check_model::{CheckProblem, DefinitionFiles, Group};
use bongos_project_repo::CheckSettings;
use bongos_work::{ProjectOpenCheck, ProjectOpenCheckFn};
use gpui::App;
use settings::{RegisterSetting, Settings, SettingsContent, SettingsStore};

/// The command that shows every problem, named in a refusal.
pub const COMMAND: &str = "bongos-headless project check";

/// The most problems a refusal lists; the command shows the rest.
const LISTED: usize = 5;

const DEFINED: &str = "default.json defines every `project_check` setting";

/// The `project_check` settings (user level only).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ProjectCheckSettings {
    /// Whether a project whose definitions have problems refuses to open.
    pub refuse_at_start: bool,
}

impl Settings for ProjectCheckSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let check = content.project_check.clone().expect(DEFINED);
        Self {
            refuse_at_start: check.refuse_at_start.expect(DEFINED),
        }
    }
}

/// `Ok` when the definitions in `files` have no problem of the definitions group; else the
/// reason a project with them does not open.
pub fn refusal(files: &DefinitionFiles) -> Result<(), String> {
    let report = check(files, &MachineFacts::none(), &CheckSettings::shipped());
    // Files the reader left out are the `load` problems the command reports.
    let skipped: Vec<CheckProblem> = files
        .skipped()
        .iter()
        .map(|(file, message)| CheckProblem {
            file: file.clone(),
            line: None,
            rule: LOAD_RULE.to_string(),
            message: message.clone(),
            group: Group::Definitions,
        })
        .collect();
    let problems: Vec<_> = report
        .problems
        .iter()
        .chain(&skipped)
        .filter(|problem| problem.group == Group::Definitions)
        .collect();
    if problems.is_empty() {
        return Ok(());
    }
    let mut listed: Vec<String> = problems
        .iter()
        .take(LISTED)
        .map(|problem| {
            let line = problem
                .line
                .map(|line| format!(":{line}"))
                .unwrap_or_default();
            format!(
                "{} ({}{line}): {}",
                problem.rule, problem.file, problem.message
            )
        })
        .collect();
    if problems.len() > LISTED {
        listed.push(format!("and {} more", problems.len() - LISTED));
    }
    Err(format!(
        "the project's definitions have {} problem{} and project_check.refuse_at_start is on: \
         {}. Run `{COMMAND}` to see them all",
        problems.len(),
        if problems.len() == 1 { "" } else { "s" },
        listed.join("; "),
    ))
}

/// The check an open runs: [`refusal`] while `refuse` is set, else nothing is refused.
pub fn open_check(refuse: Arc<AtomicBool>) -> ProjectOpenCheckFn {
    Arc::new(move |files| {
        if refuse.load(Ordering::Relaxed) {
            refusal(files)
        } else {
            Ok(())
        }
    })
}

/// Registers the settings and keeps the check in step with `project_check.refuse_at_start`: while
/// it is off no check is installed, so an open reads nothing from git for it. The flag the check
/// reads covers an open that took the check just before the setting went off. Called before any
/// project opens.
pub fn init(cx: &mut App) {
    ProjectCheckSettings::register(cx);
    let refuse = Arc::new(AtomicBool::new(false));
    follow(&refuse, cx);
    let flag = refuse.clone();
    cx.observe_global::<SettingsStore>(move |cx| follow(&flag, cx))
        .detach();
    // An observer only sees the changes made after the update that made it, so a change of the
    // settings later in this update is read once it is over.
    cx.defer(move |cx| follow(&refuse, cx));
}

fn follow(refuse: &Arc<AtomicBool>, cx: &mut App) {
    let on = ProjectCheckSettings::get_global(cx).refuse_at_start;
    refuse.store(on, Ordering::Relaxed);
    if on {
        if !cx.has_global::<ProjectOpenCheck>() {
            ProjectOpenCheck::install(open_check(refuse.clone()), cx);
        }
    } else {
        ProjectOpenCheck::remove(cx);
    }
}
