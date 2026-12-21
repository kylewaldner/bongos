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
//!   although the machine check failed (refused otherwise); `q` closes and runs nothing. The line
//!   choices act on the plan line under the cursor: `r` toggles "replace" on a line that
//!   replaces a different file or link, `b` toggles "bongos created this" on a line whose items
//!   already exist, and `l` unticks the logged-out line of a timer, so its install runs no
//!   `enable` command. On any other line they change nothing.
//! - Installing a profile while another profile of the project is installed here is a
//!   replacement: the other one's uninstall list, then this install's list, shown together
//!   and confirmed once. Under one install lock the uninstall runs first (each line recorded in
//!   its manifest as it runs); a failing line stops the replacement, nothing is rolled back, and
//!   installing again plans again. A replacement always shows the view.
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
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use bongos_project_profile_model::Profile;
use bongos_project_profile_model::catalog::{Machine, suggest};
use bongos_project_profile_model::confirmation::{Comparison, Confirmed, Files, normalize};
use bongos_project_profile_model::format::Timer;
use bongos_project_profile_model::manifest::{Manifest, PathState};
use bongos_project_profile_model::plan::{
    InstallPlan, LineState, PlanMachine, Planned, Undo, build, paths_needed,
};
use bongos_project_profile_model::scheduler::trigger_exec;
use bongos_project_profile_model::uninstall::{Disposition, Step, UninstallLine, report_counts};
use bongos_project_repo::{RepoEvent, StateWriter};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use editor::{Editor, SelectionEffects};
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
    Choices, FailedStep, InstallContext, Outcome, TimerInputs, look_at, own_adapter_in, path_state,
    plan_here, run_held, timer_refusals,
};
use crate::lane_source::ProfileLaneSource;
use crate::lane_values::ProfileAt;
use crate::machine_facts::MachineFacts;
use crate::profile_settings::ProjectProfileSettings;
use crate::profiles::{ProfileEvent, ProjectProfiles};
use crate::store::Store;
use crate::timers::TimerSetup;
use crate::uninstall::{LineEnd, NO_MANIFEST, UninstallContext, UninstallOutcome, same_plan};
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
            /// On a line that replaces a different file or link: toggles replacing it (its
            /// original is kept first).
            ToggleReplace,
            /// On a line whose items already exist: toggles recording them as made by bongos.
            ToggleCreated,
            /// On a timer that runs while logged out: unticks (or ticks again) turning on
            /// running while logged out.
            ToggleLoggedOut,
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

/// Why a line choice is refused in the show-only form or once the install ran.
pub const NO_CHOICES: &str = "nothing can be chosen in this view now";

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
    /// The settings' values; the defaults of `default.json` while the settings are not
    /// registered (the command line's tests).
    pub(crate) fn from_settings(cx: &App) -> Self {
        let Some(settings) = ProjectProfileSettings::try_get(cx) else {
            return Self {
                confirm_unchanged: true,
                command_timeout: Duration::from_secs(3600),
                output_tail_bytes: 16 * 1024,
            };
        };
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
    /// The index of the plan line each row of `text` belongs to, by row.
    pub line_rows: BTreeMap<u32, usize>,
    /// The profiles installed here that this install replaces: their uninstall lists run
    /// first.
    pub replaced: Vec<Replaced>,
    /// Why the profile installed here cannot be replaced (its install record cannot be read).
    pub replace_problem: Option<String>,
    /// The person's choices on the plan lines.
    pub choices: Choices,
    /// The diff of the changed files, shown first.
    diff: String,
    /// The bongos command a timer runs, or why it cannot be found.
    cli: Result<PathBuf, String>,
    /// The user logged-out running is turned on for.
    user: String,
}

/// A profile installed here that a replacement uninstalls first: what runs its uninstall and
/// the lines shown.
#[derive(Clone)]
pub(crate) struct Replaced {
    pub context: Arc<UninstallContext>,
    pub lines: Vec<UninstallLine>,
}

