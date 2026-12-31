//! `heal: promote`: after a heal landed a change to a definition that came from the shipped or
//! the user-level layer, copies the project's version into the user-level workflows, or writes a
//! patch for the shipped default.
//!
//! The logic is here; what it touches (reading definitions, asking, writing files, opening the
//! patch) is behind [`PromoteSeams`], so tests use fakes and no path names one machine: the
//! user-level directory comes from [`LayerDirs`] and the data directory from the caller.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use bongos_supervision_model::FileSet;
use bongos_workflow_model::{Layer, LayerDirs};

/// What the command says for a heal of a project definition.
pub(crate) const NOTHING_TO_PROMOTE: &str =
    "this heal changed a project definition; there is nothing to promote";

/// What the command says for a heal that landed nothing.
pub(crate) const NOTHING_LANDED: &str = "this heal landed no change; there is nothing to promote";

/// The question promote asks.
pub const CHOICE_QUESTION: &str =
    "Copy to your user-level workflows, or write a patch for the shipped default?";

/// What the person chose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromoteChoice {
    /// Copy the definition into the user-level workflows.
    Copy,
    /// Write a patch for the shipped default.
    Patch,
}

/// The heal promote is asked about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromoteHeal {
    pub workflow: String,
    /// The layer the healed definition came from before the heal copied it into the project.
    pub layer: Layer,
    /// The commit the heal landed; `None` for a heal that landed nothing.
    pub commit: Option<String>,
}

/// What promote touches.
pub(crate) trait PromoteSeams {
    /// The files of the workflow's definition in the project (after the heal).
    fn project_definition(&self, workflow: &str) -> Result<FileSet>;
    /// The files of the workflow's definition in `layer` (empty when it has none).
    fn layer_definition(&self, workflow: &str, layer: Layer) -> Result<FileSet>;
    /// Asks [`CHOICE_QUESTION`]; `None` when the person dismissed it.
    fn choose(&self, question: &str) -> Option<PromoteChoice>;
    /// Shows `diff` and asks whether to go on.
    fn confirm(&self, diff: &str) -> bool;
    /// Writes `text` to `path`, creating the folders above it.
    fn write(&self, path: &Path, text: &str) -> Result<()>;
    /// Opens the file at `path`.
    fn open(&self, path: &Path) -> Result<()>;
}

/// What promote did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromoteOutcome {
    /// Not offered; the message says why.
    NotOffered(String),
    /// The question was dismissed.
    Dismissed,
    /// The diff was declined; nothing was written.
    Declined,
    /// The definition was copied to these files.
    Copied(Vec<PathBuf>),
    /// The patch was written to this file and opened.
    Patched(PathBuf),
}

impl PromoteOutcome {
    /// What the command says.
    pub fn message(&self) -> String {
        match self {
            Self::NotOffered(message) => message.clone(),
            Self::Dismissed => "Nothing promoted".to_string(),
            Self::Declined => "Nothing promoted: the copy was declined".to_string(),
            Self::Copied(files) => format!(
                "Copied {} file(s) to your user-level workflows",
                files.len()
            ),
            Self::Patched(path) => format!("Wrote {}", path.display()),
        }
    }
}

/// Whether promote is offered for `heal`, and the message when it is not.
pub fn offered(heal: &PromoteHeal) -> Result<(), String> {
    if heal.layer == Layer::Project {
        return Err(NOTHING_TO_PROMOTE.to_string());
    }
    if heal.commit.is_none() {
        return Err(NOTHING_LANDED.to_string());
    }
    Ok(())
}

/// The first eight characters of a commit.
pub(crate) fn short_commit(commit: &str) -> &str {
    let end = commit
        .char_indices()
        .nth(8)
        .map_or(commit.len(), |(index, _)| index);
    &commit[..end]
}

