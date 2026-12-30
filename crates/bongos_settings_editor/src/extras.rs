//! Rows other crates add to the settings editor next to the rows of the schema. The render
//! closures live in the [`ExtraRows`] global; the page model holds only anchors and indices, so it
//! stays plain data.

use std::rc::Rc;

use gpui::{AnyElement, App, BorrowAppContext as _, Global, SharedString, Window};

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

/// Draws the body of an extra row.
pub type RenderExtra = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;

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

/// Every registered extra row, in the order they were registered.
#[derive(Default)]
pub struct ExtraRows {
    rows: Vec<ExtraRow>,
}

impl Global for ExtraRows {}

impl ExtraRows {
    pub fn rows(&self) -> &[ExtraRow] {
        &self.rows
    }

    pub(crate) fn get(cx: &App, index: usize) -> Option<ExtraRow> {
        cx.try_global::<ExtraRows>()
            .and_then(|extras| extras.rows.get(index).cloned())
    }

    /// The placement data of every row, without the render closures.
    pub(crate) fn infos(cx: &App) -> Vec<ExtraInfo> {
        cx.try_global::<ExtraRows>()
            .map(|extras| {
                extras
                    .rows
                    .iter()
                    .map(|row| ExtraInfo {
                        anchor: row.anchor,
                        placement: row.placement.clone(),
                        label: row.label.to_string(),
                    })
                    .collect()
            })
            .unwrap_or_default()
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
    cx.update_default_global::<ExtraRows, _>(|extras, _| extras.rows.push(row));
}
