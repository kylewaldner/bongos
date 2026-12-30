//! Rows other crates add to the settings editor next to the rows of the schema. The render
//! closures live in the [`ExtraRows`] global; the page model holds only anchors and indices, so it
//! stays plain data.

use std::rc::Rc;

use gpui::{AnyElement, App, BorrowAppContext as _, Context, Global, SharedString, Window};

use crate::SettingsEditorView;

/// Where an extra row is drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Right after the row of the setting whose path text (keys joined with `.`) is this, in the
    /// section that holds that setting.
    AfterRow(&'static str),
    /// In a section with this title, appended after every section of the schema. Rows with the
    /// same title share one section.
    Section(&'static str),
}

/// Draws the body of an extra row, in the context of the editor that shows it.
pub type RenderExtra = Rc<dyn Fn(&mut Window, &mut Context<SettingsEditorView>) -> AnyElement>;

/// Rows worked out again on every read, for a list that changes while the editor is open. A
/// change to what it returns needs the open editors to redraw; their owner tells them.
pub type ExtraSource = Rc<dyn Fn(&App) -> Vec<ExtraRow>>;

/// One row added to the page. Extra rows never touch the staged file: they write through their
/// owner.
#[derive(Clone)]
pub struct ExtraRow {
    /// What a path given to [`crate::open_at_path`] is matched with to reach this row.
    pub anchor: &'static str,
    pub placement: Placement,
    pub label: SharedString,
    pub render: RenderExtra,
}

enum Extra {
    Row(ExtraRow),
    Source(ExtraSource),
}

/// Every registered extra row and source, in the order they were registered.
#[derive(Default)]
pub struct ExtraRows {
    extras: Vec<Extra>,
}

impl Global for ExtraRows {}

impl ExtraRows {
    /// Every row, with the rows of each source where it was registered.
    pub fn rows(&self, cx: &App) -> Vec<ExtraRow> {
        let mut rows = Vec::new();
        for extra in &self.extras {
            match extra {
                Extra::Row(row) => rows.push(row.clone()),
                Extra::Source(source) => rows.extend(source(cx)),
            }
        }
        rows
    }

    fn all(cx: &App) -> Vec<ExtraRow> {
        cx.try_global::<ExtraRows>()
            .map(|extras| extras.rows(cx))
            .unwrap_or_default()
    }

    pub(crate) fn get(cx: &App, index: usize) -> Option<ExtraRow> {
        Self::all(cx).into_iter().nth(index)
    }

    /// The placement data of every row, without the render closures.
    pub(crate) fn infos(cx: &App) -> Vec<ExtraInfo> {
        Self::all(cx)
            .into_iter()
            .map(|row| ExtraInfo {
                anchor: row.anchor,
                placement: row.placement,
                label: row.label.to_string(),
            })
            .collect()
    }
}

/// An extra row as the page model sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtraInfo {
    pub anchor: &'static str,
    pub placement: Placement,
    pub label: String,
}

/// Adds a row to the settings editor. Open editors redraw.
pub fn register_extra(row: ExtraRow, cx: &mut App) {
    cx.update_default_global::<ExtraRows, _>(|extras, _| extras.extras.push(Extra::Row(row)));
}

/// Adds rows that `source` works out each time the page is built. Open editors redraw.
pub fn register_extra_source(source: ExtraSource, cx: &mut App) {
    cx.update_default_global::<ExtraRows, _>(|extras, _| extras.extras.push(Extra::Source(source)));
}
