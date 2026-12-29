//! Turning step pipelining on or off for a project from the settings page: the one-line edit of
//! `[pipeline] enabled` in `definitions/lanes/lanes.toml`, landed as the person who asked. Like
//! `lanes: accept graph` it makes a working copy as that person, writes the file and lands it;
//! the person's own change is approved by landing it.

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_lanes_model::{parse, pipeline_edit::set_pipeline_enabled};
use bongos_project_repo::{
    LandMode, LandRequest, LandingResult, ProjectRepo, clean_name, fresh_name,
};
use bongos_project_repo_model::ChangeMeta;
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use gpui::{App, AppContext as _, Task};

use crate::definitions::{LANES_FILE, LANES_FOLDER};

/// What the switch did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineSet {
    /// `[pipeline] enabled` is now `enabled`, landed in `commit`.
    Landed { commit: String, enabled: bool },
}

/// The subject of the change that flips the switch.
pub fn pipeline_subject(enabled: bool) -> &'static str {
    if enabled {
        "turn step pipelining on"
    } else {
        "turn step pipelining off"
    }
}

/// The toast after the switch was flipped.
pub fn pipeline_set_message(result: &Result<PipelineSet>) -> String {
    match result {
        Ok(PipelineSet::Landed { enabled, .. }) => format!(
            "Step pipelining is {} for the project",
            if *enabled { "on" } else { "off" }
        ),
        Err(error) => format!("Could not change step pipelining: {error:#}"),
    }
}

/// Flips the project's `[pipeline] enabled` as the person whose context `ctx` is. Runs where the
/// repository's working copies can be made.
pub fn toggle_pipeline(
    repo: ProjectRepo,
    ctx: WorkContext,
    branch_prefix: String,
    cx: &App,
) -> Task<Result<PipelineSet>> {
    repo.use_registered_checks(cx);
    cx.background_spawn(
        async move { toggle_pipeline_now(&repo, ctx, &branch_prefix, Utc::now()).await },
    )
}

/// [`toggle_pipeline`] without an app, at `now`.
pub async fn toggle_pipeline_now(
    repo: &ProjectRepo,
    ctx: WorkContext,
    branch_prefix: &str,
    now: DateTime<Utc>,
) -> Result<PipelineSet> {
    // Read the table from the working copy, which is cut from the repository's current head, not
    // from the commit last shown: a landing that happened in between must not be overwritten.
    let author = ctx.author.clone();
    let copy = repo
        .create_working_copy(&clean_name(&fresh_name())?, branch_prefix, &author, now)
        .await?;
    let path = copy
        .path
        .join(DEFINITIONS_DIR)
        .join(LANES_FOLDER)
        .join(LANES_FILE);
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => "schema = 1\n".to_string(),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let current = parse(&text)
        .map_err(|error| anyhow!("lanes.toml line {}: {}", error.line, error.message))?
        .pipeline
        .enabled;
    let enabled = !current;
    let edited = set_pipeline_enabled(&text, enabled).map_err(|error| anyhow!("{error}"))?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(&path, edited).with_context(|| format!("writing {}", path.display()))?;
    let request = LandRequest {
        meta: ChangeMeta::new(pipeline_subject(enabled), author),
        mode: LandMode::Land,
    };
    match repo
        .land_as_person(&copy.change_id, request, ctx, now)
        .await?
    {
        LandingResult::Landed { commit } => Ok(PipelineSet::Landed { commit, enabled }),
        other => bail!("the change did not land: {other:?}"),
    }
}
