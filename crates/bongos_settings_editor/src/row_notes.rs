//! Notes under rows and cards. Another crate registers a note for a path (a row's setting path,
//! or a list card's, as `work.repositories.#0`) and the editor shows it under the matching row or
//! card, in the error color, until the note is replaced or cleared. An info note is the same for
//! a plain fact (not a problem), shown in the muted color.

use std::collections::BTreeMap;

use gpui::{App, BorrowAppContext as _, Global};

/// The notes by path text.
#[derive(Default)]
pub struct RowNotes {
    notes: BTreeMap<String, String>,
    infos: BTreeMap<String, String>,
}

impl Global for RowNotes {}

impl RowNotes {
    /// The note under `path`, when there is one.
    pub fn get(path: &str, cx: &App) -> Option<String> {
        cx.try_global::<Self>()
            .and_then(|notes| notes.notes.get(path).cloned())
    }

    /// The info note under `path`, when there is one.
    pub fn info(path: &str, cx: &App) -> Option<String> {
        cx.try_global::<Self>()
            .and_then(|notes| notes.infos.get(path).cloned())
    }

    /// Replaces every info note whose path starts with `prefix` by `notes`. Editors redraw only
    /// on a change.
    pub fn replace_info_under(
        prefix: &str,
        notes: impl IntoIterator<Item = (String, String)>,
        cx: &mut App,
    ) {
        let wanted: BTreeMap<String, String> = notes.into_iter().collect();
        let unchanged = cx.try_global::<Self>().is_some_and(|this| {
            let current: BTreeMap<&String, &String> = this
                .infos
                .iter()
                .filter(|(path, _)| path.starts_with(prefix))
                .collect();
            current.len() == wanted.len()
                && current
                    .iter()
                    .all(|(path, note)| wanted.get(*path) == Some(*note))
        });
        if unchanged || (wanted.is_empty() && cx.try_global::<Self>().is_none()) {
            return;
        }
        cx.update_default_global::<Self, _>(|this, _| {
            this.infos.retain(|path, _| !path.starts_with(prefix));
            this.infos.extend(wanted);
        });
    }

    /// Sets the note under `path`, or clears it with `None`. Editors redraw only on a change.
    pub fn set(path: &str, note: Option<String>, cx: &mut App) {
        if Self::get(path, cx) == note {
            return;
        }
        cx.update_default_global::<Self, _>(|this, _| match note {
            Some(note) => {
                this.notes.insert(path.to_string(), note);
            }
            None => {
                this.notes.remove(path);
            }
        });
    }

    /// Replaces every note whose path starts with `prefix` by `notes`. Editors redraw only on a
    /// change.
    pub fn replace_under(
        prefix: &str,
        notes: impl IntoIterator<Item = (String, String)>,
        cx: &mut App,
    ) {
        let wanted: BTreeMap<String, String> = notes.into_iter().collect();
        let current: BTreeMap<&String, &String> = cx
            .try_global::<Self>()
            .map(|this| {
                this.notes
                    .iter()
                    .filter(|(path, _)| path.starts_with(prefix))
                    .collect()
            })
            .unwrap_or_default();
        if current.len() == wanted.len()
            && current
                .iter()
                .all(|(path, note)| wanted.get(*path) == Some(*note))
        {
            return;
        }
        cx.update_default_global::<Self, _>(|this, _| {
            this.notes.retain(|path, _| !path.starts_with(prefix));
            this.notes.extend(wanted);
        });
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;

    use super::RowNotes;

    #[gpui::test]
    fn notes_are_set_replaced_and_cleared_by_path(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert_eq!(RowNotes::get("a.#0", cx), None);
            RowNotes::replace_under("a.", [("a.#0".to_string(), "one".to_string())], cx);
            RowNotes::set("b", Some("other".into()), cx);
            assert_eq!(RowNotes::get("a.#0", cx).as_deref(), Some("one"));
            RowNotes::replace_under("a.", [("a.#1".to_string(), "two".to_string())], cx);
            assert_eq!(RowNotes::get("a.#0", cx), None);
            assert_eq!(RowNotes::get("a.#1", cx).as_deref(), Some("two"));
            assert_eq!(RowNotes::get("b", cx).as_deref(), Some("other"));
            RowNotes::replace_under("a.", [], cx);
            RowNotes::set("b", None, cx);
            assert_eq!(RowNotes::get("a.#1", cx), None);
            assert_eq!(RowNotes::get("b", cx), None);
        });
    }
}
