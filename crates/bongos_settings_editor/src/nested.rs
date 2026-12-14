//! Paths into the items of a list and the values of a map, and the staging that goes with them.
//!
//! The rows of a list item or a map value carry paths with an `Item` or `AnyKey` segment. To draw
//! one, the segment is replaced: by the map key for a map, and by an index key (`#0`, `#1`, ...)
//! for a list item. A change at a path through an index key never stages that path: it edits the
//! list the path goes through and stages the whole list, so the file's other keys are untouched.

use bongos_settings_model::{DefaultShown, Draft, PathSegment, RowSpec, SettingPath, Staged};
use serde_json::Value;

use crate::controls;
use crate::view::RowDisplay;

/// The segment that stands for the list item at `index`.
pub fn index_segment(index: usize) -> PathSegment {
    PathSegment::Key(format!("#{index}"))
}

/// The index an index segment stands for.
pub fn item_index(segment: &PathSegment) -> Option<usize> {
    match segment {
        PathSegment::Key(key) => key.strip_prefix('#')?.parse().ok(),
        _ => None,
    }
}

/// Whether `key` can name an entry of a map: it is not blank and does not look like an index.
pub fn is_valid_key(key: &str) -> bool {
    !key.trim().is_empty() && item_index(&PathSegment::Key(key.to_string())).is_none()
}

/// The position of the first index segment after the first segment of `path`.
fn first_index(path: &SettingPath) -> Option<usize> {
    path.0
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, segment)| item_index(segment).is_some())
        .map(|(position, _)| position)
}

fn descend<'a>(value: &'a Value, rest: &[PathSegment]) -> Option<&'a Value> {
    rest.iter().try_fold(value, |value, segment| {
        match (item_index(segment), value, segment) {
            (Some(index), Value::Array(items), _) => items.get(index),
            (_, _, PathSegment::Key(key)) => value.as_object()?.get(key),
            _ => None,
        }
    })
}

/// The value a row at `path` shows: staged, else the file's. Index keys read into lists.
pub fn current_value(draft: &Draft, path: &SettingPath) -> Option<Value> {
    match first_index(path) {
        None => draft.effective(path, None),
        Some(position) => {
            let list = draft.effective(&SettingPath(path.0[..position].to_vec()), None)?;
            descend(&list, &path.0[position..]).cloned()
        }
    }
}

fn edit(value: &mut Value, rest: &[PathSegment], staged: Staged) {
    let Some((PathSegment::Key(key), tail)) = rest.split_first() else {
        return;
    };
    if let (Some(index), Value::Array(items)) =
        (item_index(&PathSegment::Key(key.clone())), &mut *value)
    {
        if tail.is_empty() {
            match staged {
                Staged::Set(new) if index < items.len() => items[index] = new,
                Staged::Set(new) if index == items.len() => items.push(new),
                Staged::Remove if index < items.len() => {
                    items.remove(index);
                }
                _ => {}
            }
        } else if let Some(item) = items.get_mut(index) {
            edit(item, tail, staged);
        }
        return;
    }
    if !value.is_object() {
        *value = Value::Object(Default::default());
    }
    let Value::Object(map) = value else {
        return;
    };
    if tail.is_empty() {
        match staged {
            Staged::Set(new) => {
                map.insert(key.clone(), new);
            }
            Staged::Remove => {
                map.remove(key);
            }
        }
    } else {
        edit(map.entry(key.clone()).or_insert(Value::Null), tail, staged);
    }
}

/// Stages `staged` for `path`. A path through a list item stages the whole list instead.
pub fn stage(draft: &mut Draft, path: SettingPath, staged: Staged) {
    let Some(position) = first_index(&path) else {
        draft.stage(path, staged);
        return;
    };
    let list_path = SettingPath(path.0[..position].to_vec());
    let mut list = match draft.effective(&list_path, None) {
        Some(list @ Value::Array(_)) => list,
        _ => Value::Array(Vec::new()),
    };
    edit(&mut list, &path.0[position..], staged);
    draft.stage(list_path, Staged::Set(list));
}

/// The row of `spec` as it shows under `parent`, with `segment` in place of the `Item` or
/// `AnyKey` segment that follows the parent's path.
pub fn child_row(
    spec: &RowSpec,
    parent: &SettingPath,
    segment: PathSegment,
    draft: &Draft,
) -> RowDisplay {
    let mut path = parent.0.clone();
    path.push(segment);
    path.extend(spec.path.0.iter().skip(parent.0.len() + 1).cloned());
    let path = SettingPath(path);
    let current = current_value(draft, &path);
    let default_value = match &spec.default {
        DefaultShown::Value(value) => serde_json::to_string(value).ok(),
        DefaultShown::Follows(_) | DefaultShown::Missing => None,
    };
    RowDisplay {
        modified: controls::is_modified(draft, &path),
        can_reset: current.is_some(),
        restart: spec.meta.restart,
        control: spec.control.clone(),
        label: spec.label.clone(),
        description: spec.description.clone(),
        value: current
            .as_ref()
            .and_then(|value| serde_json::to_string(value).ok()),
        default_text: current
            .is_none()
            .then(|| crate::view::DEFAULT_TEXT.to_string()),
        default_value,
        follows_text: None,
        problem: None,
        current,
        path,
    }
}
