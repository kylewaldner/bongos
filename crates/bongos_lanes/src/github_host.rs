//! The `github` word of the command line, served by the process that holds a project's writer (the
//! host command `github`) and, with no writer, by the app's read mode of the same name.
//!
//! The answers are in `bongos_hosted::github_words`; this module loads what they read (the
//! project's definitions at the commit it shows) and asks the project's authority. Both entry
//! points refuse while `github_lanes.enabled` is off, and every verb refuses under local
//! authority before it reads anything.

use std::rc::Rc;

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_engine_host::{HostCommands, HostHandler, ReadExit, ReadModes};
use bongos_forge::{CallOptions, GhForge};
use bongos_hosted::github_words::{Loaded, Refusal, answer};
use bongos_hosted::requirements::{PresenceOptions, repo_ref_of_url};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::plan::HostedPlan;
use bongos_project_repo::{
    GithubLanesSettings, PeerIdentity, ProjectRepo, SharedWrites, StateReader,
};
use bongos_project_repo_model::authority::{AuthorityRecord, LOCAL};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_work_model::ProjectFile;
use gpui::{App, AppContext as _, Task};
use serde_json::{Value, json};
use settings::Settings as _;

use crate::accept_graph::file_at;
use crate::definitions::{LANES_FILE, LANES_FOLDER};
use crate::read_modes::{location, read_only_repo};

/// The namespace of the host command and the name of the read mode.
pub const GITHUB_NAMESPACE: &str = "github";

/// What the word says while `github_lanes.enabled` is off.
pub const GITHUB_OFF: &str = "GitHub-hosted lanes are off (github_lanes.enabled)";

/// The file of the hosted settings, inside [`DEFINITIONS_DIR`].
const HOSTED_FILE: &str = "github/github.toml";

/// Serves the host command and the read mode `github`.
pub fn register(cx: &mut App) {
    let handler: HostHandler = Rc::new(|payload, peer, cx| handle(payload, peer, cx));
    HostCommands::register(GITHUB_NAMESPACE, handler, cx);
    ReadModes::register_async(GITHUB_NAMESPACE, github_mode, cx);
}

fn is_enabled(cx: &App) -> bool {
    GithubLanesSettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

/// Whether the project's shared writes are made in its own transaction (local authority). A
/// record that cannot be read counts as local: nothing hosted runs without a known authority.
///
/// A repository with no writer (the read mode) has no opened authority and cannot ask for the
/// writer's record, so its `[authority]` table is read from the project file at the commit it
/// shows.
async fn in_transaction(repo: &ProjectRepo) -> bool {
    if let Some(system) = repo.opened_authority() {
        return matches!(system.shared(), SharedWrites::InTransaction);
    }
    let Ok(commit) = repo.shown_commit().await.map(|shown| shown.0) else {
        return true;
    };
    match file_at(repo, &commit, PROJECT_FILE).await {
        Ok(Some(text)) => local_in_project_file(&text),
        _ => true,
    }
}

/// Whether the text of a project file names local authority; text that cannot be read counts as
/// local.
fn local_in_project_file(text: &str) -> bool {
    AuthorityRecord::parse_project_toml(text).map_or(true, |record| record.system == LOCAL)
}

#[cfg(test)]
mod tests {
    use super::local_in_project_file;

    #[test]
    fn a_github_authority_table_is_not_local() {
        let text = "[authority]\nsystem = \"github\"\nhandoff = 1\n";
        assert!(!local_in_project_file(text));
    }

    #[test]
    fn local_missing_or_unreadable_authority_is_local() {
        assert!(local_in_project_file("[authority]\nsystem = \"local\"\n"));
        assert!(local_in_project_file("name = \"p\"\n"));
        assert!(local_in_project_file("[authority\nsystem = "));
        assert!(local_in_project_file("authority = 3\n"));
    }
}

fn handle(payload: Value, _peer: &PeerIdentity, cx: &mut App) -> Task<Result<Value>> {
    let started = (|| {
        if !is_enabled(cx) {
            bail!(GITHUB_OFF);
        }
        let verb = payload["verb"]
            .as_str()
            .context("the github command names no verb")?
            .to_string();
        let mut args = Vec::new();
        if payload["json"].as_bool().unwrap_or(false) {
            args.push("--json".to_string());
        }
        let project = HostCommands::dispatching_project(cx)
            .context("open exactly one project repository to serve this command")?;
        let repo = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
            .ok_or_else(|| anyhow!("project {project} is not open here"))?;
        Ok((verb, args, repo))
    })();
    let (verb, args, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        let message = run(&repo, &verb, &args, true)
            .await
            .map_err(|refusal| anyhow!(refusal.message))?;
        Ok(json!({ "message": message }))
    })
}

