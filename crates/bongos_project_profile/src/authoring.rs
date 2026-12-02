//! The files side of `project profile: new`, `show` and `validate`: no window, no state.
//!
//! - `new` makes the folder `profiles/<name>/` of a working copy's `definitions/`: a copy of
//!   the active project profile's folder with its `name` and `expects.host` set, or a skeleton
//!   with those two keys, the host being this machine's.
//! - `show` reads a profile's `profile.toml` at master.
//! - `validate` runs both layers of validation over the `definitions/` folder of a working copy
//!   or of master, as the landing check does, and lists each problem with its file and line.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use bongos_project_profile_model::format::ProfileProblem;
use bongos_project_profile_model::parse_profile;
use bongos_project_profile_model::validate::Rules;

use crate::commits::CommitProfiles;
use crate::definition_files::{DefinitionFiles, PROFILE_FILE, PROFILES_FOLDER};
use crate::folder::validate_profiles_folder;
use crate::landing::profile_problems;
use crate::store::is_slug;

/// The text of a quoted TOML string.
fn quoted(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

/// A skeleton `profile.toml`: its name and the host it is a hint for.
pub fn skeleton(name: &str, host: &str) -> String {
    format!(
        "schema = 1\nname = {}\n\n[expects]\nhost = {}\n",
        quoted(name),
        quoted(host)
    )
}

fn key_of(line: &str) -> &str {
    line.split('=').next().unwrap_or("").trim()
}

/// `text` with its top-level `name` and its `expects.host` set; the rest is kept as written.
/// When the result does not parse as a project profile the text is returned as it was.
pub fn set_name_and_host(text: &str, name: &str, host: &str) -> String {
    let name_line = format!("name = {}", quoted(name));
    let host_line = format!("host = {}", quoted(host));
    let mut out: Vec<String> = Vec::new();
    let (mut top, mut in_expects, mut saw_expects) = (true, false, false);
    let (mut name_done, mut host_done) = (false, false);
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with('[') {
            if in_expects && !host_done {
                out.push(host_line.clone());
                host_done = true;
            }
            top = false;
            in_expects = trimmed.trim_end() == "[expects]";
            saw_expects |= in_expects;
            out.push(line.to_string());
        } else if top && !name_done && key_of(trimmed) == "name" {
            out.push(name_line.clone());
            name_done = true;
        } else if in_expects && key_of(trimmed) == "host" {
            out.push(host_line.clone());
            host_done = true;
        } else {
            out.push(line.to_string());
        }
    }
    if in_expects && !host_done {
        out.push(host_line.clone());
        host_done = true;
    }
    if !name_done {
        out.insert(0, name_line);
    }
    if !host_done && !saw_expects {
        out.push(String::new());
        out.push("[expects]".to_string());
        out.push(host_line);
    }
    let edited = out.join("\n") + "\n";
    if parse_profile(PROFILE_FILE, &edited).is_ok() {
        edited
    } else {
        text.to_string()
    }
}

