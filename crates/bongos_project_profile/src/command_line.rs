//! The command line (D16): `bongos profile install [--profile <slug>]`, `bongos profile
//! uninstall [--confirm <code>]` and `bongos profile verify [--deep] [--json]`, each with
//! `--project`. They need no writer and start no host: the command line runs the app binary once
//! in its read mode (`--engine-host <id> --read profile <verb> ...`), which answers here after
//! `project_profile.enabled` was checked (the command line itself checks only `work.enabled` and
//! `project_repository.enabled`).
//!
//! - `install` installs only a profile whose folder on master equals the copy a person confirmed
//!   in a window, with nothing to choose or review: it never offers replace, adopt or
//!   install-anyway, and otherwise says to run `project profile: install` in a window. The
//!   install takes the project's `install.lock` itself.
//! - `uninstall` prints the lines it would run and "run again with --confirm <code> to remove
//!   these", where the code is the first six hex digits of the sha256 of the printed list. It
//!   removes only when given the matching code, so a terminal uninstall is always shown first.
//! - `verify` prints the report, or with `--json` the document of schema
//!   `project-profile-verify 1` ([`crate::report::VerifyDocument`]). Exit 0 when every required
//!   requirement is ok (an advisory failure alone still exits 0), 1 when a required one failed
//!   and 2 for a usage error.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use anyhow::{Context as _, Result, anyhow};
use bongos_engine_host::{ReadExit, ReadModes, ReadProject};
use bongos_engine_protocol::exit::ExitClass;
use bongos_project_profile_model::confirmation::{Comparison, sha256_hex};
use bongos_project_profile_model::uninstall::{UninstallLine, report as uninstall_report};
use bongos_project_repo::{Git, Location, ProjectRepo, StateHandle, StateReader, StateStore};
use gpui::{App, AppContext as _, Task};
use settings::Settings as _;

use crate::dump::OFF_MESSAGE;
use crate::install_review::{Options, Review, Started, Target, profile_choices, start};
use crate::lane_source::ProfileLaneSource;
use crate::profile_settings::ProjectProfileSettings;
use crate::timers::TimerSetup;
use crate::uninstall::{NO_MANIFEST, line_text};
use crate::uninstall_review::{choose, prepare_uninstall, uninstall_context};
use crate::verify::{Status, VerifyScope};

/// The read mode this module serves.
pub const MODE: &str = "profile";

/// What a usage error says.
pub const USAGE: &str = "usage: bongos profile install [--profile <slug>] | uninstall \
                         [--confirm <code>] | verify [--deep] [--json]";

/// Exit code of a refusal or a failure.
pub const EXIT_FAILED: i32 = ExitClass::Refused as i32;

/// Exit code of a usage error.
pub const EXIT_USAGE: i32 = ExitClass::Usage as i32;

/// Serves the read mode `profile`.
pub fn init(cx: &mut App) {
    ReadModes::register_async(MODE, profile_mode, cx);
}

/// A verb of the command line with its arguments.
#[derive(Debug, PartialEq, Eq)]
pub enum Verb {
    Install { profile: Option<String> },
    Uninstall { confirm: Option<String> },
    Verify { deep: bool, json: bool },
}

/// Reads the words after `profile`; the error is the text of a usage error.
pub fn parse(args: &[String]) -> Result<Verb, String> {
    let Some((verb, rest)) = args.split_first() else {
        return Err(USAGE.to_string());
    };
    let value_of = |flag: &str, rest: &[String]| -> Result<Option<String>, String> {
        let mut found = None;
        let mut words = rest.iter();
        while let Some(word) = words.next() {
            if word != flag {
                return Err(format!("unknown argument {word}; {USAGE}"));
            }
            match words.next() {
                Some(value) if !value.starts_with("--") => found = Some(value.clone()),
                _ => return Err(format!("{flag} needs a value; {USAGE}")),
            }
        }
        Ok(found)
    };
    match verb.as_str() {
        "install" => Ok(Verb::Install {
            profile: value_of("--profile", rest)?,
        }),
        "uninstall" => Ok(Verb::Uninstall {
            confirm: value_of("--confirm", rest)?,
        }),
        "verify" => {
            let (mut deep, mut json) = (false, false);
            for word in rest {
                match word.as_str() {
                    "--deep" => deep = true,
                    "--json" => json = true,
                    other => return Err(format!("unknown argument {other}; {USAGE}")),
                }
            }
            Ok(Verb::Verify { deep, json })
        }
        other => Err(format!("unknown command profile {other}; {USAGE}")),
    }
}

