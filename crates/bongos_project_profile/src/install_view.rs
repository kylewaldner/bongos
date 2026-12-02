//! `project profile: install` and its confirmation view (D12).
//!
//! The action pins master's verified commit, offers the profiles of that commit in a picker
//! (the one matching this host first), then shows [`ProfileInstallView`]: a read-only buffer with
//! the machine check, every plan line in order with its marks, the exact paths, schedules and
//! command text, every variable and secret name (never a value), the timers that cannot be
//! installed here, and the entries the profile folder left out (links, files over 4 MB).
//!
//! - Keys (context `ProjectProfileInstall`): `enter` opens the script or template named on the
//!   cursor's line, read-only, with the bytes shown; `y` confirms and installs; `A` installs
//!   although the machine check failed (refused otherwise); `q` closes and runs nothing.
//! - The view cannot be skipped for a profile never confirmed here, one whose files differ from
//!   the confirmed copy (the diff of every changed file comes first, and `y` is refused until
//!   the view has been drawn with it), a failed machine check, a line that replaces something, a
//!   timer that cannot be installed, or a folder with entries left out. Only an unchanged
//!   confirmed profile installs without it, and only with `project_profile.confirm_unchanged`
//!   off; that path writes no confirmation.
//! - On `y`, off the main thread: the install lock is taken (a running install is named by
//!   pid), master must still be at the pinned commit, the plan made again under the lock must
//!   equal the plan shown, no timer line may be refused here, the confirmation is written from
//!   the bytes shown, the copy read back must hold exactly those bytes, and only then does the
//!   plan run; verify follows, and the result line with its partial report is shown and stored
//!   beside the profile's manifest. The commit is pinned when the view opens: once master moves
//!   the view says so and refuses `y`.
//! - The install and its verify run detached from the view: closing the tab cancels neither, and
//!   the install lock is held until the install ends.
//! - Confirming takes a [`PersonAtKeyboard`], which only a window action makes, and writing a
//!   confirmation takes it by value: nothing outside this view can write a confirmation.
//! - A prefix argument opens the view in show-only form, with no `y`.
//! - The same view shows an uninstall (D13, see [`crate::uninstall`]): every line of its plan with
//!   what is removed, kept and not reversed, and it always asks. `y` runs it detached, under the
//!   install lock, against the lines shown; with no install record it only says so.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bongos_project_profile_model::Profile;
use bongos_project_profile_model::catalog::{Machine, suggest};
use bongos_project_profile_model::confirmation::{Comparison, Confirmed, Files, normalize};
use bongos_project_profile_model::format::Timer;
use bongos_project_profile_model::plan::{
    InstallPlan, LineState, PlanMachine, Planned, Undo, paths_needed,
};
use bongos_project_profile_model::scheduler::trigger_exec;
use bongos_project_profile_model::uninstall::UninstallLine;
use bongos_project_repo::{RepoEvent, StateWriter};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use editor::Editor;
use futures::StreamExt as _;
use gpui::{
    App, AppContext as _, AsyncApp, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString, Styled as _,
    Task, WeakEntity, Window, div,
};
use language::{Buffer, Capability, Point};
use settings::Settings as _;
use workspace::Workspace;
use workspace::item::{Item, ItemEvent};

use crate::applied::Master;
use crate::commits::{CommitProfiles, ProfileRepos};
use crate::confirmation::ConfirmedCopy;
use crate::install::{
    Choices, FailedStep, InstallContext, Outcome, TimerInputs, own_adapter_in, plan_here, run_held,
    timer_refusals,
};
use crate::lane_source::ProfileLaneSource;
use crate::lane_values::ProfileAt;
use crate::machine_facts::MachineFacts;
use crate::profile_settings::ProjectProfileSettings;
use crate::profiles::{ProfileEvent, ProjectProfiles};
use crate::store::Store;
use crate::timers::TimerSetup;
use crate::uninstall::{NO_MANIFEST, UninstallContext};
use crate::verify::{Status, VerifyReport, VerifyScope};

pub mod project_profile_install {
    use gpui::actions;

    actions!(
        project_profile_install,
        [
            /// Opens the script or template named on the cursor's line, read-only.
            OpenFile,
            /// Confirms the project profile shown and installs it.
            Confirm,
            /// Installs the project profile shown although the machine check failed.
            InstallAnyway,
            /// Closes the view; nothing is installed.
            Cancel,
            /// In the list of installed project profiles: uninstalls the one on the cursor's
            /// line, after its review.
            UninstallRow,
        ]
    );
}

pub fn init(_cx: &mut App) {}

/// The key context of the view.
pub const KEY_CONTEXT: &str = "ProjectProfileInstall";

/// The first line of the view of a profile never confirmed on this machine.
pub const NEVER_HEADER: &str = "This project profile has not been installed on this machine \
                                before. Review the commands before you continue.";

/// Why `y` is refused once master moved past the commit the view shows.
pub const MASTER_MOVED: &str = "master moved; review again";

/// Why `y` is refused when the machine no longer matches the plan shown.
pub const MACHINE_CHANGED: &str =
    "the machine changed since this view opened; review again (nothing was installed)";

/// Why `y` is refused before the view with the changes was drawn.
pub const DIFF_FIRST: &str = "review the changes shown above first";

/// Why `y` is refused in the show-only form.
pub const SHOW_ONLY: &str = "show only: nothing is installed from this view";

/// Why `y` is refused when the machine check failed.
pub const NEEDS_ANYWAY: &str = "the machine check failed: press A to install anyway";

/// Why `A` is refused when the machine check passed.
pub const ANYWAY_NOT_OFFERED: &str = "install anyway is offered only when the machine check failed";

/// What the install reads of the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub confirm_unchanged: bool,
    pub command_timeout: Duration,
    pub output_tail_bytes: usize,
}

impl Options {
    pub(crate) fn from_settings(cx: &App) -> Self {
        let settings = ProjectProfileSettings::get_global(cx);
        Self {
            confirm_unchanged: settings.confirm_unchanged,
            command_timeout: settings.command_timeout,
            output_tail_bytes: usize::try_from(settings.output_tail_bytes).unwrap_or(usize::MAX),
        }
    }
}

