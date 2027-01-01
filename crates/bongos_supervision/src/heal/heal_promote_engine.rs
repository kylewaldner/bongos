//! The engine half of `heal: promote`: which landed heal is in front, where its definition came
//! from, the files of a definition folder, and running [`crate::heal::heal_promote::promote`] over the
//! file system. Names no UI crate.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use bongos_supervision_model::FileSet;
use bongos_supervision_model::heal::HealLogRow;
use bongos_workflow_model::layers;
use bongos_workflow_model::{Layer, LayerDirs};

use crate::heal::heal_promote::{
    PromoteChoice, PromoteHeal, PromoteOutcome, PromoteSeams, diff, promote, short_commit,
};

/// What `heal: promote` says when the log has no landed heal.
pub const NO_LANDED_HEAL_MESSAGE: &str = "No landed heal to promote";

/// The landed heal in front: the newest log row that landed a commit.
pub fn heal_in_front(log: &[(u64, HealLogRow)]) -> Option<&HealLogRow> {
    log.iter()
        .filter(|(_, row)| {
            !row.is_overrun_record() && row.outcome == "landed" && row.commit.is_some()
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, row)| row)
}

/// The definition folder `workflow` has in `dirs` of the layers that are not the project's, with
/// the layer it came from; `None` when no such layer has it (a project's own workflow).
pub(crate) fn origin_of(workflow: &str, dirs: &LayerDirs) -> Option<(Layer, PathBuf)> {
    let outside = LayerDirs {
        project: None,
        ..dirs.clone()
    };
    let resolution = layers::resolve(&outside);
    let resolved = resolution.get(workflow)?;
    Some((resolved.layer, resolved.dir.clone()))
}

/// What promote is asked about for `row`, and the folder name the definition has in the project.
pub fn promote_heal_of(row: &HealLogRow, dirs: &LayerDirs) -> (PromoteHeal, String) {
    let origin = origin_of(&row.workflow, dirs);
    let layer = origin.as_ref().map_or(Layer::Project, |(layer, _)| *layer);
    let folder = origin
        .and_then(|(_, dir)| Some(dir.file_name()?.to_string_lossy().into_owned()))
        .unwrap_or_else(|| row.workflow.clone());
    (
        PromoteHeal {
            workflow: row.workflow.clone(),
            layer,
            commit: row.commit.clone(),
        },
        folder,
    )
}

/// What the person typed in answer to [`crate::heal::heal_promote::CHOICE_QUESTION`].
pub fn parse_choice(text: &str) -> Option<PromoteChoice> {
    match text.trim().to_lowercase().as_str() {
        "copy" | "c" => Some(PromoteChoice::Copy),
        "patch" | "p" => Some(PromoteChoice::Patch),
        _ => None,
    }
}

/// The files under `dir` by path relative to it (`/` separated); empty when it cannot be read.
pub fn read_tree(dir: &Path) -> FileSet {
    fn walk(root: &Path, dir: &Path, out: &mut FileSet) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        let mut paths: Vec<PathBuf> = entries.filter_map(|e| e.ok()).map(|e| e.path()).collect();
        paths.sort();
        for path in paths {
            if path.is_dir() {
                walk(root, &path, out);
            } else if let (Ok(text), Ok(relative)) =
                (fs::read_to_string(&path), path.strip_prefix(root))
            {
                let parts: Vec<String> = relative
                    .components()
                    .map(|part| part.as_os_str().to_string_lossy().into_owned())
                    .collect();
                out.insert(parts.join("/"), text);
            }
        }
    }
    let mut out = FileSet::default();
    walk(dir, dir, &mut out);
    out
}

/// The seams over the file system and the project's files; the choice was asked already.
struct ActionSeams {
    project: FileSet,
    dirs: LayerDirs,
    choice: PromoteChoice,
    /// The person's answer to the diff of a copy.
    confirmed: bool,
    opened: RefCell<Option<PathBuf>>,
}

impl PromoteSeams for ActionSeams {
    fn project_definition(&self, _workflow: &str) -> Result<FileSet> {
        Ok(self.project.clone())
    }

    fn layer_definition(&self, workflow: &str, layer: Layer) -> Result<FileSet> {
        let only = LayerDirs {
            shipped: self
                .dirs
                .shipped
                .clone()
                .filter(|_| layer == Layer::Shipped),
            profile: self
                .dirs
                .profile
                .clone()
                .filter(|_| layer == Layer::Profile),
            project: None,
        };
        Ok(layers::resolve(&only)
            .get(workflow)
            .map(|resolved| read_tree(&resolved.dir))
            .unwrap_or_default())
    }

    fn choose(&self, _question: &str) -> Option<PromoteChoice> {
        Some(self.choice)
    }

    fn confirm(&self, _diff: &str) -> bool {
        self.confirmed
    }

    fn write(&self, path: &Path, text: &str) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, text)?;
        Ok(())
    }

    fn open(&self, path: &Path) -> Result<()> {
        *self.opened.borrow_mut() = Some(path.to_path_buf());
        Ok(())
    }
}

/// What copying `project` into the user-level workflows of `dirs` changes there: the diff a
/// person sees before answering whether to copy.
pub fn copy_diff(heal: &PromoteHeal, project: &FileSet, dirs: &LayerDirs) -> Result<String> {
    let seams = ActionSeams {
        project: project.clone(),
        dirs: dirs.clone(),
        choice: PromoteChoice::Copy,
        confirmed: false,
        opened: RefCell::new(None),
    };
    let existing = seams.layer_definition(&heal.workflow, Layer::Profile)?;
    Ok(diff(&existing, project))
}

/// The file the diff of a copy is shown in:
/// `<data dir>/supervision/patches/<workflow>-<short commit>.copy.diff`.
pub fn copy_diff_path(data_dir: &Path, heal: &PromoteHeal) -> PathBuf {
    let commit = heal.commit.as_deref().unwrap_or("uncommitted");
    data_dir.join("supervision").join("patches").join(format!(
        "{}-{}.copy.diff",
        heal.workflow,
        short_commit(commit)
    ))
}

/// What the person is asked once the diff of a copy is shown.
pub const COPY_QUESTION: &str = "Copy this change into your user-level workflows? (yes or no)";

/// What the person typed in answer to [`COPY_QUESTION`]; `None` when it is neither.
pub fn parse_yes(text: &str) -> Option<bool> {
    match text.trim().to_lowercase().as_str() {
        "yes" | "y" => Some(true),
        "no" | "n" => Some(false),
        _ => None,
    }
}

/// Runs the promote of `heal` as `choice`: the files it wrote or opened are the outcome's.
/// `confirmed` is the person's answer to the diff of a copy (a copy not confirmed is declined).
pub fn run_promote(
    heal: &PromoteHeal,
    project: FileSet,
    dirs: &LayerDirs,
    data_dir: &Path,
    choice: PromoteChoice,
    confirmed: bool,
) -> Result<(PromoteOutcome, Option<PathBuf>)> {
    let seams = ActionSeams {
        project,
        dirs: dirs.clone(),
        choice,
        confirmed,
        opened: RefCell::new(None),
    };
    let outcome = promote(heal, dirs, data_dir, &seams)?;
    let opened = seams.opened.into_inner();
    Ok((outcome, opened))
}