/// How a verb ended: what it prints and its exit code.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

impl Answer {
    fn done(stdout: String) -> Self {
        Self {
            code: ExitClass::Done.code(),
            stdout,
            stderr: String::new(),
        }
    }

    fn failed(stderr: impl Into<String>) -> Self {
        Self {
            code: EXIT_FAILED,
            stdout: String::new(),
            stderr: stderr.into(),
        }
    }

    fn into_result(self) -> Result<String> {
        if self.code == 0 {
            return Ok(self.stdout);
        }
        Err(ReadExit {
            code: self.code,
            stdout: self.stdout,
            stderr: self.stderr,
        }
        .into())
    }
}

/// What a verb runs for: the project, and the source that reads its master.
#[derive(Clone)]
pub struct Invocation {
    pub source: ProfileLaneSource,
    pub project: String,
    pub project_name: String,
    pub repository: Option<String>,
    pub location: Option<Location>,
}

fn profile_mode(args: &[String], _reader: &StateReader, cx: &mut App) -> Task<Result<String>> {
    let (invocation, verb) = match prepare(args, cx) {
        Ok(prepared) => prepared,
        Err(error) => return Task::ready(Err(error.into())),
    };
    let running = run(invocation, verb, cx);
    cx.spawn(async move |_| running.await.into_result())
}

/// The verb the words name; a usage error exits 2.
pub(crate) fn read_verb(args: &[String]) -> Result<Verb, ReadExit> {
    parse(args).map_err(|usage| ReadExit::message(EXIT_USAGE, usage))
}

fn prepare(args: &[String], cx: &mut App) -> Result<(Invocation, Verb), ReadExit> {
    let verb = read_verb(args)?;
    if !ProjectProfileSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        return Err(ReadExit::message(EXIT_FAILED, OFF_MESSAGE));
    }
    let failed = |error: anyhow::Error| ReadExit::message(EXIT_FAILED, format!("{error:#}"));
    let location = ReadProject::get(cx)
        .context("no project is open for this read")
        .map_err(failed)?;
    let repo = read_only_repo(&location).map_err(failed)?;
    let source = crate::lane_source::read_source(repo, cx)
        .context("project profiles are not started in this process")
        .map_err(failed)?;
    let project_name = location.folder.file_name().map_or_else(
        || location.id.clone(),
        |name| name.to_string_lossy().into_owned(),
    );
    Ok((
        Invocation {
            source,
            project: location.id.clone(),
            project_name,
            repository: Some(location.repository.to_string_lossy().into_owned()),
            location: Some(location),
        },
        verb,
    ))
}

/// The project's repository with its store open for reading only.
fn read_only_repo(location: &Location) -> Result<ProjectRepo> {
    let git = Git::locate().map_err(|error| anyhow!("{error}"))?;
    let reader = StateStore::open_reader(location)?;
    Ok(ProjectRepo::new(location.clone(), git)
        .with_state(StateHandle::Reader(std::sync::Arc::new(reader))))
}

/// Runs `verb` for `invocation`.
pub fn run(invocation: Invocation, verb: Verb, cx: &mut App) -> Task<Answer> {
    cx.spawn(async move |cx| match verb {
        Verb::Install { profile } => install(&invocation, profile, cx).await,
        Verb::Uninstall { confirm } => uninstall(&invocation, confirm, cx).await,
        Verb::Verify { deep, json } => verify(&invocation, deep, json, cx).await,
    })
}