/// What an install is about, fixed when the profile is picked: the commit of master it shows.
#[derive(Clone)]
pub(crate) struct Target {
    pub source: ProfileLaneSource,
    pub project: String,
    pub project_name: String,
    pub repository: Option<String>,
    pub slug: String,
    /// The commit of master pinned when the view opened.
    pub commit: String,
    /// The profiles of `commit`.
    pub at: Arc<CommitProfiles>,
    pub timers: TimerSetup,
    pub show_only: bool,
}

/// What the view shows, made off the main thread from the pinned commit and the store.
pub(crate) struct Review {
    pub profile: Arc<Profile>,
    /// The bytes of the profile folder at the pinned commit: what is shown, and what a
    /// confirmation copies.
    pub files: Arc<Files>,
    pub left_out: Vec<(String, String)>,
    pub comparison: Comparison,
    /// The machine the plan was made for (with no path looked at).
    pub machine: PlanMachine,
    pub plan: InstallPlan,
    /// The timer lines that cannot be installed here.
    pub refusals: Vec<FailedStep>,
    pub text: String,
    /// The script or template each row of `text` names, by row.
    pub file_rows: BTreeMap<u32, String>,
}

impl Review {
    /// Whether the view must be shown: anything but an unchanged confirmed profile with
    /// `confirm_unchanged` off and nothing to choose or warn about.
    pub(crate) fn needs_view(&self, confirm_unchanged: bool, show_only: bool) -> bool {
        show_only
            || confirm_unchanged
            || self.comparison != Comparison::Same
            || !self.plan.machine_check.is_empty()
            || self
                .plan
                .lines
                .iter()
                .any(|line| matches!(line.state, LineState::Replaces { .. }))
            || !self.refusals.is_empty()
            || !self.left_out.is_empty()
    }
}

/// How [`start`] ended.
pub(crate) enum Started {
    /// The view must be shown.
    View(Box<(Target, Review)>),
    /// The unchanged confirmed profile was installed without the view: the result line.
    Installed(String),
    /// Why nothing was installed.
    Failed(String),
}

/// Makes the review of `target` off the main thread, then either answers that the view must
/// be shown or, for an unchanged confirmed profile with `confirm_unchanged` off, installs it
/// from the confirmed copy (no confirmation is written) and verifies.
pub(crate) fn start(target: Target, options: Options, cx: &mut App) -> Task<Started> {
    let inputs = match ReviewInputs::new(&target) {
        Ok(inputs) => inputs,
        Err(message) => return Task::ready(Started::Failed(message)),
    };
    let reviewing = cx.background_spawn(async move { prepare(inputs) });
    cx.spawn(async move |cx| {
        let review = reviewing.await;
        if review.needs_view(options.confirm_unchanged, target.show_only) {
            return Started::View(Box::new((target, review)));
        }
        let job = Job::new(&target, &review, options, false);
        let installed = cx
            .background_spawn(install(job, Confirming::AlreadyConfirmed))
            .await;
        match installed {
            Ok(outcome) => {
                let verifying =
                    cx.update(|cx| target.source.verify(&target.project, VerifyScope::Fast, cx));
                let report = verifying.await;
                let store = target.source.profiles().store().clone();
                let lines = result_lines(&outcome, &report);
                store_result(
                    store,
                    target.project.clone(),
                    target.slug.clone(),
                    &lines,
                    cx,
                )
                .await;
                Started::Installed(result_text(&outcome, &report))
            }
            Err(message) => Started::Failed(message),
        }
    })
}

/// What [`prepare`] reads, taken on the main thread from memory.
struct ReviewInputs {
    store: Store,
    project: String,
    project_name: String,
    slug: String,
    commit: String,
    profile: Arc<Profile>,
    files: Arc<Files>,
    left_out: Vec<(String, String)>,
    machine: PlanMachine,
    timers: TimerSetup,
    show_only: bool,
}

impl ReviewInputs {
    fn new(target: &Target) -> Result<Self, String> {
        let Some(profile) = target.at.profiles.get(&target.slug).cloned() else {
            return Err(format!(
                "project profile '{}' is not on master at {}",
                target.slug, target.commit
            ));
        };
        let files = target
            .at
            .folders
            .get(&target.slug)
            .cloned()
            .unwrap_or_default();
        let source = &target.source;
        let store = source.profiles().store().clone();
        let machine = plan_machine(
            source,
            &target.project,
            &target.slug,
            &target.commit,
            &target.at,
            &profile,
        );
        Ok(Self {
            store,
            project: target.project.clone(),
            project_name: target.project_name.clone(),
            slug: target.slug.clone(),
            commit: target.commit.clone(),
            profile,
            files,
            left_out: target
                .at
                .left_out
                .get(&target.slug)
                .cloned()
                .unwrap_or_default(),
            machine,
            timers: target.timers.clone(),
            show_only: target.show_only,
        })
    }
}

/// The machine `profile` (slug `slug` of `at`, read at `commit`) is planned for, with no path
/// looked at.
pub(crate) fn plan_machine(
    source: &ProfileLaneSource,
    project: &str,
    slug: &str,
    commit: &str,
    at: &CommitProfiles,
    profile: &Profile,
) -> PlanMachine {
    let tokens = source.machine_tokens();
    let values = ProfileAt {
        profile,
        slug,
        kinds: at.kinds.as_ref(),
    };
    let scope = values.scope(project, tokens, None);
    let store = source.profiles().store();
    let env_dir = crate::install::env_dir(store, project, slug)
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_default();
    PlanMachine {
        scope,
        os: source.facts().os(),
        lane_dirs: lane_dirs(source, project, slug, commit, values),
        env_dir,
        paths: BTreeMap::new(),
    }
}

/// The paths installing `target`'s profile names, as they expand on this machine: what an
/// uninstall with no install record lists. Empty when master at the pinned commit lacks it.
pub(crate) fn install_paths(target: &Target) -> BTreeSet<String> {
    match ReviewInputs::new(target) {
        Ok(inputs) => paths_needed(&inputs.profile, &inputs.files, &inputs.machine),
        Err(_) => BTreeSet::new(),
    }
}

