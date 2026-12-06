//! Reference rewriters: parties that keep references to a note correct when the note moves.
//! None is registered by default.

use std::path::Path;
use std::sync::Arc;

use gpui::{App, Global};

/// Updates whatever it owns that refers to the note at `old` once the note lives at `new`.
pub trait ReferenceRewriter: 'static {
    fn rewrite(&self, scope_dir: &Path, old: &Path, new: &Path, cx: &mut App);
}

#[derive(Default)]
struct ReferenceRewriters(Vec<Arc<dyn ReferenceRewriter>>);

impl Global for ReferenceRewriters {}

/// Registers a rewriter; rewriters run in registration order.
pub fn add_reference_rewriter(rewriter: Arc<dyn ReferenceRewriter>, cx: &mut App) {
    cx.default_global::<ReferenceRewriters>().0.push(rewriter);
}

/// Calls every registered rewriter once. The list is copied first, so a rewriter may register
/// another one without touching the run in progress.
pub fn rewrite_references(scope_dir: &Path, old: &Path, new: &Path, cx: &mut App) {
    let rewriters = cx
        .try_global::<ReferenceRewriters>()
        .map(|global| global.0.clone())
        .unwrap_or_default();
    for rewriter in rewriters {
        rewriter.rewrite(scope_dir, old, new, cx);
    }
}
