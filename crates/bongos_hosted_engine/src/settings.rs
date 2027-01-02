use ::settings::Settings as _;
use bongos_hosted_model::HostedSettings;
use bongos_project_repo::{GithubLanesSettings, ProjectRepo};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use gpui::App;

use bongos_lanes::github_host::{HOSTED_FILE, hosted_settings_changed};
use bongos_lanes::hosted_support::file_at;

use crate::parts::HostedServices;

/// Tells the observers (the settings parts, in order) `settings` of `project` when they differ
/// from the last told.
pub fn hosted_settings_read(project: &str, settings: Option<HostedSettings>, cx: &mut App) {
    if !hosted_settings_changed(project, &settings, cx) {
        return;
    }
    let parts = &HostedServices::get(cx).parts.settings;
    let observers = [
        parts.profile.clone(),
        parts.heal_budgets.clone(),
        parts.fix_queue.clone(),
    ];
    for observer in observers {
        observer(settings.as_ref(), cx);
    }
}

/// Tells the observers what a read gave, unless it failed: a failed read keeps the last good
/// settings (an unreadable `github.toml` never empties the engine-only secrets).
pub fn hosted_settings_read_kept(
    project: &str,
    read: Option<Option<HostedSettings>>,
    cx: &mut App,
) {
    if let Some(settings) = read {
        hosted_settings_read(project, settings, cx);
    }
}

/// Re-reads the hosted settings of `repo` at the commit it shows on every event of the
/// repository, from now on, so a change of them reaches the observers before the next job.
pub fn watch_hosted_settings(repo: &ProjectRepo, cx: &mut App) {
    let project = repo.location().id.clone();
    if !HostedServices::get(cx).watch_once(&project) {
        return;
    }
    let mut events = repo.repo_events();
    let repo = repo.clone();
    cx.spawn(async move |cx| {
        use futures::StreamExt as _;
        while events.next().await.is_some() {
            let read = hosted_settings_readable(&repo, hosted_read_async(&cx)).await;
            cx.update(|cx| hosted_settings_read_kept(&project, read, cx));
        }
    })
    .detach();
}

/// The hosted settings of `repo` at the commit it shows; `None` when there are none or they
/// cannot be read.
pub async fn hosted_settings_shown(repo: &ProjectRepo, read: HostedRead) -> Option<HostedSettings> {
    hosted_settings_readable(repo, read).await.flatten()
}

/// The hosted settings of `repo` at the commit it shows: `Some(None)` when the project has none,
/// and `None` when they cannot be read (no commit, a failed read, a file that does not parse), so
/// the observers keep the last good settings rather than lose the engine-only secrets.
pub async fn hosted_settings_readable(
    repo: &ProjectRepo,
    read: HostedRead,
) -> Option<Option<HostedSettings>> {
    let commit = repo.shown_commit().await.ok()?.0;
    let path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let text = file_at(repo, &commit, &path).await.ok()?;
    settings_of_file_placed(text.as_deref(), read.budget, &read.wiring)
}

/// Whether `github_lanes.job_budget` is on; on when no settings are registered, as the default
/// has it.
pub fn job_budget(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_none_or(|settings| settings.job_budget)
}

pub fn job_budget_async(cx: &gpui::AsyncApp) -> bool {
    cx.update(|cx| job_budget(cx))
}

/// What reading the hosted settings needs from the app: whether the job budget is on, and the
/// engine wiring that takes the spread limit the file gives.
pub struct HostedRead {
    pub budget: bool,
    pub wiring: std::sync::Arc<bongos_workflow::extensions::EngineWiring>,
}

pub fn hosted_read_async(cx: &gpui::AsyncApp) -> HostedRead {
    cx.update(|cx| HostedRead {
        budget: job_budget(cx),
        wiring: bongos_workflow::extensions::EngineExtensions::update(cx, |extensions| {
            extensions.wiring.clone()
        }),
    })
}

/// The settings that shape the plan [`load`] builds, read together from `github_lanes`: the job
/// budget, the warm setup and the cache limits. All are on when no settings are registered, as the
/// default has it.
#[derive(Clone, Copy, Debug)]
pub struct PlanSettings {
    /// `github_lanes.job_budget`.
    pub budget: bool,
    /// `github_lanes.warm_setup`.
    pub warm_setup: bool,
    /// `github_lanes.cache_limits`.
    pub cache_limits: bool,
    /// `workflows.scoped_tokens`: the requirements list the tokens and their holders.
    pub scoped_tokens: bool,
}

/// The plan settings now in `cx`.
pub fn plan_settings(cx: &App) -> PlanSettings {
    let settings = GithubLanesSettings::try_get(cx);
    PlanSettings {
        budget: settings.is_none_or(|settings| settings.job_budget),
        warm_setup: settings.is_none_or(|settings| settings.warm_setup),
        cache_limits: settings.is_none_or(|settings| settings.cache_limits),
        scoped_tokens: bongos_workflow::WorkflowsSettings::try_get(cx)
            .is_some_and(|settings| settings.scoped_tokens),
    }
}

pub fn plan_settings_async(cx: &gpui::AsyncApp) -> PlanSettings {
    cx.update(|cx| plan_settings(cx))
}

/// The most branches one fan-out may start and the name of the setting behind it: the settings'
/// own limit, or under the job budget the derived one (which no kind list changes).
pub fn spread_limit_of(settings: &HostedSettings, budget: bool) -> (u32, String) {
    let (written, name) = settings.spread_limit();
    if !budget {
        return (written, name.to_string());
    }
    let derived = bongos_hosted_model::budget::derive(settings, &[])
        .spread_limit
        .number;
    let name = if derived == written {
        name
    } else {
        "caps.hosted_jobs"
    };
    (derived, name.to_string())
}

/// The cap on fan jobs: `caps.fan_out`, or under the job budget the derived one.
pub fn fan_out_of(settings: &HostedSettings, budget: bool) -> u32 {
    if budget {
        bongos_hosted_model::budget::derive(settings, &[])
            .fan_out
            .number
    } else {
        settings.caps.fan_out
    }
}

/// [`settings_of_file`], and the spread limit the workflow validator checks is set from the
/// result: cleared when there is no file or it does not parse.
///
/// With the job budget on (`budget`) the limit is the derived one ([`spread_limit_of`]).
pub fn settings_of_file_placed(
    text: Option<&str>,
    budget: bool,
    wiring: &bongos_workflow::extensions::EngineWiring,
) -> Option<Option<HostedSettings>> {
    let read = settings_of_file(text);
    let limit = read.as_ref().and_then(Option::as_ref).map(|settings| {
        let (max_branches, setting) = spread_limit_of(settings, budget);
        bongos_workflow::fan_placement::SpreadLimit {
            max_branches,
            setting,
            work_minutes: Some((settings.fan.job_minutes, "fan.job_minutes".to_string())),
        }
    });
    wiring.set_spread_limit(limit);
    read
}

/// The settings of the hosted file's text (`None` when there is no file): `Some(None)` for no
/// file, `None` for a file that does not parse.
pub fn settings_of_file(text: Option<&str>) -> Option<Option<HostedSettings>> {
    match text {
        None => Some(None),
        Some(text) => HostedSettings::parse(text).ok().map(Some),
    }
}
