//! Staged edits over a hand-written settings file. Rendering changes only the staged paths, so
//! everything else in the file (comments, trailing commas, key order, unknown keys) survives byte
//! for byte.

use std::collections::BTreeMap;

use serde_json::Value;
use settings_json::ValueLocation;

use crate::{PathSegment, SettingPath, Staged};

const TAB_SIZE: usize = 2;

/// Why a draft could not be rendered. A render never guesses: it refuses instead.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RenderError {
    #[error("the settings file could not be parsed")]
    UnparseableBase,
    #[error("the key `{0}` appears more than once in the settings file")]
    DuplicatedKey(SettingPath),
    #[error("a value on the way to `{0}` is not an object")]
    NotAnObject(SettingPath),
    #[error("the path `{0}` names a list item, any key or the whole file, not one setting")]
    UnsupportedSegment(SettingPath),
    #[error("the edited settings file would not parse")]
    UnparseableResult,
}

/// The settings file as it is on disk (`base`) and the edits waiting to be written to it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Draft {
    pub base: String,
    pub staged: BTreeMap<SettingPath, Staged>,
}

impl Draft {
    pub fn new(base: String) -> Draft {
        Draft {
            base,
            staged: BTreeMap::new(),
        }
    }

    /// Stages an edit. An edit that would leave the file's own value as it is (a `Set` to the
    /// value already there, or a `Remove` of a key the file lacks) is dropped, together with any
    /// edit staged before it for the same path. When the file does not parse, the edit is staged
    /// as it is, and rendering refuses.
    pub fn stage(&mut self, path: SettingPath, staged: Staged) {
        if is_no_op(&self.base, &path, &staged) {
            self.staged.remove(&path);
        } else {
            self.staged.insert(path, staged);
        }
    }

    pub fn unstage(&mut self, path: &SettingPath) {
        self.staged.remove(path);
    }

    /// The file's text with every staged edit applied, in path order. An empty draft returns the
    /// file unchanged, even one that does not parse.
    pub fn render(&self) -> Result<String, RenderError> {
        if self.staged.is_empty() {
            return Ok(self.base.clone());
        }
        let mut text = if self.base.trim().is_empty() {
            "{}".to_string()
        } else {
            if parse(&self.base).is_none() {
                return Err(RenderError::UnparseableBase);
            }
            self.base.clone()
        };
        for (path, staged) in &self.staged {
            let keys = key_path(path)?;
            match settings_json::locate_value_in_json_text(&text, &keys) {
                ValueLocation::Found(_) => {}
                ValueLocation::Absent => {
                    if *staged == Staged::Remove {
                        continue;
                    }
                }
                ValueLocation::Duplicated => return Err(RenderError::DuplicatedKey(path.clone())),
                ValueLocation::NotLocated => return Err(RenderError::NotAnObject(path.clone())),
            }
            let value = match staged {
                Staged::Set(value) => Some(value),
                Staged::Remove => None,
            };
            let (range, replacement) =
                settings_json::replace_value_in_json_text(&text, &keys, TAB_SIZE, value, None);
            text.replace_range(range, &replacement);
        }
        if parse(&text).is_none() {
            return Err(RenderError::UnparseableResult);
        }
        Ok(text)
    }

    /// The value a row shows: the staged one, else the file's, else `default`. A staged `Remove`
    /// shows `default`.
    pub fn effective(&self, path: &SettingPath, default: Option<&Value>) -> Option<Value> {
        match self.staged.get(path) {
            Some(Staged::Set(value)) => Some(value.clone()),
            Some(Staged::Remove) => default.cloned(),
            None => file_value(&self.base, path).or_else(|| default.cloned()),
        }
    }

    /// Replaces the file (it changed on disk), drops staged edits the new file already has, and
    /// returns how many staged keys a save would still change.
    pub fn rebase(&mut self, new_base: String) -> usize {
        self.base = new_base;
        let base = &self.base;
        self.staged
            .retain(|path, staged| !is_no_op(base, path, staged));
        self.staged.len()
    }
}

fn parse(text: &str) -> Option<Value> {
    serde_json_lenient::from_str(text).ok()
}

/// Whether `staged` would leave the value at `path` in `base` as it is. `false` when `base` does
/// not parse, so the edit stays and rendering refuses.
fn is_no_op(base: &str, path: &SettingPath, staged: &Staged) -> bool {
    let file = if base.trim().is_empty() {
        None
    } else {
        let Some(root) = parse(base) else {
            return false;
        };
        lookup(&root, path).cloned()
    };
    match staged {
        Staged::Set(value) => file.as_ref() == Some(value),
        Staged::Remove => file.is_none(),
    }
}

/// The file's value at `path`, when the file parses and has one.
fn file_value(base: &str, path: &SettingPath) -> Option<Value> {
    lookup(&parse(base)?, path).cloned()
}

fn lookup<'a>(root: &'a Value, path: &SettingPath) -> Option<&'a Value> {
    path.0
        .iter()
        .try_fold(root, |value, segment| match segment {
            PathSegment::Key(key) => value.as_object()?.get(key),
            PathSegment::Item | PathSegment::AnyKey => None,
        })
}

/// The keys of `path`. An empty path (the whole file) is refused like a list item.
fn key_path(path: &SettingPath) -> Result<Vec<&str>, RenderError> {
    if path.0.is_empty() {
        return Err(RenderError::UnsupportedSegment(path.clone()));
    }
    path.0
        .iter()
        .map(|segment| match segment {
            PathSegment::Key(key) => Ok(key.as_str()),
            PathSegment::Item | PathSegment::AnyKey => {
                Err(RenderError::UnsupportedSegment(path.clone()))
            }
        })
        .collect()
}