/// The directories `{loc.lanes.<kind>.*.<dir>}` stands for: each lane's applied row when the
/// profile is the active one and the writer keeps the row, else what the profile gives it.
fn lane_dirs(
    source: &ProfileLaneSource,
    project: &str,
    slug: &str,
    commit: &str,
    at: ProfileAt<'_>,
) -> BTreeMap<String, Vec<String>> {
    let active = source
        .profiles()
        .active(project)
        .is_some_and(|active| active.slug == slug);
    let master = Master {
        project,
        commit,
        at,
        machine: source.machine_tokens(),
    };
    let mut dirs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for lane in master.lanes() {
        let row = active
            .then(|| source.applied_lane(project, &lane))
            .flatten()
            .unwrap_or_else(|| master.lane(&lane));
        for (name, path) in row.locations {
            if name.starts_with("tree:") || name.ends_with("-base") {
                continue;
            }
            dirs.entry(format!("lanes.{}.*.{name}", lane.kind))
                .or_default()
                .push(path);
        }
    }
    dirs
}

/// Reads the store and the machine for the review. Blocks: runs off the main thread.
fn prepare(inputs: ReviewInputs) -> Review {
    let ReviewInputs {
        store,
        project,
        project_name,
        slug,
        commit,
        profile,
        files,
        left_out,
        machine,
        timers,
        show_only,
    } = inputs;
    let (confirmed, comparison) = match store.read_confirmation(&project, &slug) {
        Ok(confirmed) => {
            let comparison =
                bongos_project_profile_model::confirmation::compare(&files, confirmed.as_ref());
            (confirmed, comparison)
        }
        Err(error) => {
            log::warn!(
                "project profile: the confirmation of {slug} in {project} cannot be read \
                 ({error:#}); it is reviewed as new"
            );
            let changed: Vec<String> = files.keys().cloned().collect();
            (
                None,
                Comparison::Differs {
                    scripts_changed: changed.clone(),
                    changed,
                },
            )
        }
    };
    let diff = match &comparison {
        Comparison::Differs { changed, .. } => diff_text(&files, confirmed.as_ref(), changed),
        Comparison::Never | Comparison::Same => String::new(),
    };
    let manifest = store
        .read_manifest(&project, &slug)
        .unwrap_or_else(|error| {
            log::warn!(
                "project profile: the manifest of {slug} in {project} cannot be read: {error:#}"
            );
            None
        });
    let plan = plan_here(&profile, &files, manifest.as_ref(), machine.clone());
    let own = |name: &str| own_adapter_in(&files, name);
    let inputs = TimerInputs {
        profile: &profile,
        own: &own,
        os: &machine.os,
        setup: &timers,
        project: &project,
        project_name: &project_name,
        slug: &slug,
    };
    let refusals = timer_refusals(&plan, &inputs);
    let cli = (timers.cli)();
    let shown = Shown {
        project: &project,
        slug: &slug,
        commit: &commit,
        profile: &profile,
        files: &files,
        left_out: &left_out,
        comparison: &comparison,
        diff: &diff,
        plan: &plan,
        refusals: &refusals,
        os: &machine.os,
        user: &timers.user,
        cli: cli.as_ref().map_err(String::as_str),
        show_only,
    };
    let (text, file_rows) = shown.text();
    Review {
        profile,
        files,
        left_out,
        comparison,
        machine,
        plan,
        refusals,
        text,
        file_rows,
    }
}

/// The unified diff of every file of `changed`, from the confirmed copy to master.
pub(crate) fn diff_text(
    files: &Files,
    confirmed: Option<&Confirmed>,
    changed: &[String],
) -> String {
    let mut out = String::new();
    for path in changed {
        let old = confirmed.and_then(|confirmed| confirmed.files.get(path));
        let new = files.get(path);
        out.push_str(&format!("--- confirmed {path}\n+++ master {path}\n"));
        match (old, new) {
            (None, Some(_)) => out.push_str("(a new file)\n"),
            (Some(_), None) => out.push_str("(removed on master)\n"),
            _ => {}
        }
        let old = String::from_utf8_lossy(old.map(Vec::as_slice).unwrap_or_default());
        let new = String::from_utf8_lossy(new.map(Vec::as_slice).unwrap_or_default());
        let diff = language::unified_diff(&old, &new);
        out.push_str(&diff);
        if !diff.ends_with('\n') && !diff.is_empty() {
            out.push('\n');
        }
    }
    out
}

/// Everything the text of the view is made from.
struct Shown<'a> {
    project: &'a str,
    slug: &'a str,
    commit: &'a str,
    profile: &'a Profile,
    files: &'a Files,
    left_out: &'a [(String, String)],
    comparison: &'a Comparison,
    diff: &'a str,
    plan: &'a InstallPlan,
    refusals: &'a [FailedStep],
    os: &'a str,
    user: &'a str,
    cli: Result<&'a PathBuf, &'a str>,
    show_only: bool,
}

/// The lines of the view, with the file each row names.
#[derive(Default)]
struct Lines {
    text: String,
    row: u32,
    files: BTreeMap<u32, String>,
}

impl Lines {
    fn line(&mut self, line: impl AsRef<str>) {
        for part in line.as_ref().split('\n') {
            self.text.push_str(part);
            self.text.push('\n');
            self.row += 1;
        }
    }

    fn file(&mut self, label: &str, path: &str, files: &Files) {
        let normalized = normalize(path);
        if let Some(normalized) = normalized.filter(|path| files.contains_key(path)) {
            self.files.insert(self.row, normalized);
            self.line(format!("     {label}: {path} (enter opens it)"));
        } else {
            self.line(format!("     {label}: {path} (not in the profile folder)"));
        }
    }
}

