//! The local store of project profiles: `<state dir>/project-profiles/<project id>/`, directory
//! mode 0700, never inside a repository and never committed. This holds the pointer, the one
//! file that says which profile of a project is active on this machine, the last verify report,
//! the project's `install.lock`, and beside them each profile's confirmation
//! (`<slug>/confirmed.toml` and `<slug>/confirmed/`, see [`crate::confirmation`]), its install
//! manifest and what the install keeps beside it (see [`crate::install`]). Every file is written
//! with `write_atomic`.

use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use bongos_project_profile_model::manifest::Manifest;
use bongos_work_model::files::write_atomic;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

/// The folder of the store inside the state directory.
pub const STORE_DIR: &str = "project-profiles";
/// The pointer file of a project's folder.
pub const POINTER_FILE: &str = "pointer.toml";
/// The pointer's schema number.
pub const POINTER_SCHEMA: u32 = 1;
/// The lock an install or an uninstall of a project holds, in the project's folder.
pub const INSTALL_LOCK_FILE: &str = "install.lock";
/// The install manifest of a profile, in the profile's folder.
pub const MANIFEST_FILE: &str = "manifest.toml";
/// The environment files `set_variable` writes, in the profile's folder.
pub const ENV_DIR: &str = "env";
/// The originals of what an install replaced, by action id, in the profile's folder.
pub const ORIGINALS_DIR: &str = "originals";
/// The end of each command's output, by action id, in the profile's folder.
pub const OUTPUT_DIR: &str = "output";
/// The copies of undo scripts, by action id, in the profile's folder.
pub const UNDO_DIR: &str = "undo";
/// The last verify report of a project's folder: time, scope and results, no secret value.
pub const LAST_VERIFY_FILE: &str = "last-verify.toml";
/// The result of the last install of a profile, in the profile's folder beside its manifest:
/// the result line ("Installed N of M. Verify: ...") and the partial report under it.
pub const LAST_INSTALL_FILE: &str = "last-install.txt";

/// The active profile of a project on this machine.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pointer {
    pub schema: u32,
    /// The slug of the active profile.
    pub active: String,
    /// When the pointer was set (RFC 3339).
    pub set_at: String,
}

/// The store, rooted at `<state dir>/project-profiles`.
#[derive(Clone, Debug)]
pub struct Store {
    root: PathBuf,
}

impl Store {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    /// The store under the state directory of this app.
    pub fn in_state_dir() -> Self {
        Self::new(paths::state_dir().join(STORE_DIR))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The folder of `project`, not created. Refuses an id that is not a plain file name.
    pub fn project_dir(&self, project: &str) -> Result<PathBuf> {
        if !is_plain_name(project) {
            bail!("`{project}` is not a project id");
        }
        Ok(self.root.join(project))
    }

    /// The pointer of `project`; `None` when none is set. A pointer that cannot be read is an
    /// error: the caller answers as with no profile and says why.
    pub fn read_pointer(&self, project: &str) -> Result<Option<Pointer>> {
        let file = self.project_dir(project)?.join(POINTER_FILE);
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
        };
        let pointer: Pointer =
            toml::from_str(&text).with_context(|| format!("reading {}", file.display()))?;
        if pointer.schema != POINTER_SCHEMA {
            bail!(
                "{} has schema {}; this version reads schema {POINTER_SCHEMA}",
                file.display(),
                pointer.schema
            );
        }
        Ok(Some(pointer))
    }

    /// Sets the active profile of `project`. Only an install or a switch calls this.
    pub fn write_pointer(&self, project: &str, slug: &str, set_at: DateTime<Utc>) -> Result<()> {
        if !is_slug(slug) {
            bail!("`{slug}` is not a profile name");
        }
        let dir = self.project_dir(project)?;
        create_private_dir(&dir)?;
        let pointer = Pointer {
            schema: POINTER_SCHEMA,
            active: slug.to_string(),
            set_at: set_at.to_rfc3339_opts(SecondsFormat::Secs, true),
        };
        let text = toml::to_string(&pointer).context("serializing the pointer")?;
        write_atomic(&dir.join(POINTER_FILE), text.as_bytes())
            .with_context(|| format!("writing the pointer of project {project}"))
    }