/// A choice the person makes on a plan line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineChoice {
    /// `r`: replace the different file or link at the line's path.
    Replace,
    /// `b`: record the items that exist as made by bongos.
    Created,
    /// `l`: leave running while logged out off for the line's timer.
    LoggedOut,
}

impl Review {
    /// Whether the view must be shown: anything but an unchanged confirmed profile with
    /// `confirm_unchanged` off and nothing to choose or warn about. A replacement always shows
    /// it.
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
            || !self.replaced.is_empty()
            || self.replace_problem.is_some()
    }

    /// Makes the text again, with the choices as they are now.
    fn render(&mut self, project: &str, slug: &str, commit: &str, show_only: bool) {
        let shown = Shown {
            project,
            slug,
            commit,
            profile: &self.profile,
            files: &self.files,
            left_out: &self.left_out,
            comparison: &self.comparison,
            diff: &self.diff,
            plan: &self.plan,
            refusals: &self.refusals,
            os: &self.machine.os,
            user: &self.user,
            cli: self.cli.as_ref().map_err(String::as_str),
            show_only,
            choices: &self.choices,
            replaced: &self.replaced,
            replace_problem: self.replace_problem.as_deref(),
        };
        let lines = shown.text();
        self.text = lines.text;
        self.file_rows = lines.files;
        self.line_rows = lines.plan_lines;
    }

    /// The timer of plan line `index` when it runs while logged out and this machine can turn
    /// that on.
    fn logged_out_timer(&self, index: usize) -> Option<&str> {
        let line = self.plan.lines.get(index)?;
        let Planned::InstallTimer { timer } = &line.action else {
            return None;
        };
        let spec = self.profile.timers.get(timer)?;
        (spec.logged_out == Some(true) && !self.machine.os.eq_ignore_ascii_case("macos"))
            .then_some(timer.as_str())
    }

    /// Toggles `choice` on plan line `index`. Answers what the line says now, or why the line
    /// has no such choice (nothing changes then).
    pub(crate) fn toggle(&mut self, choice: LineChoice, index: usize) -> Result<String, String> {
        let Some(line) = self.plan.lines.get(index) else {
            return Err(no_choice(choice));
        };
        let id = line.action_id.clone();
        let step = index + 1;
        let flip = |set: &mut BTreeSet<String>| {
            if !set.remove(&id) {
                set.insert(id.clone());
                true
            } else {
                false
            }
        };
        match choice {
            LineChoice::Replace => {
                let LineState::Replaces { path } = &line.state else {
                    return Err(no_choice(choice));
                };
                let path = path.clone();
                Ok(if flip(&mut self.choices.replace) {
                    format!(
                        "Step {step}: {path} is replaced; its original is kept in originals/{id}/                          first."
                    )
                } else {
                    format!("Step {step}: {path} is not replaced.")
                })
            }
            LineChoice::Created => {
                if !matches!(line.state, LineState::Exists { .. }) {
                    return Err(no_choice(choice));
                }
                Ok(if flip(&mut self.choices.created) {
                    format!("Step {step}: recorded as created by bongos; an uninstall removes it.")
                } else {
                    format!("Step {step}: recorded as existing before; an uninstall keeps it.")
                })
            }
            LineChoice::LoggedOut => {
                let Some(timer) = self.logged_out_timer(index).map(str::to_string) else {
                    return Err(no_choice(choice));
                };
                Ok(if flip(&mut self.choices.skip_logged_out) {
                    format!(
                        "Step {step}: running while logged out is left off; timer {timer} runs                          only while you are logged in."
                    )
                } else {
                    format!("Step {step}: running while logged out is turned on when it is off.")
                })
            }
        }
    }
}

