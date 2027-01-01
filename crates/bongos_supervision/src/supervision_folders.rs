//! The `healing/` and `supervision/` definition folders and their validators.
//!
//! `healing/` holds the healing notes, one markdown file per workflow (`healing/<workflow>.md` by
//! default). Their size is judged by the landing's text file limit (check 7, the setting
//! `project_repository.text_file_limit_bytes`), like every text file.
//!
//! `supervision/` holds `compatibility.toml` (which paths are live, stop-first or shared by every
//! lane) and `protected.toml` (the project's additions to the protected section). Each is judged
//! by the parser the roll and the healer read it with, so a file that lands is one they can read.

use std::path::Path;

use bongos_project_repo_model::{Diagnostic, Problem};
use bongos_supervision_model::compat::{self, Declaration};
use bongos_supervision_model::protected::{self, ProtectedSection};

/// The folder of `definitions/` the healing notes live in.
pub const HEALING_FOLDER: &str = "healing";
/// The folder of `definitions/` the supervision declarations live in.
pub const SUPERVISION_FOLDER: &str = "supervision";

fn shown(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The validator of the `healing` folder: `path` is relative to `definitions/`. Every file is a
/// notes file and must be markdown (`.md`).
pub fn validate_healing(path: &Path, text: &str) -> Vec<Problem> {
    healing_diagnostics(path, text)
        .iter()
        .map(Diagnostic::to_problem)
        .collect()
}

/// The findings [`validate_healing`] prints; they have no line.
pub fn healing_diagnostics(path: &Path, _text: &str) -> Vec<Diagnostic> {
    let path = shown(path);
    if path.ends_with(".md") {
        return Vec::new();
    }
    vec![Diagnostic::new(
        path,
        format!("{HEALING_FOLDER}/ holds only healing notes, which are markdown files (.md)"),
    )]
}

/// The validator of the `supervision` folder: `path` is relative to `definitions/`.
/// `supervision/compatibility.toml` and `supervision/protected.toml` must parse; other files are
/// not judged here.
pub fn validate_supervision(path: &Path, text: &str) -> Vec<Problem> {
    supervision_diagnostics(path, text)
        .iter()
        .map(Diagnostic::to_problem)
        .collect()
}

/// The findings [`validate_supervision`] prints. The parsers' own text names the file and the
/// rule, so it is the whole message and the finding has no span.
pub fn supervision_diagnostics(path: &Path, text: &str) -> Vec<Diagnostic> {
    let path = shown(path);
    let reason = if path == compat::DECLARATION_FILE {
        Declaration::parse(text)
            .err()
            .map(|error| error.to_string())
    } else if path == protected::PROJECT_ADDITIONS_FILE {
        ProtectedSection::new(Some(text))
            .err()
            .map(|error| error.to_string())
    } else {
        None
    };
    reason
        .map(|reason| vec![Diagnostic::new(path, reason)])
        .unwrap_or_default()
}