    /// The file of `project`'s last verify report.
    pub fn last_verify_path(&self, project: &str) -> Result<PathBuf> {
        Ok(self.project_dir(project)?.join(LAST_VERIFY_FILE))
    }

    /// Replaces `project`'s last verify report with `text`, whole: a reader sees the old report
    /// or the new one, never part of either.
    pub fn write_last_verify(&self, project: &str, text: &str) -> Result<()> {
        let dir = self.project_dir(project)?;
        create_private_dir(&dir)?;
        write_atomic(&dir.join(LAST_VERIFY_FILE), text.as_bytes())
            .with_context(|| format!("writing the last verify report of project {project}"))
    }

    /// The text of `project`'s last verify report; `None` when no verify stored one.
    pub fn read_last_verify(&self, project: &str) -> Result<Option<String>> {
        let file = self.last_verify_path(project)?;
        match std::fs::read_to_string(&file) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("reading {}", file.display())),
        }
    }

    /// Replaces the result of the last install of profile `slug` of `project` with `text`,
    /// whole.
    pub fn write_last_install(&self, project: &str, slug: &str, text: &str) -> Result<()> {
        let dir = self.profile_dir(project, slug)?;
        create_private_dir(&dir)?;
        write_atomic(&dir.join(LAST_INSTALL_FILE), text.as_bytes())
            .with_context(|| format!("writing the result of the last install of {slug}"))
    }

    /// The result of the last install of profile `slug` of `project`; `None` when no install
    /// stored one.
    pub fn read_last_install(&self, project: &str, slug: &str) -> Result<Option<String>> {
        let file = self.profile_dir(project, slug)?.join(LAST_INSTALL_FILE);
        match std::fs::read_to_string(&file) {
            Ok(text) => Ok(Some(text)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).with_context(|| format!("reading {}", file.display())),
        }
    }
}

/// Why the install lock was not taken: another install or uninstall of the project holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallBusy {
    /// The holder's pid, when its lock file says it.
    pub pid: Option<u32>,
}

impl std::fmt::Display for InstallBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.pid {
            Some(pid) => write!(f, "another install of this project is running (pid {pid})"),
            None => write!(f, "another install of this project is running"),
        }
    }
}

impl std::error::Error for InstallBusy {}

/// The held `install.lock` of a project: an `flock(LOCK_EX | LOCK_NB)` on the open file, which
/// the kernel lets go when the file is closed, so a killed holder never blocks the next
/// install. Dropping it unlocks.
#[derive(Debug)]
pub struct InstallLock {
    _file: std::fs::File,
}

