//! Tests of the reference rewriter registry.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use gpui::{App, TestAppContext};

use crate::rewriters::{ReferenceRewriter, add_reference_rewriter, rewrite_references};

#[derive(Default)]
struct Recording {
    calls: Mutex<Vec<(PathBuf, PathBuf, PathBuf)>>,
}

impl ReferenceRewriter for Recording {
    fn rewrite(&self, scope_dir: &Path, old: &Path, new: &Path, _cx: &mut App) {
        self.calls.lock().unwrap().push((
            scope_dir.to_path_buf(),
            old.to_path_buf(),
            new.to_path_buf(),
        ));
    }
}

#[gpui::test]
fn every_registered_rewriter_is_called_once(cx: &mut TestAppContext) {
    let first = Arc::new(Recording::default());
    let second = Arc::new(Recording::default());
    cx.update(|cx| {
        add_reference_rewriter(first.clone(), cx);
        add_reference_rewriter(second.clone(), cx);
        rewrite_references(
            Path::new("/scope"),
            Path::new("/scope/old.md"),
            Path::new("/scope/new.md"),
            cx,
        );
    });

    let expected = vec![(
        PathBuf::from("/scope"),
        PathBuf::from("/scope/old.md"),
        PathBuf::from("/scope/new.md"),
    )];
    assert_eq!(*first.calls.lock().unwrap(), expected);
    assert_eq!(*second.calls.lock().unwrap(), expected);
}
