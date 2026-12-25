//! `github generate-files <owner/name> <directory> [--definitions-commit <sha>]`: writes the
//! workflow files the real set-up proposal (`propose`) makes for a private project repository
//! `<owner/name>` whose workflows another repository hosts, into a directory, so a check can
//! search them. It reads no project: the plan is [`host_separate_plan`], a fixed example of that
//! shape (one code repository, a separate workflow host, two hosted kinds, a wake token and an
//! Actions secret), so the files show what set up writes for such a project, not a given
//! project's own workflows.

use std::path::{Path, PathBuf};

use bongos_forge::{CallOptions, RepoRef};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::generate::GenerateOptions;
use bongos_hosted_model::plan::{HostedPlan, PlanError};

use crate::set_up::{SetUpInput, propose};

/// The definitions commit written in the headers when none is given: git's null object id, as
/// the files come from no commit of a project's definitions.
pub const NO_DEFINITIONS_COMMIT: &str = "0000000000000000000000000000000000000000";

const PROJECT: &str = r#"
title = "Hosted"
repositories = ["app", "workflows"]
[code_repository.app]
url = "https://github.com/code-owner/app.git"
token = "APP_TOKEN"
[code_repository.workflows]
url = "https://github.com/host-owner/workflows.git"
token = "HOST_TOKEN"
"#;

const HOSTED: &str = r#"
schema = 1
workflow_host = "workflows"
release_source = "https://github.com/host-owner/workflows/releases"
trigger_kind = "implement"
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "ACTIONS_TOKEN"
wake = "WAKE_TOKEN"
"#;

const LANES: &str = r#"
schema = 1
[[kind]]
name = "implement"
runner = "ubuntu-24.04"
[[kind]]
name = "finish"
runner = "ubuntu-latest"
"#;

/// The plan of a project whose workflows a repository other than the project repository hosts:
/// the code repository `app`, the host `workflows`, the hosted kinds `implement` and `finish`, the
/// project, wake and Actions tokens, and no profile. With `budget` (`github_lanes.job_budget`)
/// its caps are the derived ones, as set up builds them.
pub fn host_separate_plan(budget: bool) -> Result<HostedPlan, Vec<PlanError>> {
    let project = toml::from_str(PROJECT).expect("the example project.toml parses");
    let hosted = HostedSettings::parse(HOSTED).expect("the example github.toml parses");
    let lanes = bongos_lanes_model::parse(LANES).expect("the example lane table parses");
    HostedPlan::build_with_budget(&project, &hosted, &lanes, &[], budget)
}

/// Writes the proposed files of [`host_separate_plan`] under `budget` for the project repository
/// `project` under `directory`, with `definitions_commit` (default [`NO_DEFINITIONS_COMMIT`]) in
/// their headers, and returns the written paths.
pub fn generate_files(
    project: &str,
    directory: &Path,
    definitions_commit: Option<&str>,
    budget: bool,
) -> Result<Vec<PathBuf>, String> {
    let input = SetUpInput {
        local_authority: false,
        plan: host_separate_plan(budget),
        options: GenerateOptions {
            definitions_commit: definitions_commit
                .unwrap_or(NO_DEFINITIONS_COMMIT)
                .to_string(),
        },
        call: CallOptions::default(),
        project_repository: Some(
            RepoRef::parse(project).ok_or_else(|| format!("{project} is not owner/name"))?,
        ),
    };
    let proposal = propose(&input).map_err(|refusal| refusal.to_string())?;
    if proposal.files.is_empty() {
        return Err("set up proposed no files".to_string());
    }
    let mut written = Vec::new();
    for file in &proposal.files {
        let path = directory.join(&file.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        std::fs::write(&path, &file.content).map_err(|error| error.to_string())?;
        written.push(path);
    }
    Ok(written)
}