impl Store {
    /// Takes the install lock of `project` without waiting. Refused with [`InstallBusy`]
    /// ("another install of this project is running (pid N)") while an install or an uninstall
    /// of the project holds it, in this process or another.
    pub fn lock_install(&self, project: &str) -> Result<InstallLock> {
        let dir = self.project_dir(project)?;
        create_private_dir(&dir)?;
        let path = dir.join(INSTALL_LOCK_FILE);
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => {
                let mut text = String::new();
                file.read_to_string(&mut text).ok();
                let mut pid = text.trim().parse().ok();
                // A holder that has only just created the lock file may not have written its
                // pid yet: read once more.
                if pid.is_none() {
                    pid = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|text| text.trim().parse().ok());
                }
                return Err(InstallBusy { pid }.into());
            }
            Err(std::fs::TryLockError::Error(error)) => {
                return Err(error).with_context(|| format!("locking {}", path.display()));
            }
        }
        // The pid is written whole in one write over what was there, padded to the width of any
        // pid, so a reader never sees the file empty or holding part of two pids; `set_len` then
        // only drops what a longer file of an older version had beyond it.
        let text = format!("{:<10}\n", std::process::id());
        file.rewind()
            .and_then(|()| file.write_all(text.as_bytes()))
            .and_then(|()| file.set_len(text.len() as u64))
            .and_then(|()| file.flush())
            .with_context(|| format!("writing {}", path.display()))?;
        Ok(InstallLock { _file: file })
    }

    /// The manifest of profile `slug` of `project`; `None` when nothing was installed.
    pub fn read_manifest(&self, project: &str, slug: &str) -> Result<Option<Manifest>> {
        let file = self.manifest_path(project, slug)?;
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).with_context(|| format!("reading {}", file.display())),
        };
        Manifest::parse(&text)
            .map(Some)
            .map_err(anyhow::Error::msg)
            .with_context(|| format!("reading {}", file.display()))
    }

    /// Writes the manifest of profile `slug` of `project` with `write_atomic`.
    pub fn write_manifest(&self, project: &str, slug: &str, manifest: &Manifest) -> Result<()> {
        let file = self.manifest_path(project, slug)?;
        if let Some(parent) = file.parent() {
            create_private_dir(parent)?;
        }
        let text = manifest.to_toml().map_err(anyhow::Error::msg)?;
        write_atomic(&file, text.as_bytes()).with_context(|| format!("writing {}", file.display()))
    }

    pub fn manifest_path(&self, project: &str, slug: &str) -> Result<PathBuf> {
        Ok(self.profile_dir(project, slug)?.join(MANIFEST_FILE))
    }

    /// The slugs of the profiles of `project` that have a manifest here, in order.
    pub fn installed_slugs(&self, project: &str) -> Result<Vec<String>> {
        let dir = self.project_dir(project)?;
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error).with_context(|| format!("reading {}", dir.display())),
        };
        let mut slugs: Vec<String> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().into_string().ok())
            .filter(|name| is_slug(name) && dir.join(name).join(MANIFEST_FILE).is_file())
            .collect();
        slugs.sort();
        Ok(slugs)
    }

    /// Deletes the manifest of profile `slug` of `project`; one that is already gone is no
    /// error. Only an uninstall that ran every line calls this.
    pub fn remove_manifest(&self, project: &str, slug: &str) -> Result<()> {
        let file = self.manifest_path(project, slug)?;
        match std::fs::remove_file(&file) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("removing {}", file.display())),
        }
    }

    /// Every `manifest.toml` under the store, by project id and slug, each parsed or with why
    /// it cannot be read.
    pub fn installed(&self) -> Vec<Installed> {
        let mut out = Vec::new();
        for project in sorted_names(&self.root) {
            let Ok(project_dir) = self.project_dir(&project) else {
                continue;
            };
            for slug in sorted_names(&project_dir) {
                if !is_slug(&slug) || !project_dir.join(&slug).join(MANIFEST_FILE).is_file() {
                    continue;
                }
                let manifest = match self.read_manifest(&project, &slug) {
                    Ok(Some(manifest)) => Ok(manifest),
                    Ok(None) => continue,
                    Err(error) => Err(format!("{error:#}")),
                };
                out.push(Installed {
                    project: project.clone(),
                    slug,
                    manifest,
                });
            }
        }
        out
    }

    /// The installed manifests of `project`.
    pub fn installed_in(&self, project: &str) -> Vec<Installed> {
        self.installed()
            .into_iter()
            .filter(|installed| installed.project == project)
            .collect()
    }

    /// The file that keeps how much of the scheduled-misses file was read.
    pub fn misses_offset_path(&self) -> PathBuf {
        self.root.join(MISSES_OFFSET_FILE)
    }
}

/// The offset into the scheduled-misses file up to which notices were shown, in the store's
/// folder.
pub const MISSES_OFFSET_FILE: &str = "misses.offset";

/// An install manifest found in the store.
#[derive(Clone, Debug)]
pub struct Installed {
    pub project: String,
    pub slug: String,
    /// The manifest, or why it cannot be read.
    pub manifest: std::result::Result<Manifest, String>,
}

/// The names of the folders in `dir`, sorted; none when it cannot be read.
fn sorted_names(dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort();
    names
}

/// Whether `text` is a profile slug: `[a-z0-9][a-z0-9-]*`.
pub fn is_slug(text: &str) -> bool {
    let mut chars = text.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn is_plain_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('.')
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Creates `dir` and its missing parents with mode 0700, and makes `dir` itself 0700.
pub(crate) fn create_private_dir(dir: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        let parent = dir.parent();
        for folder in parent.into_iter().chain([dir]) {
            std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
                .with_context(|| format!("restricting {}", folder.display()))?;
        }
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(())
}