fn github_mode(args: &[String], _reader: &StateReader, cx: &mut App) -> Task<Result<String>> {
    let started = (|| {
        if !is_enabled(cx) {
            return Err(anyhow::Error::new(ReadExit::message(1, GITHUB_OFF)));
        }
        let Some((verb, rest)) = args.split_first() else {
            return Err(anyhow::Error::new(ReadExit::message(
                2,
                "github needs a verb: requirements, status, dispatch, job, finish, prepare or verify-job",
            )));
        };
        let repo = read_only_repo(&location(cx)?)?;
        Ok((verb.clone(), rest.to_vec(), repo))
    })();
    let (verb, rest, repo) = match started {
        Ok(started) => started,
        Err(error) => return Task::ready(Err(error)),
    };
    cx.background_spawn(async move {
        run(&repo, &verb, &rest, true)
            .await
            .map_err(|refusal| anyhow::Error::new(ReadExit::message(refusal.code, refusal.message)))
    })
}

/// Answers `verb` for `repo`: the authority first, then what the verb reads.
async fn run(
    repo: &ProjectRepo,
    verb: &str,
    args: &[String],
    enabled: bool,
) -> Result<String, Refusal> {
    let local = in_transaction(repo).await;
    let loaded = if !local && matches!(verb, "requirements" | "status") {
        Some(load(repo, enabled).await.map_err(|error| Refusal {
            code: 1,
            message: format!("{error:#}"),
        })?)
    } else {
        None
    };
    answer(
        verb,
        args,
        local,
        || loaded.ok_or_else(|| "nothing was loaded".to_string()),
        &GhForge::new(),
    )
}

/// The hosted settings' `timing.push_interval_minutes` of `repo` at `commit`; the default when
/// there is no hosted settings file or it cannot be read.
pub(crate) async fn push_interval_minutes(repo: &ProjectRepo, commit: &str) -> u32 {
    let hosted_path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let read = match file_at(repo, commit, &hosted_path).await {
        Ok(Some(text)) => HostedSettings::parse(&text).ok(),
        Ok(None) => None,
        Err(error) => {
            log::warn!("lanes: reading {hosted_path}: {error:#}");
            None
        }
    };
    read.unwrap_or_default().timing.push_interval_minutes
}

/// The project's definitions at the commit it shows, as the answers read them. The profiles of
/// the project are not read, and no workflow hash is known: a gate rule stays unchecked.
async fn load(repo: &ProjectRepo, enabled: bool) -> Result<Loaded> {
    let commit = repo.shown_commit().await?.0;
    let hosted_path = format!("{DEFINITIONS_DIR}/{HOSTED_FILE}");
    let hosted = match file_at(repo, &commit, &hosted_path).await? {
        Some(text) => HostedSettings::parse(&text).map_err(|problems| {
            anyhow!(
                "{hosted_path}: {}",
                problems
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            )
        })?,
        None => HostedSettings::default(),
    };
    let project_text = file_at(repo, &commit, PROJECT_FILE)
        .await?
        .with_context(|| format!("{PROJECT_FILE} is not in the project"))?;
    let project: ProjectFile =
        toml::from_str(&project_text).with_context(|| format!("reading {PROJECT_FILE}"))?;
    let lanes_path = format!("{DEFINITIONS_DIR}/{LANES_FOLDER}/{LANES_FILE}");
    let lanes_text = file_at(repo, &commit, &lanes_path)
        .await?
        .unwrap_or_else(|| "schema = 1\n".to_string());
    let lanes = bongos_lanes_model::parse(&lanes_text)
        .map_err(|error| anyhow!("{lanes_path}: line {}: {}", error.line, error.message))?;
    let plan = HostedPlan::build(&project, &hosted, &lanes, &[]).map_err(|errors| {
        anyhow!(
            "the hosted plan cannot be built: {}",
            errors
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;
    // The project repository is the project's own `origin`; its owner is not known to be a person,
    // so a secret missing there stays `unknown`.
    let remote = repo
        .git()
        .run(
            &repo.location().repository,
            &["remote", "get-url", "origin"],
        )
        .await
        .ok();
    let options = PresenceOptions {
        call: CallOptions::default(),
        project_repository: remote.as_deref().and_then(repo_ref_of_url),
        user_owners: Default::default(),
    };
    Ok(Loaded {
        enabled,
        hosted,
        plan,
        options,
        current_hash: Box::new(|_, _| None),
    })
}
