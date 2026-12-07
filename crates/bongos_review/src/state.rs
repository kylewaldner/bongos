//! The view state of a review task: which pull request, file and line are open, how the panes are
//! laid out, and which files were marked viewed. One JSON file per task,
//! `<data dir>/review/state/<task id>.json`, written atomically. It lives outside the task's
//! directory on purpose: every file there is an artifact that chat sessions may be told about.
//!
//! A task without a state file starts from the review settings. A file is viewed for the blob
//! pair it was viewed at (`<old oid>..<new oid>`), so a file whose diff changed since is no longer
//! viewed.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bongos_review_model::{PrFile, PrKey};
use serde::{Deserialize, Serialize};
use settings::{ReviewFileList, ReviewLayout};

use crate::settings::ReviewSettings;

/// The view state directory, `<data dir>/review/state`.
pub fn default_state_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("review").join("state")
}

/// The file open in a review, and the line the cursor was on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenFile {
    pub path: String,
    /// The line, from 1.
    pub line: Option<u32>,
}

/// Where an artifact a review workflow made came from: the run, the pull request and the head it
/// was made against, so the artifact can be told stale when the head moves.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactProvenance {
    pub run: String,
    pub workflow: String,
    pub pr: PrKey,
    /// The head of the pull request when the run finished.
    pub head: String,
    /// The kind of the artifact: `explanation`, `findings` or one a feature registered.
    pub kind: String,
    /// The artifact's key in the task's directory, such as `pr-explanation.md`.
    pub file: String,
    /// The head the pull request moved to after the artifact was made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_head: Option<String>,
    /// Whether a newer run of the same workflow replaced the artifact.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub superseded: bool,
}

/// What a review task shows, as it was left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ViewState {
    /// The pull request open in the review.
    pub open_pr: Option<PrKey>,
    pub open_file: Option<OpenFile>,
    pub layout: ReviewLayout,
    /// The file tree or the flat list.
    pub file_list: ReviewFileList,
    /// Whether the artifacts strip is shown.
    pub show_artifacts_strip: bool,
    /// Whether every file is shown at once.
    pub all_files: bool,
    pub description_collapsed: bool,
    /// Whether the diff is against the trunk rather than the pull request's own base.
    pub trunk_diff: bool,
    /// The files marked viewed, by path, each with the blob pair it was viewed at,
    /// `<old oid>..<new oid>`.
    pub viewed: BTreeMap<String, String>,
    /// The artifacts review workflows made, with where they came from.
    pub artifacts: Vec<ArtifactProvenance>,
    /// The runs whose outputs were taken: recorded here and their findings imported into the notes.
    pub handled_runs: Vec<String>,
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            open_pr: None,
            open_file: None,
            layout: ReviewLayout::default(),
            file_list: ReviewFileList::default(),
            show_artifacts_strip: true,
            all_files: false,
            description_collapsed: false,
            trunk_diff: false,
            viewed: BTreeMap::new(),
            artifacts: Vec::new(),
            handled_runs: Vec::new(),
        }
    }
}

/// The blob pair a viewed mark records for `file`.
pub fn blob_pair(file: &PrFile) -> String {
    format!("{}..{}", file.old_oid, file.new_oid)
}

impl ViewState {
    /// The state of a task never opened before: layout, file list and strip from `settings`.
    pub fn from_settings(settings: &ReviewSettings) -> Self {
        Self {
            layout: settings.layout,
            file_list: settings.file_list,
            show_artifacts_strip: settings.show_artifacts_strip,
            ..Self::default()
        }
    }

    /// Whether `file` was marked viewed at its current blob pair.
    pub fn is_viewed(&self, file: &PrFile) -> bool {
        self.viewed.get(&file.path) == Some(&blob_pair(file))
    }

    /// Marks `file` viewed at its current blob pair.
    pub fn mark_viewed(&mut self, file: &PrFile) {
        self.viewed.insert(file.path.clone(), blob_pair(file));
    }

    pub fn unmark_viewed(&mut self, path: &str) {
        self.viewed.remove(path);
    }

    /// Drops the viewed mark of every file in `files` whose blob pair changed since it was
    /// marked. Marks of paths not in `files` stay. Returns the paths dropped, sorted.
    pub fn drop_stale_viewed(&mut self, files: &[PrFile]) -> Vec<String> {
        let mut dropped = Vec::new();
        for file in files {
            if self
                .viewed
                .get(&file.path)
                .is_some_and(|pair| *pair != blob_pair(file))
            {
                self.viewed.remove(&file.path);
                dropped.push(file.path.clone());
            }
        }
        dropped.sort();
        dropped.dedup();
        dropped
    }
}

/// Reads and writes the view states of review tasks, one file per task under its directory.
#[derive(Clone, Debug)]
pub struct ViewStateStore {
    dir: PathBuf,
}

impl ViewStateStore {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    /// The store under the app's data directory.
    pub fn global() -> Self {
        Self::new(default_state_dir(paths::data_dir()))
    }

    /// The state file of `task_id`, or `None` for a task id that does not name exactly one file
    /// in the directory.
    pub fn path(&self, task_id: &str) -> Option<PathBuf> {
        crate::store::check_task_id(task_id).ok()?;
        Some(self.dir.join(format!("{task_id}.json")))
    }

    /// The state of `task_id`: its file, or the state from `settings` when there is no file or it
    /// does not read (the reason is logged).
    pub fn load(&self, task_id: &str, settings: &ReviewSettings) -> ViewState {
        let Some(path) = self.path(task_id) else {
            log::warn!("no review view state for the invalid task id {task_id:?}");
            return ViewState::from_settings(settings);
        };
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return ViewState::from_settings(settings);
            }
            Err(error) => {
                log::warn!("could not read {}: {error}", path.display());
                return ViewState::from_settings(settings);
            }
        };
        match serde_json::from_slice(&bytes) {
            Ok(state) => state,
            Err(error) => {
                log::warn!("ignoring the review view state {}: {error}", path.display());
                ViewState::from_settings(settings)
            }
        }
    }

    /// Writes the state of `task_id`, atomically.
    pub fn save(&self, task_id: &str, state: &ViewState) -> std::io::Result<()> {
        let path = self.path(task_id).ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("`{task_id}` is not a valid task id"),
            )
        })?;
        std::fs::create_dir_all(&self.dir)?;
        let bytes = serde_json::to_vec_pretty(state).map_err(std::io::Error::other)?;
        bongos_work_model::files::write_atomic(&path, &bytes)
    }
}
