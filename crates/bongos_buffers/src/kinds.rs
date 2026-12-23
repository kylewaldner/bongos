//! The kinds of buffers as entries of the live buffer registry: files, scratch buffers and every other pane item.

pub mod file;
pub mod item;
pub mod scratch;

use bongos_buffers_model::BufferId;
use gpui::{App, Entity};
use language::Buffer;

/// The registry entry of the file or scratch buffer that holds `buffer`. Reads no workspace, pane
/// or editor, so it may be called while one of them is being updated.
pub fn registry_id_of(buffer: &Entity<Buffer>, cx: &App) -> Option<BufferId> {
    file::id_of(buffer, cx).or_else(|| scratch::id_of(buffer, cx))
}
