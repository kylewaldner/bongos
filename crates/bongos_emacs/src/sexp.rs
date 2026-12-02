//! Expression commands: forward-sexp, backward-sexp. The scan itself lives in
//! `bongos_emacs_model::sexp`; this module reads the string and comment regions from the
//! buffer's language and hands the model a bounded window.

use std::cell::Cell;
use std::ops::Range;

use bongos_emacs_model::sentence::RegionKind;
use bongos_emacs_model::sexp::{self, SexpError};
use bongos_emacs_model::{Caret, Plan};
use editor::Editor;
use gpui::{Action as _, App, Entity, Window};
use multi_buffer::{MultiBufferOffset, MultiBufferSnapshot};

use crate::actions::{BackwardSexp, ForwardSexp};
use crate::apply::{self, Command};
use crate::sentence::{collect_regions, window_around};

/// The text around an offset with its string and comment regions, local to the text.
pub(crate) struct SexpScan {
    start: usize,
    text: String,
    strings: Vec<Range<usize>>,
    comments: Vec<Range<usize>>,
}

impl SexpScan {
    pub(crate) fn new(snapshot: &MultiBufferSnapshot, offset: usize) -> Self {
        let window = window_around(snapshot, offset);
        let text: String = snapshot
            .text_for_range(MultiBufferOffset(window.start)..MultiBufferOffset(window.end))
            .collect();
        let mut strings = Vec::new();
        let mut comments = Vec::new();
        for (range, kind) in collect_regions(snapshot, window.clone(), &text) {
            match kind {
                RegionKind::String => strings.push(range),
                RegionKind::Comment => comments.push(range),
            }
        }
        Self {
            start: window.start,
            text,
            strings,
            comments,
        }
    }

    fn local(&self, offset: usize) -> usize {
        offset.saturating_sub(self.start).min(self.text.len())
    }

    fn forward(&self, offset: usize) -> Result<usize, SexpError> {
        sexp::forward_sexp(
            &self.text,
            &self.strings,
            &self.comments,
            self.local(offset),
        )
        .map(|at| at + self.start)
    }

    fn backward(&self, offset: usize) -> Result<usize, SexpError> {
        sexp::backward_sexp(
            &self.text,
            &self.strings,
            &self.comments,
            self.local(offset),
        )
        .map(|at| at + self.start)
    }

    /// The span of the expression after `offset`.
    pub(crate) fn range(&self, offset: usize) -> Option<Range<usize>> {
        sexp::sexp_range(
            &self.text,
            &self.strings,
            &self.comments,
            self.local(offset),
        )
        .map(|range| range.start + self.start..range.end + self.start)
    }
}

/// `count` expressions from `offset`; negative counts go the other way. Stops with the error of
/// the first step that fails.
fn target(
    snapshot: &MultiBufferSnapshot,
    offset: usize,
    count: Option<i32>,
    backward: bool,
) -> Result<usize, SexpError> {
    let n = count.unwrap_or(1);
    let n = if backward { n.saturating_neg() } else { n };
    let mut pos = offset;
    for _ in 0..n.unsigned_abs() {
        let scan = SexpScan::new(snapshot, pos);
        pos = if n >= 0 {
            scan.forward(pos)?
        } else {
            scan.backward(pos)?
        };
    }
    Ok(pos)
}

fn move_by_sexp(
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
    name: &'static str,
    count: Option<i32>,
    select: bool,
    backward: bool,
) {
    let failed = Cell::new(false);
    apply::run(editor, window, cx, Command::motion(name), |text, carets| {
        let mut moved: Vec<Caret> = carets
            .iter()
            .map(|caret| {
                let head = match target(text.snapshot(), caret.head, count, backward) {
                    Ok(head) => head,
                    Err(_) => {
                        failed.set(true);
                        caret.head
                    }
                };
                Caret::new(head, if select { caret.tail } else { head })
            })
            .collect();
        moved.sort_by_key(|c| (c.head, c.tail));
        moved.dedup();
        Plan {
            carets: moved,
            ..Plan::default()
        }
    });
    if failed.get() {
        bongos_minibuffer::message(window, cx, SexpError.to_string());
    }
}

pub(crate) fn forward_sexp(
    action: &ForwardSexp,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    move_by_sexp(
        editor,
        window,
        cx,
        action.name(),
        action.count,
        action.select,
        false,
    );
}

pub(crate) fn backward_sexp(
    action: &BackwardSexp,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    move_by_sexp(
        editor,
        window,
        cx,
        action.name(),
        action.count,
        action.select,
        true,
    );
}