impl Shown<'_> {
    fn text(&self) -> (String, BTreeMap<u32, String>) {
        let mut out = Lines::default();
        let name = &self.profile.name;
        let (slug, project, commit) = (self.slug, self.project, self.commit);
        out.line(format!(
            "Install project profile {name} ({slug}) of project {project} at master commit \
             {commit}"
        ));
        if let Some(description) = &self.profile.description {
            out.line(description);
        }
        out.line("");
        match self.comparison {
            Comparison::Never => out.line(NEVER_HEADER),
            Comparison::Same => out.line("Unchanged since you confirmed it."),
            Comparison::Differs { changed, .. } => {
                out.line(format!(
                    "Changed since you confirmed it: {}. Review the changes before you continue.",
                    changed.join(", ")
                ));
                out.line("");
                out.line(self.diff.trim_end_matches('\n'));
            }
        }
        if self.show_only {
            out.line("");
            out.line("Show only: nothing is installed from this view.");
        }
        out.line("");
        if self.plan.machine_check.is_empty() {
            out.line("Machine check: ok");
        } else {
            out.line("Machine check failed:");
            for problem in &self.plan.machine_check {
                out.line(format!("  - {problem}"));
            }
            if !self.show_only {
                out.line("  Press A to install anyway.");
            }
        }
        if !self.left_out.is_empty() {
            out.line("");
            out.line(
                "Left out of the profile folder (not shown, not confirmed, not installed; the \
                 profile is not complete):",
            );
            for (path, why) in self.left_out {
                out.line(format!("  - profiles/{slug}/{path}: {why}"));
            }
        }
        out.line("");
        if self.plan.lines.is_empty() {
            out.line("Plan: nothing to install.");
        } else {
            out.line("Plan:");
        }
        for (index, line) in self.plan.lines.iter().enumerate() {
            let mut marks = Vec::new();
            match &line.state {
                LineState::Will => {}
                LineState::AlreadySatisfied => marks.push("already satisfied".to_string()),
                LineState::Replaces { path } => marks.push(format!("replaces {path}")),
                LineState::Exists { .. } => marks.push("exists, not created by bongos".to_string()),
            }
            if line.undo == Undo::None {
                marks.push("no undo declared".to_string());
            }
            let marks = if marks.is_empty() {
                String::new()
            } else {
                format!(" [{}]", marks.join("; "))
            };
            out.line(format!("  {}. {}{marks}", index + 1, line.text));
            if !line.variable_names.is_empty() {
                out.line(format!(
                    "     variables: {}",
                    line.variable_names.join(", ")
                ));
            }
            if !line.secret_names.is_empty() {
                out.line(format!(
                    "     secrets (names only): {}",
                    line.secret_names.join(", ")
                ));
            }
            if let Some(problem) = &line.problem {
                out.line(format!("     cannot run: {problem}"));
            }
            match &line.action {
                Planned::RunCommand {
                    script,
                    skip_if,
                    undo,
                    ..
                } => {
                    out.file("script", script, self.files);
                    if let Some(skip_if) = skip_if {
                        out.file("skip check", skip_if, self.files);
                    }
                    if let Some(undo) = undo {
                        out.file("undo script", undo, self.files);
                    }
                }
                Planned::WriteFile { template, .. } => {
                    out.file("template", template, self.files);
                }
                Planned::InstallTimer { timer } => self.timer_lines(&mut out, timer),
                Planned::MakeDirectory { .. }
                | Planned::MakeLink { .. }
                | Planned::SetVariable { .. } => {}
            }
        }
        if !self.refusals.is_empty() {
            out.line("");
            out.line("Cannot install here:");
            for refusal in self.refusals {
                out.line(format!(
                    "  step {} ({}): {}",
                    refusal.step, refusal.action_id, refusal.message
                ));
            }
        }
        out.line("");
        out.line(self.keys());
        (out.text, out.files)
    }

    fn timer_lines(&self, out: &mut Lines, timer: &str) {
        let Some(spec) = self.profile.timers.get(timer) else {
            return;
        };
        out.line(format!("     schedule: {}", schedule_text(spec)));
        match self.cli {
            Ok(cli) => out.line(format!(
                "     runs: {}",
                trigger_exec(&cli.to_string_lossy(), timer, self.project).join(" ")
            )),
            Err(why) => out.line(format!("     runs: the bongos command, which {why}")),
        }
        if spec.logged_out == Some(true) {
            if self.os.eq_ignore_ascii_case("macos") {
                out.line("     logged out: on macOS timers run only while you are logged in");
            } else {
                out.line(format!(
                    "     logged out: runs while you are logged out; the install turns on \
                     running while logged out for user {} when it is off",
                    self.user
                ));
            }
        }
    }

    fn keys(&self) -> String {
        let mut keys = vec!["enter: open the script or template on this line"];
        if !self.show_only {
            if self.plan.machine_check.is_empty() {
                keys.push("y: confirm and install");
            } else {
                keys.push("A: install anyway");
            }
        }
        keys.push("q: close");
        format!("Keys: {}", keys.join(", "))
    }
}

/// The schedule of a timer, as its `[timers]` table says it.
fn schedule_text(timer: &Timer) -> String {
    let mut parts = Vec::new();
    if !timer.at.is_empty() {
        let days = if timer.days.is_empty() {
            "every day".to_string()
        } else {
            format!("on {}", timer.days.join(", "))
        };
        parts.push(format!("at {} {days}", timer.at.join(", ")));
    }
    if let Some(every) = &timer.every {
        parts.push(format!("every {every}"));
    }
    if parts.is_empty() {
        parts.push("none".to_string());
    }
    let mut text = parts.join("; ");
    if timer.catch_up == Some(true) {
        text.push_str(" (a missed run runs at the next start)");
    }
    text
}

/// "Installed 5 of 5. Verify: all 23 requirements ok."
pub fn result_text(outcome: &Outcome, report: &VerifyReport) -> String {
    let installed = match outcome.failed.first() {
        None => format!("Installed {} of {}.", outcome.done, outcome.total),
        Some(failed) => format!(
            "Installed {} of {}; step {} failed: {}.",
            outcome.done, outcome.total, failed.step, failed.message
        ),
    };
    format!("{installed} {}", verify_text(report))
}