/// Copies the files of `from` into `to`, links and anything but files and folders left out.
fn copy_folder(from: &Path, to: &Path) -> Result<()> {
    std::fs::create_dir_all(to).with_context(|| format!("making {}", to.display()))?;
    for entry in std::fs::read_dir(from).with_context(|| format!("reading {}", from.display()))? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_folder(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)
                .with_context(|| format!("copying {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// Makes the project profile `slug` named `name` in `definitions` (the `definitions/` folder of
/// a working copy): a copy of the profile `copy_of` of the same folder, or a skeleton, either
/// with `host` as the host it expects. Answers the path of its `profile.toml`. Refuses a name
/// that is taken.
pub fn make_profile_folder(
    definitions: &Path,
    copy_of: Option<&str>,
    slug: &str,
    name: &str,
    host: &str,
) -> Result<PathBuf> {
    if !is_slug(slug) {
        bail!("`{slug}` is not a project profile name; use a-z, 0-9 and -");
    }
    let folder = definitions.join(PROFILES_FOLDER).join(slug);
    if folder.exists() {
        bail!("there is already a project profile named {slug}");
    }
    let file = folder.join(PROFILE_FILE);
    match copy_of {
        Some(source) => {
            let from = definitions.join(PROFILES_FOLDER).join(source);
            copy_folder(&from, &folder)?;
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("reading {}", file.display()))?;
            std::fs::write(&file, set_name_and_host(&text, name, host))
                .with_context(|| format!("writing {}", file.display()))?;
        }
        None => {
            std::fs::create_dir_all(&folder)
                .with_context(|| format!("making {}", folder.display()))?;
            std::fs::write(&file, skeleton(name, host))
                .with_context(|| format!("writing {}", file.display()))?;
        }
    }
    Ok(file)
}

/// The `profile.toml` of `slug` at the commit `at` was read at.
pub fn master_profile_text(at: &CommitProfiles, slug: &str) -> Option<String> {
    let bytes = at.folders.get(slug)?.get(PROFILE_FILE)?;
    Some(String::from_utf8_lossy(bytes).into_owned())
}

/// Which `definitions/` folder `validate` checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    /// The working copy the focused editor's file is in.
    WorkingCopy {
        name: String,
    },
    Master,
}

/// The folders of one open project: master's `repository/` and each working copy.
pub struct Folders {
    pub repository: PathBuf,
    /// (name, path) of each working copy.
    pub working_copies: Vec<(String, PathBuf)>,
}

/// The `definitions/` folder to validate: the working copy of the focused editor's file when it
/// is in one, else master's.
pub fn checked_folder(
    focused: Option<&Path>,
    folders: &Folders,
    definitions_dir: &str,
) -> (Checked, PathBuf) {
    if let Some(path) = focused
        && let Some((name, root)) = folders
            .working_copies
            .iter()
            .find(|(_, root)| path.starts_with(root))
    {
        return (
            Checked::WorkingCopy { name: name.clone() },
            root.join(definitions_dir),
        );
    }
    (Checked::Master, folders.repository.join(definitions_dir))
}

/// One problem of a project profile file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// Relative to `definitions/`.
    pub file: String,
    /// 1-based.
    pub line: usize,
    pub reason: String,
    pub warning: bool,
}

/// Both layers over the project profiles of `definitions`: the per-file rules of the folder
/// validator, then the rules of the landing check (settings, other folders, links). Each
/// problem once, ordered by file and line.
pub fn validate_definitions(definitions: &Path, rules: &Rules) -> Vec<Found> {
    let files = DefinitionFiles::load(definitions);
    let mut found: Vec<Found> = profile_problems(&files, rules)
        .into_iter()
        .map(|problem: ProfileProblem| Found {
            file: problem.file,
            line: problem.line,
            reason: problem.reason,
            warning: problem.warning,
        })
        .collect();
    for (_, path, text) in files.profiles() {
        for problem in validate_profiles_folder(Path::new(&path), &text) {
            let (line, reason) = split_line(&problem.reason);
            found.push(Found {
                file: problem.path,
                line,
                reason,
                warning: false,
            });
        }
    }
    found.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.line.cmp(&b.line))
            .then_with(|| a.reason.cmp(&b.reason))
    });
    found.dedup();
    found
}

/// "line 3: reason" as (3, "reason"); a reason with no line is on line 1.
fn split_line(reason: &str) -> (usize, String) {
    reason
        .strip_prefix("line ")
        .and_then(|rest| rest.split_once(':'))
        .and_then(|(line, reason)| Some((line.trim().parse().ok()?, reason.trim().to_string())))
        .unwrap_or((1, reason.to_string()))
}

/// The text of the buffer `validate` shows and the file and 1-based line each row of it names.
pub fn problems_text(
    what: &str,
    definitions: &Path,
    found: &[Found],
) -> (String, Vec<(u32, PathBuf, usize)>) {
    let mut text = String::new();
    let count = match found.len() {
        0 => "no problems".to_string(),
        1 => "1 problem".to_string(),
        count => format!("{count} problems"),
    };
    text.push_str(&format!("Project profile validation of {what}: {count}\n"));
    if !found.is_empty() {
        text.push_str("enter opens the file at the line\n\n");
    }
    let mut rows = Vec::new();
    let first = text.lines().count() as u32;
    for (row, problem) in (first..).zip(found) {
        let kind = if problem.warning { "warning: " } else { "" };
        text.push_str(&format!(
            "{}:{}: {kind}{}\n",
            problem.file, problem.line, problem.reason
        ));
        rows.push((row, definitions.join(&problem.file), problem.line));
    }
    (text, rows)
}