/// Why a line has no `choice`.
fn no_choice(choice: LineChoice) -> String {
    match choice {
        LineChoice::Replace => "No replace choice on this line: only a line that replaces a \
                                different file or link has one"
            .to_string(),
        LineChoice::Created => "No \"bongos created this\" choice on this line: only a line \
                                whose items already exist has one"
            .to_string(),
        LineChoice::LoggedOut => "No logged-out line here: only a timer that runs while you \
                                  are logged out has one"
            .to_string(),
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
    let mut inputs = match ReviewInputs::new(&target) {
        Ok(inputs) => inputs,
        Err(message) => return Task::ready(Started::Failed(message)),
    };
    inputs.uninstall = Some(crate::installed_view::uninstall_context(
        &target.source,
        &target.project,
        &target.project_name,
        &target.slug,
        crate::installed_view::location_of(&target.project, cx),
        cx,
    ));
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
            Ok(ran) => {
                let lines = finish(&target, &ran, cx).await;
                Started::Installed(lines.first().cloned().unwrap_or_default())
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
    /// What the uninstall of a profile this install replaces runs with (its slug and name
    /// are set per profile); `None` plans no replacement.
    uninstall: Option<UninstallContext>,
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
            uninstall: None,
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
        uninstall,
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
    let (replaced, replace_problem) = match uninstall {
        Some(base) => replaced_here(&store, &project, &slug, &base),
        None => (Vec::new(), None),
    };
    let removing: Vec<UninstallLine> = replaced
        .iter()
        .flat_map(|replaced| replaced.lines.iter().cloned())
        .collect();
    let plan = plan_replacing(
        &profile,
        &files,
        manifest.as_ref(),
        machine.clone(),
        &removing,
    );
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
    let mut review = Review {
        profile,
        files,
        left_out,
        comparison,
        machine,
        plan,
        refusals,
        text: String::new(),
        file_rows: BTreeMap::new(),
        line_rows: BTreeMap::new(),
        replaced,
        replace_problem,
        choices: Choices::default(),
        diff,
        cli,
        user: timers.user.clone(),
    };
    review.render(&project, &slug, &commit, show_only);
    review
}

/// The other profiles of `project` installed here, each with its uninstall list as the machine
/// is now, or why one cannot be replaced. `base` is what their uninstall runs with.
fn replaced_here(
    store: &Store,
    project: &str,
    slug: &str,
    base: &UninstallContext,
) -> (Vec<Replaced>, Option<String>) {
    let now = crate::install::stamp((base.now)());
    let mut replaced = Vec::new();
    for installed in store.installed_in(project) {
        if installed.slug == slug {
            continue;
        }
        let manifest = match installed.manifest {
            Ok(manifest) => manifest,
            Err(why) => {
                return (
                    replaced,
                    Some(format!(
                        "the install record of project profile {} cannot be read ({why}); it \
                         cannot be replaced",
                        installed.slug
                    )),
                );
            }
        };
        let lines = match crate::uninstall::plan_here(store, project, &installed.slug, &now) {
            Ok(Some(lines)) => lines,
            Ok(None) => continue,
            Err(error) => {
                return (
                    replaced,
                    Some(format!(
                        "the install record of project profile {} cannot be read ({error:#}); \
                         it cannot be replaced",
                        installed.slug
                    )),
                );
            }
        };
        let mut context = base.clone();
        context.slug = installed.slug.clone();
        if !manifest.project_name.is_empty() {
            context.project_name = manifest.project_name;
        }
        replaced.push(Replaced {
            context: Arc::new(context),
            lines,
        });
    }
    (replaced, None)
}

/// The plan of installing `profile` here as the machine will be once `removing` (the uninstall
/// lists of the profiles it replaces) has run: a path those lists remove counts as missing, and
/// one they put an original back at as that original.
fn plan_replacing(
    profile: &Profile,
    files: &Files,
    manifest: Option<&Manifest>,
    mut machine: PlanMachine,
    removing: &[UninstallLine],
) -> InstallPlan {
    if removing.is_empty() {
        return plan_here(profile, files, manifest, machine);
    }
    machine.paths = look_at(&paths_needed(profile, files, &machine));
    let original_state = |original: &Option<String>| match original {
        Some(original) => path_state(Path::new(original)),
        None => PathState::Missing,
    };
    for line in removing {
        if line.disposition != Disposition::Remove {
            continue;
        }
        let (path, state) = match &line.step {
            Step::RemoveFile { path, original, .. } | Step::RemoveLink { path, original, .. } => {
                (path, original_state(original))
            }
            Step::Restore { path, original } => (path, path_state(Path::new(original))),
            Step::RemoveDirectory { path } => (path, PathState::Missing),
            _ => continue,
        };
        if let Some(known) = machine.paths.get_mut(path) {
            *known = state;
        }
    }
    build(profile, files, manifest, &machine)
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
    choices: &'a Choices,
    replaced: &'a [Replaced],
    replace_problem: Option<&'a str>,
}

/// The lines of the view, with the file each row names and the plan line each row is part of.
#[derive(Default)]
struct Lines {
    text: String,
    row: u32,
    files: BTreeMap<u32, String>,
    plan_lines: BTreeMap<u32, usize>,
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
    fn text(&self) -> Lines {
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
        self.replaced_lines(&mut out);
        if self.plan.lines.is_empty() {
            out.line("Plan: nothing to install.");
        } else {
            out.line("Plan:");
        }
        for (index, line) in self.plan.lines.iter().enumerate() {
            let first_row = out.row;
            let id = &line.action_id;
            let mut marks = Vec::new();
            match &line.state {
                LineState::Will => {}
                LineState::AlreadySatisfied => marks.push("already satisfied".to_string()),
                LineState::Replaces { path } => {
                    marks.push(format!("replaces {path}"));
                    if self.choices.replace.contains(id) {
                        marks.push(format!(
                            "replace chosen: the original is kept in originals/{id}/ first"
                        ));
                    }
                }
                LineState::Exists { .. } if self.choices.created.contains(id) => {
                    marks.push("exists, marked: bongos created this".to_string())
                }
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
                Planned::InstallTimer { timer } => {
                    let skip = self.choices.skip_logged_out.contains(id);
                    self.timer_lines(&mut out, timer, skip)
                }
                Planned::MakeDirectory { .. }
                | Planned::MakeLink { .. }
                | Planned::SetVariable { .. } => {}
            }
            for row in first_row..out.row {
                out.plan_lines.insert(row, index);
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
        out
    }

    /// For a replacement: the uninstall list of each profile replaced, before the install's.
    fn replaced_lines(&self, out: &mut Lines) {
        if let Some(problem) = self.replace_problem {
            out.line(format!("Cannot install: {problem}."));
            out.line("");
        }
        if self.replaced.is_empty() {
            return;
        }
        let names: Vec<&str> = self
            .replaced
            .iter()
            .map(|replaced| replaced.context.slug.as_str())
            .collect();
        out.line(format!(
            "Replaces project profile {} installed here: its uninstall runs first, then this \
             install, under one confirmation.",
            names.join(", ")
        ));
        for replaced in self.replaced {
            out.line("");
            out.line(format!(
                "First, uninstall project profile {}:",
                replaced.context.slug
            ));
            if replaced.lines.is_empty() {
                out.line("  nothing to reverse");
            }
            for (index, line) in replaced.lines.iter().enumerate() {
                out.line(crate::uninstall::line_text(index + 1, line));
            }
            out.line(format!(
                "  {}.",
                bongos_project_profile_model::uninstall::report(&replaced.lines)
            ));
        }
        out.line("");
        out.line(format!("Then install project profile {}:", self.slug));
    }

    fn timer_lines(&self, out: &mut Lines, timer: &str, skip_logged_out: bool) {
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
            } else if skip_logged_out {
                out.line(
                    "     logged out: unticked; the install does not turn on running while \
                     logged out, so this timer runs only while you are logged in",
                );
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
            let lines = &self.plan.lines;
            if lines
                .iter()
                .any(|line| matches!(line.state, LineState::Replaces { .. }))
            {
                keys.push("r: replace what is there on this line (or not)");
            }
            if lines
                .iter()
                .any(|line| matches!(line.state, LineState::Exists { .. }))
            {
                keys.push("b: bongos created this (or not)");
            }
            let logged_out = !self.os.eq_ignore_ascii_case("macos")
                && lines.iter().any(|line| match &line.action {
                    Planned::InstallTimer { timer } => self
                        .profile
                        .timers
                        .get(timer)
                        .is_some_and(|spec| spec.logged_out == Some(true)),
                    _ => false,
                });
            if logged_out {
                keys.push("l: untick (or tick) the logged-out line");
            }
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

/// How an install ran: the uninstalls a replacement ran first, by slug, then the install.
pub(crate) struct InstallRun {
    pub removed: Vec<(String, UninstallOutcome)>,
    /// Why the replacement stopped before the install ran; `outcome` is `None` then.
    pub stopped: Option<String>,
    pub outcome: Option<Outcome>,
}

/// The result line and the lines under it: what the view shows and the store keeps. `report` is
/// the verify after the install, when it ran.
fn run_lines(ran: &InstallRun, report: Option<&VerifyReport>) -> Vec<String> {
    let mut lines = match (&ran.outcome, report, &ran.stopped) {
        (Some(outcome), Some(report), _) => result_lines(outcome, report),
        (Some(outcome), None, _) => vec![format!("Installed {}.", outcome.report())],
        (None, _, Some(stopped)) => vec![stopped.clone()],
        (None, _, None) => Vec::new(),
    };
    for (slug, removed) in &ran.removed {
        let (gone, kept, not_reversed, _) = removed.counts();
        lines.push(format!(
            "  replaced {slug}: {}",
            report_counts(gone, kept, not_reversed)
        ));
        lines.extend(
            removed
                .report_lines()
                .into_iter()
                .skip(1)
                .map(|line| format!("  {line}")),
        );
    }
    lines
}

/// After an install ran: verifies (when the install ran), stores the result lines beside the
/// profile's manifest and answers them.
async fn finish(target: &Target, ran: &InstallRun, cx: &mut AsyncApp) -> Vec<String> {
    let report = match ran.outcome {
        Some(_) => {
            let verifying =
                cx.update(|cx| target.source.verify(&target.project, VerifyScope::Fast, cx));
            Some(verifying.await)
        }
        None => None,
    };
    let lines = run_lines(ran, report.as_ref());
    let store = target.source.profiles().store().clone();
    store_result(
        store,
        target.project.clone(),
        target.slug.clone(),
        &lines,
        cx,
    )
    .await;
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
    choices: Choices,
    replaced: Vec<Replaced>,
    profiles: ProjectProfiles,
}

impl Job {
    fn new(target: &Target, review: &Review, options: Options, overridden: bool) -> Self {
        let source = &target.source;
        let profiles = source.profiles().clone();
        let clock = profiles.clone();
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
            now: Arc::new(move || clock.now()),
            overridden,
            choices: review.choices.clone(),
            replaced: review.replaced.clone(),
            profiles,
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
/// profiles installed here besides this one exactly those shown as replaced with the uninstall
/// lists shown, the plan made again under the lock equal to the plan shown, no lane running
/// when a profile is replaced, the confirmation from the bytes shown (for a person's
/// confirmation), the confirmed copy read back holding exactly those bytes; then the uninstall of
/// each replaced profile and the plan, all under the one lock. Nothing is written before every
/// check passes.
async fn install(job: Job, confirming: Confirming) -> Result<InstallRun, String> {
    let lock = job
        .store
        .lock_install(&job.project)
        .map_err(|error| format!("{error:#}"))?;
    if job.repos.verified_commit(&job.project).as_deref() != Some(job.commit.as_str()) {
        return Err(MASTER_MOVED.to_string());
    }
    // A profile installed (or uninstalled) since the view opened changes what is replaced.
    let others: Vec<String> = job
        .store
        .installed_in(&job.project)
        .into_iter()
        .map(|installed| installed.slug)
        .filter(|slug| *slug != job.slug)
        .collect();
    let shown: Vec<&str> = job
        .replaced
        .iter()
        .map(|replaced| replaced.context.slug.as_str())
        .collect();
    if others != shown {
        return Err(MACHINE_CHANGED.to_string());
    }
    let now = crate::install::stamp((job.now)());
    let mut removing = Vec::new();
    for replaced in &job.replaced {
        let lines =
            crate::uninstall::plan_here(&job.store, &job.project, &replaced.context.slug, &now)
                .map_err(|error| format!("{error:#}"))?
                .ok_or_else(|| MACHINE_CHANGED.to_string())?;
        if !same_plan(&replaced.lines, &lines) {
            return Err(MACHINE_CHANGED.to_string());
        }
        removing.extend(lines);
    }
    let manifest = job
        .store
        .read_manifest(&job.project, &job.slug)
        .map_err(|error| format!("{error:#}"))?;
    let plan = plan_replacing(
        &job.profile,
        &job.files,
        manifest.as_ref(),
        job.machine.clone(),
        &removing,
    );
    if plan != job.shown {
        return Err(MACHINE_CHANGED.to_string());
    }
    // A timer line that cannot be installed now refuses the install before the confirmation is
    // written (the scheduler or the bongos command may have gone since the view opened).
    if let Some(refusal) = job.timer_refusal(&plan) {
        return Err(refusal);
    }
    // A replaced profile is uninstalled only while its lanes and dispatcher are stopped.
    for replaced in &job.replaced {
        let context = &replaced.context;
        if let Some(refusal) = context
            .lanes
            .refusal(&context.project_name)
            .map_err(|error| format!("{error:#}"))?
        {
            return Err(refusal);
        }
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
    let mut ran = InstallRun {
        removed: Vec::new(),
        stopped: None,
        outcome: None,
    };
    for replaced in &job.replaced {
        let context = &replaced.context;
        let slug = context.slug.clone();
        let removed = match crate::uninstall::run_held(context, Some(&replaced.lines), &lock).await
        {
            Ok(removed) => removed,
            // Refused before anything of it ran: so far nothing was removed at all.
            Err(message) if ran.removed.is_empty() => return Err(message),
            Err(message) => {
                ran.stopped = Some(stopped_text(&slug, &job.slug, &message));
                return Ok(ran);
            }
        };
        job.profiles.emit(ProfileEvent::Uninstalled {
            project: job.project.clone(),
            slug: slug.clone(),
            report: removed.report(),
            removed: removed.manifest_removed,
        });
        let failed = removed
            .lines
            .iter()
            .enumerate()
            .find_map(|(index, (_, end))| match end {
                LineEnd::Failed(message) => Some(format!("step {} failed: {message}", index + 1)),
                _ => None,
            });
        let finished = removed.manifest_removed;
        ran.removed.push((slug.clone(), removed));
        if !finished {
            let why = failed.unwrap_or_else(|| "its install record was kept".to_string());
            ran.stopped = Some(stopped_text(&slug, &job.slug, &why));
            return Ok(ran);
        }
    }
    // Planned again now that the replaced profiles are gone: a line runs against the machine as
    // it is, and a different file or link is still replaced only on the person's choice.
    let plan = if job.replaced.is_empty() {
        plan
    } else {
        let manifest = job
            .store
            .read_manifest(&job.project, &job.slug)
            .map_err(|error| format!("{error:#}"))?;
        plan_here(
            &job.profile,
            &job.files,
            manifest.as_ref(),
            job.machine.clone(),
        )
    };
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
    let outcome = run_held(&plan, &job.choices, &context, &lock)
        .await
        .map_err(|error| format!("{error:#}"))?;
    drop(lock);
    ran.outcome = Some(outcome);
    Ok(ran)
}

/// Why a replacement stopped while uninstalling `slug` before installing `installing`.
fn stopped_text(slug: &str, installing: &str, why: &str) -> String {
    format!(
        "Not replaced: the uninstall of {slug} stopped: {why}. Nothing was rolled back and \
         nothing of {installing} was installed; install again to plan again."
    )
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
        if let Some(problem) = &review.replace_problem {
            return Some(format!("cannot install: {problem}"));
        }
        None
    }

    /// The row of the cursor.
    fn cursor_row(&self, cx: &mut Context<Self>) -> u32 {
        self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.newest::<Point>(&snapshot).head().row
        })
    }

    /// `r`, `b` and `l`: toggles `choice` on the plan line on `row` and shows the plan again
    /// with it. On a line without that choice, in the show-only form, or once the install
    /// started, nothing changes and the view says why.
    pub(crate) fn choose(&mut self, choice: LineChoice, row: u32, cx: &mut Context<Self>) {
        let Kind::Install(installing) = &mut self.kind else {
            self.show_status(vec![format!("{NO_CHOICES}.")], cx);
            return;
        };
        if installing.target.show_only || self.phase != Phase::Review {
            self.show_status(vec![format!("{NO_CHOICES}.")], cx);
            return;
        }
        let Installing { target, review, .. } = &mut **installing;
        let toggled = match review.line_rows.get(&row) {
            Some(index) => review.toggle(choice, *index),
            None => Err(no_choice(choice)),
        };
        match toggled {
            Ok(said) => {
                review.render(
                    &target.project,
                    &target.slug,
                    &target.commit,
                    target.show_only,
                );
                self.body = review.text.clone();
                self.show_status(vec![said], cx);
            }
            Err(why) => self.show_status(vec![format!("{why}.")], cx),
        }
    }

    /// The key of `choice`: on the cursor's line, keeping the cursor where it was.
    fn choose_here(&mut self, choice: LineChoice, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.cursor_row(cx);
        self.choose(choice, row, cx);
        self.editor.update(cx, |editor, cx| {
            editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
                selections.select_ranges([Point::new(row, 0)..Point::new(row, 0)])
            });
        });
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
        let target = target.clone();
        self.phase = Phase::Installing;
        self.show_status(vec!["Installing...".to_string()], cx);
        let installing = cx.background_spawn(install(job, Confirming::Person { by, person }));
        // Detached, not held by the view: closing the tab must not cancel an install midway
        // (which would release the install lock while a command still runs and leave its lines
        // started) nor the verify after it. The view hears the result while it is still open.
        cx.spawn(async move |this, cx| {
            let installed = installing.await;
            let ran = match installed {
                Ok(ran) => ran,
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
            if let Some(outcome) = &ran.outcome {
                let status = format!("{} Verifying...", outcome.report());
                this.update(cx, |this, cx| this.show_status(vec![status], cx))
                    .ok();
            }
            let lines = finish(&target, &ran, cx).await;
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
        let row = self.cursor_row(cx);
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
            .on_action(cx.listener(
                |this, _: &project_profile_install::ToggleReplace, window, cx| {
                    this.choose_here(LineChoice::Replace, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &project_profile_install::ToggleCreated, window, cx| {
                    this.choose_here(LineChoice::Created, window, cx)
                },
            ))
            .on_action(cx.listener(
                |this, _: &project_profile_install::ToggleLoggedOut, window, cx| {
                    this.choose_here(LineChoice::LoggedOut, window, cx)
                },
            ))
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

    fn major_mode(&self, _: &gpui::App) -> Option<bongos_buffers_model::ModeName> {
        Some(bongos_buffers_model::ModeName::new("profile-install-mode"))
    }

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