async fn verify(
    invocation: &Invocation,
    deep: bool,
    json: bool,
    cx: &mut gpui::AsyncApp,
) -> Answer {
    let scope = if deep {
        VerifyScope::Deep
    } else {
        VerifyScope::Fast
    };
    let verifying = cx.update(|cx| invocation.source.verify(&invocation.project, scope, cx));
    let report = verifying.await;
    let stdout = if json {
        serde_json::to_string_pretty(&crate::report::verify_document(
            &invocation.project,
            &report,
        ))
        .unwrap_or_default()
    } else {
        crate::report::report_text(&invocation.project, &report)
    };
    let required = report
        .results
        .iter()
        .filter(|result| !result.advisory && matches!(result.status, Status::Failed { .. }))
        .count();
    Answer {
        code: if required == 0 {
            ExitClass::Done.code()
        } else {
            EXIT_FAILED
        },
        stdout,
        stderr: if required == 0 {
            String::new()
        } else {
            format!("verify failed: {required} required requirement(s) failed")
        },
    }
}

/// Why an install from the command line is refused: what the review found that only a person in a
/// window may decide.
fn refusal(target: &Target, review: &Review) -> String {
    let slug = &target.slug;
    let window = "run project profile: install in a window to review it";
    match &review.comparison {
        Comparison::Never => {
            format!("project profile '{slug}' has not been confirmed on this machine; {window}")
        }
        Comparison::Differs { .. } => format!(
            "project profile '{slug}' differs from what you confirmed on this machine; {window}"
        ),
        Comparison::Same if !review.plan.machine_check.is_empty() => format!(
            "the machine check of project profile '{slug}' failed ({}); {window}",
            review.plan.machine_check.join("; ")
        ),
        Comparison::Same => format!(
            "project profile '{slug}' needs a review that only a window offers (a line replaces \
             something, a timer cannot be installed, an entry was left out, or another project \
             profile is installed); {window}"
        ),
    }
}

/// Whether the first line of an install's result says every action ran: "Installed 5 of 5.".
fn installed_all(line: &str) -> bool {
    let Some(counts) = line.strip_prefix("Installed ") else {
        return false;
    };
    let Some((done, rest)) = counts.split_once(" of ") else {
        return false;
    };
    let total: String = rest.chars().take_while(char::is_ascii_digit).collect();
    !done.is_empty() && done == total && rest[total.len()..].starts_with('.')
}

async fn install(
    invocation: &Invocation,
    wanted: Option<String>,
    cx: &mut gpui::AsyncApp,
) -> Answer {
    let source = invocation.source.clone();
    let project = invocation.project.clone();
    let repos = source.repos().clone();
    let pinned = {
        let project = project.clone();
        cx.background_spawn(async move { repos.verified_commit(&project) })
            .await
    };
    let Some(commit) = pinned else {
        return Answer::failed("The project has no verified master commit yet");
    };
    let loading = cx.update(|cx| source.load_commit(&project, &commit, cx));
    let Some(at) = loading.await else {
        return Answer::failed(format!("Master commit {commit} cannot be read"));
    };
    let slug = match wanted {
        Some(slug) if at.profiles.contains_key(&slug) => slug,
        Some(slug) => {
            return Answer::failed(format!(
                "project profile '{slug}' is not on master at {commit}"
            ));
        }
        None => {
            let facts = source.facts();
            let host = source.machine_tokens().host.clone();
            let listed = at.clone();
            let choices = cx
                .background_spawn(async move { profile_choices(&listed, &*facts, &host) })
                .await;
            match choices.into_iter().next() {
                Some((slug, _)) => slug,
                None => {
                    return Answer::failed(format!("Master has no project profile at {commit}"));
                }
            }
        }
    };
    let mut timers = TimerSetup::here();
    timers.runner = source.scheduler();
    let target = Target {
        source: source.clone(),
        project_name: invocation.project_name.clone(),
        project: project.clone(),
        repository: invocation.repository.clone(),
        slug: slug.clone(),
        commit,
        at,
        timers,
        show_only: false,
    };
    let started = cx.update(|cx| {
        // Only an unchanged confirmed profile installs without a view; anything else is a
        // refusal here, never a choice.
        let options = Options {
            confirm_unchanged: false,
            ..Options::from_settings(cx)
        };
        start(target, options, cx)
    });
    match started.await {
        Started::View(prepared) => {
            let (target, review) = *prepared;
            Answer::failed(refusal(&target, &review))
        }
        Started::Failed(message) => {
            Answer::failed(format!("Project profile not installed: {message}"))
        }
        Started::Installed(line) => {
            let store = source.profiles().store().clone();
            let stored = cx
                .background_spawn(async move { store.read_last_install(&project, &slug) })
                .await;
            let text = match stored {
                Ok(Some(text)) => text,
                _ => line.clone(),
            };
            Answer {
                code: if installed_all(&line) {
                    ExitClass::Done.code()
                } else {
                    EXIT_FAILED
                },
                stdout: text,
                stderr: String::new(),
            }
        }
    }
}