/// The file a patch is written to: `<data dir>/supervision/patches/<workflow>-<short commit>.patch`.
pub(crate) fn patch_path(data_dir: &Path, workflow: &str, commit: &str) -> PathBuf {
    data_dir
        .join("supervision")
        .join("patches")
        .join(format!("{workflow}-{}.patch", short_commit(commit)))
}

fn plain_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// A unified-style diff from `old` to `new`: per changed file the lines between the common head
/// and the common tail, removed then added. Empty when nothing differs.
pub(crate) fn diff(old: &FileSet, new: &FileSet) -> String {
    let mut paths: Vec<&str> = old.paths().chain(new.paths()).collect();
    paths.sort_unstable();
    paths.dedup();
    let mut out = String::new();
    for path in paths {
        let (before, after) = (old.get(path), new.get(path));
        if before == after {
            continue;
        }
        let a: Vec<&str> = before.unwrap_or("").lines().collect();
        let b: Vec<&str> = after.unwrap_or("").lines().collect();
        let head = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        let tail = a[head..]
            .iter()
            .rev()
            .zip(b[head..].iter().rev())
            .take_while(|(x, y)| x == y)
            .count();
        out.push_str(&format!(
            "--- {}\n+++ {}\n@@ -{},{} +{},{} @@\n",
            if before.is_some() {
                format!("a/{path}")
            } else {
                "/dev/null".into()
            },
            if after.is_some() {
                format!("b/{path}")
            } else {
                "/dev/null".into()
            },
            head + 1,
            a.len() - head - tail,
            head + 1,
            b.len() - head - tail,
        ));
        for line in &a[head..a.len() - tail] {
            out.push_str(&format!("-{line}\n"));
        }
        for line in &b[head..b.len() - tail] {
            out.push_str(&format!("+{line}\n"));
        }
    }
    out
}

/// Runs `heal: promote` for `heal`: the user-level layer is `dirs.profile`, the data directory
/// `data_dir`.
pub(crate) fn promote(
    heal: &PromoteHeal,
    dirs: &LayerDirs,
    data_dir: &Path,
    seams: &dyn PromoteSeams,
) -> Result<PromoteOutcome> {
    if let Err(message) = offered(heal) {
        return Ok(PromoteOutcome::NotOffered(message));
    }
    if !plain_name(&heal.workflow) {
        bail!("`{}` is not a workflow name", heal.workflow);
    }
    let Some(commit) = heal.commit.as_deref() else {
        return Ok(PromoteOutcome::NotOffered(NOTHING_LANDED.to_string()));
    };
    let Some(choice) = seams.choose(CHOICE_QUESTION) else {
        return Ok(PromoteOutcome::Dismissed);
    };
    let project = seams.project_definition(&heal.workflow)?;
    match choice {
        PromoteChoice::Copy => {
            let Some(user_dir) = dirs.profile.as_deref() else {
                bail!("there is no user-level workflows folder to copy to");
            };
            let target = user_dir.join(&heal.workflow);
            let existing = seams.layer_definition(&heal.workflow, Layer::Profile)?;
            let shown = diff(&existing, &project);
            if !seams.confirm(&shown) {
                return Ok(PromoteOutcome::Declined);
            }
            let mut written = Vec::new();
            for relative in project.paths() {
                if relative
                    .split('/')
                    .any(|part| part == ".." || part.is_empty())
                {
                    bail!("`{relative}` is not a path inside a definition");
                }
                let file = target.join(relative);
                seams.write(&file, project.get(relative).unwrap_or_default())?;
                written.push(file);
            }
            Ok(PromoteOutcome::Copied(written))
        }
        PromoteChoice::Patch => {
            let shipped = seams.layer_definition(&heal.workflow, Layer::Shipped)?;
            let file = patch_path(data_dir, &heal.workflow, commit);
            seams.write(&file, &diff(&shipped, &project))?;
            seams.open(&file)?;
            Ok(PromoteOutcome::Patched(file))
        }
    }
}
