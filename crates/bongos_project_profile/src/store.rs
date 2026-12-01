//! The local store of project profiles: `<state dir>/project-profiles/<project id>/`, directory
//! mode 0700, never inside a repository and never committed. This holds the pointer, the one
//! file that says which profile of a project is active on this machine, the last verify report,
//! and each profile's confirmation (`<slug>/confirmed.toml` and `<slug>/confirmed/`, see
//! [`crate::confirmation`]); later steps add their files beside them. Every file is written
//! with `write_atomic`.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use bongos_work_model::files::write_atomic;
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

/// The folder of the store inside the state directory.
pub const STORE_DIR: &str = "project-profiles";
/// The pointer file of a project's folder.
pub const POINTER_FILE: &str = "pointer.toml";
/// The pointer's schema number.
pub const POINTER_SCHEMA: u32 = 1;
/// The last verify report of a project's folder: time, scope and results, no secret value.
pub const LAST_VERIFY_FILE: &str = "last-verify.toml";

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