/// The lines an uninstall would run, as printed, one to a line.
pub fn printed_list(lines: &[UninstallLine]) -> String {
    let mut text = String::new();
    for (index, line) in lines.iter().enumerate() {
        text.push_str(&line_text(index + 1, line));
        text.push('\n');
    }
    text
}

/// The code that confirms removing exactly `lines`: the first 6 hex digits of the sha256 of the
/// printed list.
pub fn confirm_code(lines: &[UninstallLine]) -> String {
    sha256_hex(printed_list(lines).as_bytes())[..6].to_string()
}

async fn uninstall(
    invocation: &Invocation,
    confirm: Option<String>,
    cx: &mut gpui::AsyncApp,
) -> Answer {
    let source = &invocation.source;
    let store = source.profiles().store().clone();
    let chosen = {
        let project = invocation.project.clone();
        cx.background_spawn(async move { choose(&store, &project, None) })
            .await
    };
    let (Some(slug), Some(project_name)) = (chosen.slug, chosen.manifest_name) else {
        return Answer::failed(format!("{NO_MANIFEST}."));
    };
    let context = cx.update(|cx| {
        uninstall_context(
            source,
            &invocation.project,
            &project_name,
            &slug,
            invocation.location.clone(),
            cx,
        )
    });
    let profiles = source.profiles().clone();
    let target = cx
        .background_spawn(async move { prepare_uninstall(context, BTreeSet::new(), profiles) })
        .await;
    let Some(lines) = target.lines.clone() else {
        return Answer::failed(format!("{NO_MANIFEST}."));
    };
    let code = confirm_code(&lines);
    let mut shown = format!(
        "Uninstall project profile {slug} of project {project_name}\n{}{}.\n",
        printed_list(&lines),
        uninstall_report(&lines)
    );
    let Some(given) = confirm else {
        let _ = writeln!(shown, "run again with --confirm {code} to remove these");
        return Answer::done(shown);
    };
    if given != code {
        let _ = writeln!(
            shown,
            "the code {given} does not match this list; nothing was removed; run again with \
             --confirm {code} to remove these"
        );
        return Answer {
            code: EXIT_FAILED,
            stdout: shown,
            stderr: String::new(),
        };
    }
    let context = target.context.clone();
    let removing = cx
        .background_spawn(async move { crate::uninstall::run(&context, Some(&lines)).await })
        .await;
    match removing {
        Ok(outcome) => Answer {
            code: if outcome.counts().3 > 0 {
                EXIT_FAILED
            } else {
                ExitClass::Done.code()
            },
            stdout: outcome.report_lines().join("\n"),
            stderr: String::new(),
        },
        Err(message) => Answer::failed(format!("Not removed: {message}.")),
    }
}
