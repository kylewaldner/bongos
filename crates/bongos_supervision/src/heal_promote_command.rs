//! The `heal: promote` action: for the landed heal in front (the newest landed row of the heal
//! log), asks whether to copy the healed definition into the user-level workflows or to write a
//! patch for the shipped default, then runs [`crate::heal_promote::promote`].
//!
//! The copy is not shown before it is written (the question is asked in one line): the diff of
//! what the copy changes is the one the patch holds, so a person who wants to see it first
//! answers `patch`. The actions are hidden from the command palette while `supervision.enabled`
//! is false, like the other heal actions.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::Result;
use bongos_supervision_model::FileSet;
use bongos_supervision_model::heal::HealLogRow;
use bongos_workflow_model::layers;
use bongos_workflow_model::{Layer, LayerDirs};
use gpui::{Context, Window};
use workspace::{OpenOptions, Workspace};

use crate::heal_promote::{
    CHOICE_QUESTION, PromoteChoice, PromoteHeal, PromoteOutcome, PromoteSeams, offered, promote,
};
use crate::supervision_commands::{Promote, show_toast, source_or_toast};
use crate::supervision_participant::system_clock;
use crate::supervision_source::SupervisionSource;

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
pub fn origin_of(workflow: &str, dirs: &LayerDirs) -> Option<(Layer, PathBuf)> {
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

/// What the person typed in answer to [`CHOICE_QUESTION`].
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
        true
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

/// Runs the promote of `heal` as `choice`: the files it wrote or opened are the outcome's.
pub fn run_promote(
    heal: &PromoteHeal,
    project: FileSet,
    dirs: &LayerDirs,
    data_dir: &Path,
    choice: PromoteChoice,
) -> Result<(PromoteOutcome, Option<PathBuf>)> {
    let seams = ActionSeams {
        project,
        dirs: dirs.clone(),
        choice,
        opened: RefCell::new(None),
    };
    let outcome = promote(heal, dirs, data_dir, &seams)?;
    let opened = seams.opened.into_inner();
    Ok((outcome, opened))
}

pub(crate) fn promote_action(
    workspace: &mut Workspace,
    _: &Promote,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(source) = source_or_toast(workspace, cx) else {
        return;
    };
    let log = match source.input(system_clock()(), cx) {
        Ok(input) => input.rows.log,
        Err(error) => {
            show_toast(workspace, &format!("{error:#}"), cx);
            return;
        }
    };
    let Some(row) = heal_in_front(&log) else {
        show_toast(workspace, NO_LANDED_HEAL_MESSAGE, cx);
        return;
    };
    let dirs = bongos_workflow::landing::resolver_dirs().unwrap_or_default();
    let (heal, folder) = promote_heal_of(row, &dirs);
    if let Err(message) = offered(&heal) {
        show_toast(workspace, &message, cx);
        return;
    }
    let title = format!("{CHOICE_QUESTION} (copy or patch)");
    bongos_work::ask(
        workspace,
        title,
        "",
        false,
        Box::new(move |text, workspace, window, cx| {
            let Some(choice) = parse_choice(&text) else {
                show_toast(workspace, "Answer copy or patch", cx);
                return;
            };
            let project = source.workflow_files(&folder);
            match run_promote(&heal, project, &dirs, paths::data_dir(), choice) {
                Ok((outcome, opened)) => {
                    show_toast(workspace, &outcome.message(), cx);
                    if let Some(path) = opened {
                        workspace
                            .open_abs_path(path, OpenOptions::default(), window, cx)
                            .detach();
                    }
                }
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            }
        }),
        window,
        cx,
    );
}