fn verify_text(report: &VerifyReport) -> String {
    if report.profile.is_none() {
        return format!(
            "Verify: {}.",
            report.note.as_deref().unwrap_or("nothing ran")
        );
    }
    let total = report.results.len();
    let (ok, failed, skipped) = report.counts();
    if failed == 0 && skipped == 0 {
        format!("Verify: all {total} requirements ok.")
    } else {
        format!("Verify: {ok} of {total} requirements ok, {failed} failed, {skipped} skipped.")
    }
}

/// The partial report under the result line: every failed step and every failed requirement.
fn detail_lines(outcome: &Outcome, report: &VerifyReport) -> Vec<String> {
    let mut lines: Vec<String> = outcome
        .failed
        .iter()
        .map(|failed| {
            format!(
                "  step {} ({}) failed: {}",
                failed.step, failed.action_id, failed.message
            )
        })
        .collect();
    for result in &report.results {
        if let Status::Failed { message, .. } = &result.status {
            lines.push(format!("  verify {}: {message}", result.id));
        }
    }
    lines
}

/// The result line and the partial report under it: what the view shows and the store keeps.
fn result_lines(outcome: &Outcome, report: &VerifyReport) -> Vec<String> {
    let mut lines = vec![result_text(outcome, report)];
    lines.extend(detail_lines(outcome, report));
    lines
}

/// Stores `lines` as the result of the last install of `slug`, off the main thread.
async fn store_result(
    store: Store,
    project: String,
    slug: String,
    lines: &[String],
    cx: &AsyncApp,
) {
    let mut text = lines.join("\n");
    text.push('\n');
    let stored = cx
        .background_spawn(async move { store.write_last_install(&project, &slug, &text) })
        .await;
    if let Err(error) = stored {
        log::warn!("project profile: the install result was not stored: {error:#}");
    }
}

/// Whether the install writes a confirmation first.
enum Confirming {
    /// A person confirmed in the view: the confirmation is written from the bytes shown, with
    /// the marker of the window action that confirmed.
    Person {
        by: String,
        person: PersonAtKeyboard,
    },
    /// The confirmed copy already holds the bytes shown (an unchanged profile).
    AlreadyConfirmed,
}

/// What an install runs with, all of it fixed when the view opened.
struct Job {
    store: Store,
    repos: Arc<dyn ProfileRepos>,
    project: String,
    project_name: String,
    repository: Option<String>,
    slug: String,
    commit: String,
    profile: Arc<Profile>,
    files: Arc<Files>,
    machine: PlanMachine,
    shown: InstallPlan,
    facts: Arc<dyn MachineFacts>,
    options: Options,
    timers: TimerSetup,
    writer: Option<Arc<StateWriter>>,
    now: Arc<dyn Fn() -> chrono::DateTime<chrono::Utc> + Send + Sync>,
    overridden: bool,
}

impl Job {
    fn new(target: &Target, review: &Review, options: Options, overridden: bool) -> Self {
        let source = &target.source;
        let profiles = source.profiles().clone();
        Self {
            store: profiles.store().clone(),
            repos: source.repos().clone(),
            project: target.project.clone(),
            project_name: target.project_name.clone(),
            repository: target.repository.clone(),
            slug: target.slug.clone(),
            commit: target.commit.clone(),
            profile: review.profile.clone(),
            files: review.files.clone(),
            machine: review.machine.clone(),
            shown: review.plan.clone(),
            facts: source.facts(),
            options,
            timers: target.timers.clone(),
            writer: source.repos().writer(&target.project),
            now: Arc::new(move || profiles.now()),
            overridden,
        }
    }

    /// Why the first timer line of `plan` cannot be installed now, if one cannot.
    fn timer_refusal(&self, plan: &InstallPlan) -> Option<String> {
        let own = |name: &str| own_adapter_in(&self.files, name);
        let inputs = TimerInputs {
            profile: &self.profile,
            own: &own,
            os: &self.machine.os,
            setup: &self.timers,
            project: &self.project,
            project_name: &self.project_name,
            slug: &self.slug,
        };
        timer_refusals(plan, &inputs).first().map(|refusal| {
            format!(
                "cannot install: step {} ({}): {}",
                refusal.step, refusal.action_id, refusal.message
            )
        })
    }
}

/// Installs what the view showed, in order: the lock, master still at the pinned commit, the
/// plan made again under the lock equal to the plan shown, the confirmation from the bytes shown
/// (for a person's confirmation), the confirmed copy read back holding exactly those bytes, then
/// the plan. Nothing is written before every check passes.
async fn install(job: Job, confirming: Confirming) -> Result<Outcome, String> {
    let lock = job
        .store
        .lock_install(&job.project)
        .map_err(|error| format!("{error:#}"))?;
    if job.repos.verified_commit(&job.project).as_deref() != Some(job.commit.as_str()) {
        return Err(MASTER_MOVED.to_string());
    }
    let manifest = job
        .store
        .read_manifest(&job.project, &job.slug)
        .map_err(|error| format!("{error:#}"))?;
    let plan = plan_here(
        &job.profile,
        &job.files,
        manifest.as_ref(),
        job.machine.clone(),
    );
    if plan != job.shown {
        return Err(MACHINE_CHANGED.to_string());
    }
    // A timer line that cannot be installed now refuses the install before the confirmation is
    // written (the scheduler or the bongos command may have gone since the view opened).
    if let Some(refusal) = job.timer_refusal(&plan) {
        return Err(refusal);
    }
    if let Confirming::Person { by, person } = confirming {
        job.store
            .write_confirmation(
                &job.project,
                &job.slug,
                &job.commit,
                (job.now)(),
                &by,
                &job.files,
                person,
            )
            .map_err(|error| format!("the confirmation could not be written: {error:#}"))?;
    }
    let copy = ConfirmedCopy::read(&job.store, &job.project, &job.slug)
        .map_err(|error| format!("{error:#}"))?
        .ok_or_else(|| "nothing was confirmed; nothing was installed".to_string())?;
    let confirmed = copy.confirmed();
    let holds_shown = confirmed.files == *job.files
        && confirmed.record.files.len() == job.files.len()
        && confirmed.mismatched().is_empty()
        && copy.profile().is_some();
    if !holds_shown {
        return Err(
            "the confirmed copy does not hold the files shown; nothing was installed".to_string(),
        );
    }
    let context = InstallContext {
        store: job.store.clone(),
        project: job.project.clone(),
        project_name: job.project_name.clone(),
        slug: job.slug.clone(),
        commit: job.commit.clone(),
        repository: job.repository.clone(),
        copy: Arc::new(copy),
        facts: job.facts.clone(),
        command_timeout: job.options.command_timeout,
        output_tail_bytes: job.options.output_tail_bytes,
        machine_check_overridden: job.overridden,
        writer: job.writer.clone(),
        now: job.now.clone(),
        timers: job.timers.clone(),
    };
    let outcome = run_held(&plan, &Choices::default(), &context, &lock)
        .await
        .map_err(|error| format!("{error:#}"))?;
    drop(lock);
    Ok(outcome)
}

