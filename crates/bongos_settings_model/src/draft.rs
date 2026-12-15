//! Staged edits over a hand-written settings file. Rendering changes only the staged paths, so
//! everything else in the file (comments, trailing commas, key order, unknown keys) survives byte
//! for byte.

use std::{collections::BTreeMap, ops::Range};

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
    #[error("a key on the way to `{0}` is written with escapes in the settings file")]
    EscapedKey(SettingPath),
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
    ///
    /// A key added to an object with no keys yet (only comments, or `{}`) is inserted just
    /// before that object's closing brace, so its comments stay where they are. New text is
    /// indented with spaces and joined with `\n`, even in a file that uses tabs or CRLF line
    /// endings; the file's own text is left as it is.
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
                    if written_with_escapes(&text, &keys) {
                        return Err(RenderError::EscapedKey(path.clone()));
                    }
                    match staged {
                        Staged::Remove => continue,
                        Staged::Set(value) => {
                            if let Some((range, insertion)) =
                                insert_into_empty_object(&text, &keys, value)
                            {
                                text.replace_range(range, &insertion);
                                continue;
                            }
                        }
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

    /// The file parsed, or none when it does not parse, for [`Draft::effective_in`].
    pub fn parsed_base(&self) -> Option<Value> {
        parse(&self.base)
    }

    /// [`Draft::effective`] over the file parsed once by [`Draft::parsed_base`]. Reading every
    /// row of the settings editor this way parses the file once, not once a row.
    pub fn effective_in(
        &self,
        parsed: Option<&Value>,
        path: &SettingPath,
        default: Option<&Value>,
    ) -> Option<Value> {
        match self.staged.get(path) {
            Some(Staged::Set(value)) => Some(value.clone()),
            Some(Staged::Remove) => default.cloned(),
            None => parsed
                .and_then(|root| lookup(root, path))
                .cloned()
                .or_else(|| default.cloned()),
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

/// The keys of `path`. An empty path (the whole file) is refused like a list item, and so is a
/// key after the first shaped `#<digits>`, which `settings_json` would take for a list index and
/// write a list over the object holding it.
fn key_path(path: &SettingPath) -> Result<Vec<&str>, RenderError> {
    if path.0.is_empty() {
        return Err(RenderError::UnsupportedSegment(path.clone()));
    }
    path.0
        .iter()
        .enumerate()
        .map(|(index, segment)| match segment {
            PathSegment::Key(key) if index > 0 && is_index_key(key) => {
                Err(RenderError::UnsupportedSegment(path.clone()))
            }
            PathSegment::Key(key) => Ok(key.as_str()),
            PathSegment::Item | PathSegment::AnyKey => {
                Err(RenderError::UnsupportedSegment(path.clone()))
            }
        })
        .collect()
}

fn is_index_key(key: &str) -> bool {
    key.strip_prefix('#')
        .is_some_and(|digits| digits.parse::<usize>().is_ok())
}

/// How many keys of `keys` lead to an existing value (each appearing once), and that value's
/// byte range in `text`. Zero keys means the top-level value.
fn deepest_located(text: &str, keys: &[&str]) -> Option<(usize, Range<usize>)> {
    (0..keys.len()).rev().find_map(|depth| {
        match settings_json::locate_value_in_json_text(text, &keys[..depth]) {
            ValueLocation::Found(range) => Some((depth, range)),
            _ => None,
        }
    })
}

/// Whether the key `settings_json` could not find (it compares key text as written) is in the
/// parsed file anyway, written with escapes such as `"a"`. Setting it would add a duplicate
/// and removing it would leave it.
fn written_with_escapes(text: &str, keys: &[&str]) -> bool {
    let (Some((depth, _)), Some(root)) = (deepest_located(text, keys), parse(text)) else {
        return false;
    };
    keys[..=depth]
        .iter()
        .try_fold(&root, |value, key| value.as_object()?.get(*key))
        .is_some()
}

/// When the deepest object on the way to `keys` has no keys yet (only comments, or `{}`), the
/// edit that adds the missing keys just before its closing brace, replacing only the whitespace
/// there. `settings_json` would instead rewrite the whole object and lose its comments.
fn insert_into_empty_object(
    text: &str,
    keys: &[&str],
    value: &Value,
) -> Option<(Range<usize>, String)> {
    let (depth, range) = deepest_located(text, keys)?;
    let object = &text[range.clone()];
    if !object.ends_with('}') || !parse(object)?.as_object()?.is_empty() {
        return None;
    }
    let close = range.end - 1;
    let content_end = text[..close].trim_end().len();
    let line_start = text[..range.start]
        .rfind('\n')
        .map_or(0, |newline| newline + 1);
    let indent: String = text[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let inner_indent = format!("{indent}{}", " ".repeat(TAB_SIZE));
    let nested = keys[depth + 1..]
        .iter()
        .rev()
        .fold(value.clone(), |value, key| {
            Value::Object([(key.to_string(), value)].into_iter().collect())
        });
    let key = serde_json::to_string(keys[depth]).ok()?;
    let pretty = settings_json::to_pretty_json(&nested, TAB_SIZE, inner_indent.len());
    Some((
        content_end..close,
        format!("\n{inner_indent}{key}: {pretty}\n{indent}"),
    ))
}
