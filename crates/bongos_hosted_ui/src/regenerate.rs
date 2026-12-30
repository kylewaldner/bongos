//! `github: regenerate workflows`: the window half. It generates the workflow files again
//! (`generate_checked`, through `bongos_hosted::set_up::propose`), reads each file now in the
//! repositories, and opens one diff buffer per changed file. An unedited stale file is replaced;
//! an edited file is kept unless the person chooses to replace it; a file the generator no longer
//! writes is offered for deletion and never deleted unasked. The result is one pull request or one
//! landing through the writes of `github: set up`; when nothing changed, nothing is opened.
//! The choices are in `bongos_hosted::set_up`.

use bongos_forge::{GhForge, RepoRef};
use bongos_git::gh::{Credentials, GhCommand, GhPolicy};
use bongos_hosted::scrub::Scrub;
use bongos_hosted::set_up::{
    Choices, FileChange, PlannedFile, Proposal, RegeneratePlan, Report, apply_regenerate,
    plan_regenerate,
};
use bongos_hosted::setup_listing::regenerate_listing;
use bongos_hosted_model::generate::{FileTarget, WORKFLOWS_DIR};
use bongos_lanes::github_host::actions_call;

use crate::git_writes::GitWrites;

/// The title of the report buffer.
pub const REGENERATE_TITLE: &str = "GitHub regenerate";

/// What the report says when no file differs from what the generator writes.
pub const NOTHING_CHANGED: &str =
    "every workflow file is as generated; no branch, no pull request, no landing\n";

/// The listing of `plan` as text, the lines of the same listing set up shows: one line per file
/// with its repository and what happens to it, or `Nothing to change.` alone.
pub fn listing_text(plan: &RegeneratePlan) -> String {
    let mut text = regenerate_listing(plan).lines().join("\n");
    text.push('\n');
    text
}

/// The title of the diff buffer of `path`.
pub fn diff_title(path: &str) -> String {
    format!("{REGENERATE_TITLE}: {path}")
}

/// The question asked about one file, and the label of the choice that changes it. `None` for a
/// file nobody is asked about.
pub fn question(file: &PlannedFile) -> Option<(String, &'static str)> {
    match file.change {
        FileChange::KeepEdited => Some((
            format!(
                "{} was edited by hand. Kept unless you replace it with the generated text.",
                file.path
            ),
            "Replace",
        )),
        FileChange::OfferDelete => Some((
            format!(
                "bongos no longer writes {}. It stays unless you delete it.",
                file.path
            ),
            "Delete",
        )),
        _ => None,
    }
}

/// Records the answer to [`question`] in `choices`.
pub fn record(choices: &mut Choices, file: &PlannedFile, yes: bool) {
    if !yes {
        return;
    }
    match file.change {
        FileChange::KeepEdited => {
            choices.replace_edited.insert(file.path.clone());
        }
        FileChange::OfferDelete => {
            choices.delete.insert(file.path.clone());
        }
        _ => {}
    }
}

/// The text of the diff buffer of one file: a line diff from what the repository holds to what
/// the generator writes (nothing, for a file it no longer writes).
pub fn diff_text(file: &PlannedFile) -> String {
    let old = file.current.as_deref().unwrap_or("");
    let new = file
        .generated
        .as_ref()
        .map_or("", |generated| generated.content.as_str());
    let verdict = match file.change {
        FileChange::Unchanged => "unchanged",
        FileChange::Create => "new file",
        FileChange::Replace => "stale, unedited: replaced",
        FileChange::KeepEdited => "edited by hand: kept unless you replace it",
        FileChange::OfferDelete => "no longer generated: offered for deletion",
    };
    let mut text = format!("--- {path}\n+++ {path}\n# {verdict}\n", path = file.path);
    text.push_str(&line_diff(old, new));
    text
}

/// A line diff, `-` for a line only in `old`, `+` for a line only in `new`, two spaces for one in
/// both. Lines are compared by longest common subsequence.
pub fn line_diff(old: &str, new: &str) -> String {
    let old: Vec<&str> = old.lines().collect();
    let new: Vec<&str> = new.lines().collect();
    let mut lcs = vec![vec![0usize; new.len() + 1]; old.len() + 1];
    for i in (0..old.len()).rev() {
        for j in (0..new.len()).rev() {
            lcs[i][j] = if old[i] == new[j] {
                lcs[i + 1][j + 1] + 1
            } else {
                lcs[i + 1][j].max(lcs[i][j + 1])
            };
        }
    }
    let mut out = String::new();
    let (mut i, mut j) = (0, 0);
    while i < old.len() || j < new.len() {
        if i < old.len() && j < new.len() && old[i] == new[j] {
            out.push_str(&format!("  {}\n", old[i]));
            i += 1;
            j += 1;
        } else if j == new.len() || (i < old.len() && lcs[i + 1][j] >= lcs[i][j + 1]) {
            out.push_str(&format!("- {}\n", old[i]));
            i += 1;
        } else {
            out.push_str(&format!("+ {}\n", new[j]));
            j += 1;
        }
    }
    out
}

/// The report buffer's text, each line through `scrub`.
pub fn report_text(plan: &RegeneratePlan, report: &Report, scrub: &Scrub) -> String {
    if !plan.has_changes() {
        return NOTHING_CHANGED.to_string();
    }
    crate::set_up::report_text(report, scrub)
}

/// The bongos workflow files `repo` holds now (paths), by `gh api`. Blocks. A repository with no
/// workflows folder holds none.
fn list_workflows(repo: &RepoRef) -> Result<Vec<String>, String> {
    let route = format!("repos/{repo}/contents/{WORKFLOWS_DIR}");
    let output = smol::block_on(
        GhCommand::new("gh", &GhPolicy::PLAIN, Credentials::CliLogin)
            .args(["api", &route, "--jq", ".[].path"])
            .output(),
    )
    .map_err(|error| format!("listing {WORKFLOWS_DIR} of {repo}: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("404") {
            return Ok(Vec::new());
        }
        return Err(format!(
            "listing {WORKFLOWS_DIR} of {repo}: {}",
            stderr.trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

/// The plan for `proposal`, reading the repositories. Blocks; use it off the main thread.
pub fn plan_for(proposal: &Proposal) -> Result<RegeneratePlan, String> {
    let mut existing: Vec<(FileTarget, String)> = Vec::new();
    for path in list_workflows(&proposal.host)? {
        existing.push((FileTarget::WorkflowHost, path));
    }
    if let Some(project) = proposal.project.as_ref().filter(|p| **p != proposal.host) {
        for path in list_workflows(project)? {
            existing.push((FileTarget::ProjectRepository, path));
        }
    }
    plan_regenerate(proposal, &actions_call(), &GhForge::new(), &existing)
}

/// Applies the confirmed choices for real: one pull request or one landing. Blocks.
pub fn apply_chosen(proposal: &Proposal, plan: &RegeneratePlan, choices: &Choices) -> Report {
    apply_regenerate(
        proposal,
        plan,
        choices,
        &actions_call(),
        &GhForge::new(),
        &GitWrites::for_proposal(proposal),
    )
}