/// Where the view stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Review,
    Installing,
    Finished,
}

/// What the view tells the workspace.
pub enum InstallViewEvent {
    Close,
}

/// What the view is about: an install to confirm, or an uninstall.
enum Kind {
    Install(Box<Installing>),
    Uninstall(Box<UninstallTarget>),
}

/// The install the view shows.
struct Installing {
    target: Target,
    review: Review,
    options: Options,
}

/// The uninstall the view shows (D13): what runs it, and the lines shown, `None` when there is
/// no install record. The view always asks.
pub(crate) struct UninstallTarget {
    pub context: Arc<UninstallContext>,
    pub lines: Option<Vec<UninstallLine>>,
    pub text: String,
    pub profiles: ProjectProfiles,
}

/// The confirmation view of one profile at one commit, or of an uninstall.
pub struct ProfileInstallView {
    kind: Kind,
    /// The text of the review, under which the status lines go.
    body: String,
    workspace: WeakEntity<Workspace>,
    buffer: Entity<Buffer>,
    editor: Entity<Editor>,
    status: Vec<String>,
    phase: Phase,
    /// Master moved past the pinned commit.
    moved: bool,
    /// The view was drawn with the review. This refuses only a `y` that comes before the first
    /// draw; that the person sees the diff of changed files first is guaranteed by its place in
    /// the buffer: right under the title, above the machine check, the plan and the keys, where
    /// the view opens with the cursor at its start.
    presented: bool,
    /// Whether `q` closed it.
    closed: bool,
    _watch: Task<()>,
}

impl EventEmitter<InstallViewEvent> for ProfileInstallView {}

impl ProfileInstallView {
    pub(crate) fn new(
        target: Target,
        review: Review,
        options: Options,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = review.text.clone();
        let watch = Self::watch_master(&target, cx);
        let kind = Kind::Install(Box::new(Installing {
            target,
            review,
            options,
        }));
        Self::with_kind(kind, text, watch, workspace, window, cx)
    }

    /// The view of an uninstall: it always asks before anything is removed.
    pub(crate) fn new_uninstall(
        target: UninstallTarget,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let text = target.text.clone();
        let kind = Kind::Uninstall(Box::new(target));
        Self::with_kind(kind, text, Task::ready(()), workspace, window, cx)
    }

