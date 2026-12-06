//! Notes: the markdown files under a task's or project's `notes/` directory, the manifest that
//! names the default one, and the rules that read a title or hide a path.

use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::layout::{NOTES_DIR, NOTES_MANIFEST};
use crate::types::Extra;

/// How many bytes of a note are searched for its title heading.
const TITLE_WINDOW: usize = 64 * 1024;

fn schema_one() -> u32 {
    1
}

/// `notes/.notes.toml`. Unknown keys are kept.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NotesManifest {
    #[serde(default = "schema_one")]
    pub schema: u32,
    /// The default note's path relative to `notes/`; an empty string means there is none, which
    /// differs from the key being absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Default for NotesManifest {
    fn default() -> Self {
        Self {
            schema: 1,
            default: None,
            extra: Extra::new(),
        }
    }
}

impl NotesManifest {
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    /// Reads `<dir>/notes/.notes.toml`; `None` when it is missing or unparsable.
    pub fn read(dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(dir.join(NOTES_DIR).join(NOTES_MANIFEST)).ok()?;
        Self::parse(&text).ok()
    }
}

/// The title of a note: its first ATX heading (any level) within the first 64 KiB, with the `#`
/// marks, the surrounding spaces and an optional closing `#` run removed. `None` when there is no
/// heading or its text is empty.
pub fn note_title(text: &str) -> Option<String> {
    let mut end = text.len().min(TITLE_WINDOW);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    for line in text[..end].lines() {
        let line = line.trim_start_matches(' ');
        let hashes = line.bytes().take_while(|&byte| byte == b'#').count();
        if hashes == 0 || hashes > 6 {
            continue;
        }
        let rest = &line[hashes..];
        if !rest.is_empty() && !rest.starts_with(' ') {
            continue;
        }
        let rest = rest.trim();
        let without_closing = rest.trim_end_matches('#');
        let title = if without_closing.is_empty() || without_closing.ends_with(' ') {
            without_closing.trim()
        } else {
            rest
        };
        return (!title.is_empty()).then(|| title.to_string());
    }
    None
}

/// The default note of the task or project directory `dir`, as `<dir>/notes/<name>`: the
/// manifest's `default` when that file exists; none when the manifest says `""`; otherwise
/// `task.md`, then `project.md`, when it exists. A manifest default that is absolute or contains
/// `..` counts as missing.
pub fn default_note(dir: &Path) -> Option<PathBuf> {
    let notes = dir.join(NOTES_DIR);
    if let Some(name) = NotesManifest::read(dir).and_then(|manifest| manifest.default) {
        if name.is_empty() {
            return None;
        }
        let relative = Path::new(&name);
        let safe = relative
            .components()
            .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
        if safe {
            let path = notes.join(relative);
            if path.is_file() {
                return Some(path);
            }
        }
    }
    ["task.md", "project.md"]
        .into_iter()
        .map(|name| notes.join(name))
        .find(|path| path.is_file())
}

/// Whether `relative`, a path relative to a task or project directory, is private to notes: its
/// first component is `notes` and a later component starts with `.`.
pub fn is_notes_private(relative: &Path) -> bool {
    let mut components = relative.components();
    components.next() == Some(Component::Normal(NOTES_DIR.as_ref()))
        && components.any(|component| {
            matches!(component, Component::Normal(name) if name.as_encoded_bytes().starts_with(b"."))
        })
}
