//! The `watchers/` definition folder: its validator, the shipped declarations and how a project's
//! declarations layer over them.
//!
//! A declaration is `watchers/<name>.toml`. The shipped declarations are written to the shipped
//! layer; a project declaration with the same name replaces a shipped one, and one with
//! `enabled = false` turns it off. Files deeper in the folder (scripts) are not declarations.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bongos_project_repo_model::{Diagnostic, Problem};
use bongos_supervision_model::watchers::{self, Declaration, DeclarationError, ErrorKind};
use bongos_workflow::definitions::{ShippedFile, materialize};

/// The folder of `definitions/` the watcher declarations live in.
pub const WATCHERS_FOLDER: &str = "watchers";

/// The declarations bongos ships, by path relative to the definitions folder.
pub const SHIPPED_DECLARATIONS: [ShippedFile; 11] = [
    ShippedFile {
        path: "watchers/stall.toml",
        contents: include_str!("../../assets/watchers/stall.toml"),
    },
    ShippedFile {
        path: "watchers/dead-process.toml",
        contents: include_str!("../../assets/watchers/dead-process.toml"),
    },
    ShippedFile {
        path: "watchers/halt.toml",
        contents: include_str!("../../assets/watchers/halt.toml"),
    },
    ShippedFile {
        path: "watchers/low-disk.toml",
        contents: include_str!("../../assets/watchers/low-disk.toml"),
    },
    ShippedFile {
        path: "watchers/missing-drive.toml",
        contents: include_str!("../../assets/watchers/missing-drive.toml"),
    },
    ShippedFile {
        path: "watchers/heartbeat.toml",
        contents: include_str!("../../assets/watchers/heartbeat.toml"),
    },
    ShippedFile {
        path: "watchers/queue-exhausted.toml",
        contents: include_str!("../../assets/watchers/queue-exhausted.toml"),
    },
    ShippedFile {
        path: "watchers/waiting-too-long.toml",
        contents: include_str!("../../assets/watchers/waiting-too-long.toml"),
    },
    ShippedFile {
        path: "watchers/stuck-holder.toml",
        contents: include_str!("../../assets/watchers/stuck-holder.toml"),
    },
    ShippedFile {
        path: "watchers/overrun.toml",
        contents: include_str!("../../assets/watchers/overrun.toml"),
    },
    ShippedFile {
        path: "watchers/starved.toml",
        contents: include_str!("../../assets/watchers/starved.toml"),
    },
];

/// `<data dir>/supervision/shipped/<version>`: the shipped layer of this version.
pub fn shipped_layer_dir(data_dir: &Path, version: &str) -> PathBuf {
    data_dir.join("supervision").join("shipped").join(version)
}

/// Writes the shipped declarations missing from the shipped layer at `dir`; returns how many.
pub fn write_shipped_layer(dir: &Path) -> Result<usize, String> {
    materialize(dir, &SHIPPED_DECLARATIONS).map_err(|error| error.to_string())
}

/// The name of the declaration at `path` (relative to the definitions folder, `/` separators):
/// `stall` for `watchers/stall.toml`. `None` for anything else, scripts included.
pub(crate) fn declaration_name(path: &str) -> Option<&str> {
    let rest = path.strip_prefix(WATCHERS_FOLDER)?.strip_prefix('/')?;
    let name = rest.strip_suffix(".toml")?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

/// What a declaration error says, without its file and line.
pub fn describe(kind: &ErrorKind) -> String {
    match kind {
        ErrorKind::Syntax(message) => format!("not valid TOML: {message}"),
        ErrorKind::UnknownKey(key) => format!("unknown key `{key}`"),
        ErrorKind::BadValue(message) => message.clone(),
        ErrorKind::UseXorProgram => "name exactly one of `use` and `program`".to_string(),
        ErrorKind::UnknownBuiltin(name) => format!("no built-in watcher is named `{name}`"),
        ErrorKind::ProgramOutsideWatchers(path) => {
            format!("the script `{path}` is not under `watchers/`")
        }
        ErrorKind::UnknownThreshold { builtin, key } => {
            format!("the built-in `{builtin}` reads no threshold `{key}`")
        }
        ErrorKind::HealerOnNonRun { builtin } => {
            format!("`{builtin}` never watches a run, so it cannot go to the healer")
        }
    }
}

fn diagnostic(error: &DeclarationError) -> Diagnostic {
    Diagnostic::new(error.file.clone(), describe(&error.kind))
        .at(u32::try_from(error.line).unwrap_or(u32::MAX))
}

/// Parses and checks one declaration; every error carries its file and line. A declaration that
/// only turns a watcher off (`enabled = false` with neither `use` nor `program`) is sound.
pub(crate) fn check_declaration(
    path: &str,
    text: &str,
) -> Result<Declaration, Vec<DeclarationError>> {
    let declaration = watchers::parse(path, text)?;
    let only_disables =
        !declaration.enabled && declaration.use_builtin.is_none() && declaration.program.is_none();
    let mut errors = declaration.validate();
    if only_disables {
        errors.retain(|error| error.kind != ErrorKind::UseXorProgram);
    }
    if errors.is_empty() {
        Ok(declaration)
    } else {
        Err(errors)
    }
}

/// The validator of the `watchers` folder: `path` is relative to `definitions/`. Only the
/// declarations (`watchers/<name>.toml`) are judged; scripts are not.
pub fn validate_folder(path: &Path, text: &str) -> Vec<Problem> {
    folder_diagnostics(path, text)
        .iter()
        .map(Diagnostic::to_problem)
        .collect()
}

/// The findings [`validate_folder`] prints, each with its line as its span.
pub fn folder_diagnostics(path: &Path, text: &str) -> Vec<Diagnostic> {
    let shown = path.to_string_lossy().replace('\\', "/");
    if declaration_name(&shown).is_none() {
        return Vec::new();
    }
    match check_declaration(&shown, text) {
        Ok(_) => Vec::new(),
        Err(errors) => errors.iter().map(diagnostic).collect(),
    }
}

/// The declarations in force: the shipped ones with the project's (`project`: text by path
/// relative to the definitions folder) laid over them by name, without the disabled ones, by
/// name. The second list holds each project declaration that does not check, with why; a shipped
/// declaration it would have replaced stays in force.
pub fn effective(
    project: &BTreeMap<String, String>,
) -> (BTreeMap<String, Declaration>, Vec<(String, String)>) {
    let mut layered: BTreeMap<String, Declaration> = BTreeMap::new();
    for shipped in &SHIPPED_DECLARATIONS {
        let Some(name) = declaration_name(shipped.path) else {
            continue;
        };
        if let Ok(declaration) = check_declaration(shipped.path, shipped.contents) {
            layered.insert(name.to_string(), declaration);
        }
    }
    let mut problems = Vec::new();
    for (path, text) in project {
        let Some(name) = declaration_name(path) else {
            continue;
        };
        match check_declaration(path, text) {
            Ok(declaration) => {
                layered.insert(name.to_string(), declaration);
            }
            Err(errors) => problems.push((
                name.to_string(),
                errors
                    .iter()
                    .map(|error| format!("line {}: {}", error.line, describe(&error.kind)))
                    .collect::<Vec<_>>()
                    .join("; "),
            )),
        }
    }
    layered.retain(|_, declaration| declaration.enabled);
    (layered, problems)
}