    fn with_kind(
        kind: Kind,
        text: String,
        watch: Task<()>,
        workspace: WeakEntity<Workspace>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::local(text.clone(), cx);
            buffer.set_capability(Capability::ReadOnly, cx);
            buffer
        });
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer.clone(), None, window, cx);
            editor.set_read_only(true);
            editor
        });
        Self {
            kind,
            body: text,
            workspace,
            buffer,
            editor,
            status: Vec::new(),
            phase: Phase::Review,
            moved: false,
            presented: false,
            closed: false,
            _watch: watch,
        }
    }

    /// Marks the view stale once master's verified commit moves past the pinned one.
    fn watch_master(target: &Target, cx: &mut Context<Self>) -> Task<()> {
        let Some(mut events) = target.source.repos().repo_events(&target.project) else {
            return Task::ready(());
        };
        let pinned = target.commit.clone();
        cx.spawn(async move |this, cx| {
            while let Some(event) = events.next().await {
                let RepoEvent::VerifiedCommitChanged { commit } = event else {
                    continue;
                };
                if commit == pinned {
                    continue;
                }
                let updated = this.update(cx, |this, cx| {
                    if !this.moved {
                        this.moved = true;
                        this.show_status(
                            vec![format!("{MASTER_MOVED} (master is at {commit})")],
                            cx,
                        );
                    }
                });
                if updated.is_err() {
                    return;
                }
            }
        })
    }

    /// The text of the view now.
    pub fn text(&self, cx: &App) -> String {
        self.buffer.read(cx).text()
    }

    /// Whether `q` closed the view.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    fn show_status(&mut self, lines: Vec<String>, cx: &mut Context<Self>) {
        self.status = lines;
        let mut text = self.body.clone();
        if !self.status.is_empty() {
            text.push('\n');
            for line in &self.status {
                text.push_str(line);
                text.push('\n');
            }
        }
        self.buffer
            .update(cx, |buffer, cx| buffer.set_text(text, cx));
        cx.notify();
    }

    /// Why `y` (or `A` when `anyway`) is refused now; `None` when it may go on.
    fn refusal(&self, anyway: bool) -> Option<String> {
        let Kind::Install(installing) = &self.kind else {
            return None;
        };
        let Installing { target, review, .. } = &**installing;
        if target.show_only {
            return Some(SHOW_ONLY.to_string());
        }
        match self.phase {
            Phase::Review => {}
            Phase::Installing => return Some("the install is running".to_string()),
            Phase::Finished => {
                return Some(
                    "this install has run; run project profile: install again to review"
                        .to_string(),
                );
            }
        }
        if self.moved {
            return Some(MASTER_MOVED.to_string());
        }
        if matches!(review.comparison, Comparison::Differs { .. }) && !self.presented {
            return Some(DIFF_FIRST.to_string());
        }
        let failed = !review.plan.machine_check.is_empty();
        if failed && !anyway {
            return Some(NEEDS_ANYWAY.to_string());
        }
        if anyway && !failed {
            return Some(ANYWAY_NOT_OFFERED.to_string());
        }
        if let Some(refusal) = review.refusals.first() {
            return Some(format!(
                "cannot install: step {} ({}): {}",
                refusal.step, refusal.action_id, refusal.message
            ));
        }
        None
    }

    /// `y` (`anyway` false) and `A` (`anyway` true): confirms what is shown and installs it.
    /// Only a window action makes the [`PersonAtKeyboard`] this takes.
    fn confirm(&mut self, anyway: bool, person: PersonAtKeyboard, cx: &mut Context<Self>) {
        if let Kind::Uninstall(_) = &self.kind {
            if anyway {
                self.show_status(vec![format!("Not removed: {ANYWAY_NOT_OFFERED}.")], cx);
            } else {
                self.confirm_uninstall(cx);
            }
            return;
        }
        if let Some(refusal) = self.refusal(anyway) {
            self.show_status(vec![format!("Not installed: {refusal}.")], cx);
            return;
        }
        let mut person = WorkContext::at_keyboard(person);
        let by = person.by.clone();
        let Some(person) = person.take_attestation() else {
            return;
        };
        let Kind::Install(installing) = &self.kind else {
            return;
        };
        let Installing {
            target,
            review,
            options,
        } = &**installing;
        let job = Job::new(target, review, *options, anyway);
        let store = job.store.clone();
        let source = target.source.clone();
        let project = target.project.clone();
        let slug = target.slug.clone();
        self.phase = Phase::Installing;
        self.show_status(vec!["Installing...".to_string()], cx);
        let installing = cx.background_spawn(install(job, Confirming::Person { by, person }));
        // Detached, not held by the view: closing the tab must not cancel an install midway
        // (which would release the install lock while a command still runs and leave its lines
        // started) nor the verify after it. The view hears the result while it is still open.
        cx.spawn(async move |this, cx| {
            let installed = installing.await;
            let outcome = match installed {
                Ok(outcome) => outcome,
                Err(message) => {
                    this.update(cx, |this, cx| {
                        this.phase = Phase::Review;
                        if message == MASTER_MOVED {
                            this.moved = true;
                        }
                        this.show_status(vec![format!("Not installed: {message}.")], cx);
                    })
                    .ok();
                    return;
                }
            };
            this.update(cx, |this, cx| {
                this.show_status(vec![format!("{} Verifying...", outcome.report())], cx);
            })
            .ok();
            let verifying = cx.update(|cx| source.verify(&project, VerifyScope::Fast, cx));
            let report = verifying.await;
            let lines = result_lines(&outcome, &report);
            store_result(store, project, slug, &lines, cx).await;
            this.update(cx, |this, cx| {
                this.phase = Phase::Finished;
                this.show_status(lines, cx);
            })
            .ok();
        })
        .detach();
    }

    /// `y` on an uninstall: runs it detached, under the install lock, against the lines shown;
    /// the view hears the result while it is still open.
    fn confirm_uninstall(&mut self, cx: &mut Context<Self>) {
        let Kind::Uninstall(target) = &self.kind else {
            return;
        };
        match self.phase {
            Phase::Review => {}
            Phase::Installing => {
                self.show_status(vec!["The uninstall is running.".to_string()], cx);
                return;
            }
            Phase::Finished => {
                self.show_status(
                    vec![
                        "This uninstall has run; run project profile: uninstall again to review"
                            .to_string(),
                    ],
                    cx,
                );
                return;
            }
        }
        let Some(lines) = target.lines.clone() else {
            self.show_status(vec![format!("{NO_MANIFEST}.")], cx);
            return;
        };
        let context = target.context.clone();
        let profiles = target.profiles.clone();
        self.phase = Phase::Installing;
        self.show_status(vec!["Uninstalling...".to_string()], cx);
        let running = cx.background_spawn(async move {
            crate::uninstall::run(&context, Some(&lines))
                .await
                .map(|outcome| (outcome, context))
        });
        // Detached, as an install is: closing the tab must not stop an uninstall midway.
        cx.spawn(async move |this, cx| {
            let (lines, finished) = match running.await {
                Ok((outcome, context)) => {
                    profiles.emit(ProfileEvent::Uninstalled {
                        project: context.project.clone(),
                        slug: context.slug.clone(),
                        report: outcome.report(),
                        removed: outcome.manifest_removed,
                    });
                    (outcome.report_lines(), true)
                }
                Err(message) => (vec![format!("Not removed: {message}.")], false),
            };
            this.update(cx, |this, cx| {
                this.phase = if finished {
                    Phase::Finished
                } else {
                    Phase::Review
                };
                this.show_status(lines, cx);
            })
            .ok();
        })
        .detach();
    }

    /// `q`: closes the view; nothing runs. Refused while the install runs.
    fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.phase == Phase::Installing {
            let what = match self.kind {
                Kind::Install(_) => "install",
                Kind::Uninstall(_) => "uninstall",
            };
            self.show_status(
                vec![format!(
                    "The {what} is running; the view closes once it ends."
                )],
                cx,
            );
            return;
        }
        self.closed = true;
        cx.emit(InstallViewEvent::Close);
    }

    /// The script or template named on `row`.
    fn file_on_row(&self, row: u32) -> Option<&String> {
        match &self.kind {
            Kind::Install(installing) => installing.review.file_rows.get(&row),
            Kind::Uninstall(_) => None,
        }
    }

    /// `enter`: opens the script or template named on the cursor's line, read-only, with the
    /// bytes shown.
    fn open_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        });
        let Some(path) = self.file_on_row(row).cloned() else {
            let mut lines = self.status.clone();
            lines.push("No script or template is named on this line.".to_string());
            self.show_status(lines, cx);
            return;
        };
        let Kind::Install(installing) = &self.kind else {
            return;
        };
        let bytes = installing
            .review
            .files
            .get(&path)
            .cloned()
            .unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let title = format!(
            "profiles/{}/{path} at {}",
            installing.target.slug,
            short(&installing.target.commit)
        );
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    bongos_lanes::open_text_buffer(title, text, workspace, window, cx)
                })
                .ok();
        });
    }
}

fn short(commit: &str) -> &str {
    commit.get(..12).unwrap_or(commit)
}

