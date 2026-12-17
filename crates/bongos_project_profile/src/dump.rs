//! The text of `project profile: dump` and where it is written, and the message of an action
//! while the feature is off.

use std::path::{Path, PathBuf};

use gpui::App;

use crate::profiles::ProjectProfiles;

/// The toast an action shows while `project_profile.enabled` is false.
pub const OFF_MESSAGE: &str = "Project profiles are off (project_profile.enabled)";

/// The file `project profile: dump` writes in the logs folder.
pub const DUMP_FILE: &str = "project-profile.txt";

/// The file `project profile: dump` writes in `dir`.
pub fn dump_path(dir: &Path) -> PathBuf {
    dir.join(DUMP_FILE)
}

/// The dump of `project`, as [`crate::facts::dump_text`] writes it with the names of the
/// secrets this process keeps for it.
pub fn dump_of(profiles: &ProjectProfiles, project: &str, cx: &App) -> String {
    let cached = crate::lane_source::global_source(cx)
        .map(|source| source.cached_secret_names(project))
        .unwrap_or_default();
    crate::facts::dump_text(profiles, project, &cached)
}

/// Writes `text` to `path`, whole, making its folder first.
pub fn write_dump(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    bongos_work_model::files::write_atomic(path, text.as_bytes())
}