impl Render for ProfileInstallView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Drawn: the diff, which `Shown::text` puts at the top of the buffer, is on screen.
        self.presented = true;
        div()
            .key_context(KEY_CONTEXT)
            .on_action(
                cx.listener(|this, _: &project_profile_install::Confirm, window, cx| {
                    this.confirm(false, PersonAtKeyboard::from_action(window, cx), cx)
                }),
            )
            .on_action(cx.listener(
                |this, _: &project_profile_install::InstallAnyway, window, cx| {
                    this.confirm(true, PersonAtKeyboard::from_action(window, cx), cx)
                },
            ))
            .on_action(
                cx.listener(|this, _: &project_profile_install::Cancel, _, cx| this.cancel(cx)),
            )
            .on_action(
                cx.listener(|this, _: &project_profile_install::OpenFile, window, cx| {
                    this.open_file(window, cx)
                }),
            )
            .size_full()
            .child(self.editor.clone())
    }
}

impl Focusable for ProfileInstallView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Item for ProfileInstallView {
    type Event = InstallViewEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        match &self.kind {
            Kind::Install(installing) => {
                format!("Install project profile {}", installing.target.slug).into()
            }
            Kind::Uninstall(target) => {
                format!("Uninstall project profile {}", target.context.slug).into()
            }
        }
    }

    fn to_item_events(event: &InstallViewEvent, f: &mut dyn FnMut(ItemEvent)) {
        match event {
            InstallViewEvent::Close => f(ItemEvent::CloseItem),
        }
    }
}

/// The profiles of `at` for the picker, best match for this machine first: (slug, label).
pub(crate) fn profile_choices(
    at: &CommitProfiles,
    facts: &dyn MachineFacts,
    host: &str,
) -> Vec<(String, String)> {
    let machine = Machine {
        host: host.to_string(),
        os: facts.os(),
        drive_labels: facts.labels(),
    };
    let listed: Vec<(&str, &bongos_project_profile_model::format::Expects)> = at
        .profiles
        .iter()
        .map(|(slug, profile)| (slug.as_str(), &profile.expects))
        .collect();
    suggest(&listed, &machine)
        .into_iter()
        .filter_map(|(slug, score)| {
            let profile = at.profiles.get(&slug)?;
            let mut label = format!("{} ({slug})", profile.name);
            if let Some(description) = &profile.description {
                label.push_str(&format!(": {description}"));
            }
            if score.host {
                label.push_str(" (matches this host)");
            }
            Some((slug, label))
        })
        .collect()
}

fn toast(workspace: &WeakEntity<Workspace>, message: String, cx: &mut App) {
    workspace
        .update(cx, |workspace, cx| {
            crate::actions::show_toast(workspace, &message, cx)
        })
        .ok();
}

/// `project profile: install` for `project`: pins master's verified commit, lets the person
/// pick a profile, then shows the view (or installs an unchanged confirmed profile, see
/// [`start`]). `show_only` opens the view with no `y`.
pub(crate) fn install_command(
    source: ProfileLaneSource,
    project: String,
    repository: Option<String>,
    show_only: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let options = Options::from_settings(cx);
    let repos = source.repos().clone();
    let scheduler = source.scheduler();
    cx.spawn_in(window, async move |workspace, cx| {
        let pinned = {
            let project = project.clone();
            cx.background_spawn(async move { repos.verified_commit(&project) })
                .await
        };
        let Some(commit) = pinned else {
            let message = "The project has no verified master commit yet".to_string();
            cx.update(|_, cx| toast(&workspace, message, cx)).ok();
            return;
        };
        let Ok(loading) = cx.update(|_, cx| source.load_commit(&project, &commit, cx)) else {
            return;
        };
        let Some(at) = loading.await else {
            let message = format!("Master commit {} cannot be read", short(&commit));
            cx.update(|_, cx| toast(&workspace, message, cx)).ok();
            return;
        };
        let facts = source.facts();
        let host = source.machine_tokens().host.clone();
        let listed = at.clone();
        let (choices, timers) = cx
            .background_spawn(async move {
                let mut timers = TimerSetup::here();
                timers.runner = scheduler;
                (profile_choices(&listed, &*facts, &host), timers)
            })
            .await;
        if choices.is_empty() {
            let message = format!("Master has no project profile at {}", short(&commit));
            cx.update(|_, cx| toast(&workspace, message, cx)).ok();
            return;
        }
        let (slugs, labels): (Vec<String>, Vec<String>) = choices.into_iter().unzip();
        workspace
            .update_in(cx, |workspace, window, cx| {
                let placeholder = if show_only {
                    "Show which project profile"
                } else {
                    "Install which project profile"
                };
                bongos_work::pick(
                    workspace,
                    placeholder,
                    labels,
                    0,
                    Box::new(move |index, _workspace, window, cx| {
                        let Some(slug) = slugs.get(index).cloned() else {
                            return;
                        };
                        let target = Target {
                            source,
                            project_name: project.clone(),
                            project,
                            repository,
                            slug,
                            commit,
                            at,
                            timers,
                            show_only,
                        };
                        open(target, options, window, cx);
                    }),
                    window,
                    cx,
                );
            })
            .ok();
    })
    .detach();
}

/// Starts the install of `target` and shows its view, or a toast with the result.
fn open(target: Target, options: Options, window: &mut Window, cx: &mut Context<Workspace>) {
    let started = start(target, options, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let started = started.await;
        workspace
            .update_in(cx, |workspace, window, cx| match started {
                Started::View(prepared) => {
                    let (target, review) = *prepared;
                    let weak = cx.entity().downgrade();
                    let view = cx.new(|cx| {
                        ProfileInstallView::new(target, review, options, weak, window, cx)
                    });
                    workspace.add_item_to_active_pane(Box::new(view), None, true, window, cx);
                }
                Started::Installed(result) => {
                    crate::actions::show_toast(workspace, &result, cx);
                }
                Started::Failed(message) => {
                    crate::actions::show_toast(
                        workspace,
                        &format!("Project profile not installed: {message}"),
                        cx,
                    );
                }
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
#[path = "install_view_tests.rs"]
mod tests;
