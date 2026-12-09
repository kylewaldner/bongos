//! Moving through the diff by hunk and by file (`n`, `p`, `N`, `P`) and marking the file at the
//! cursor viewed (`v`).
//!
//! The position math is pure ([`first_hunk_after`], [`last_hunk_before`], [`step_index`],
//! [`file_target`]) and tested without a window. A move that crosses into a file that is not loaded
//! loads it first (even when the all-files diff collapsed it), so the walk is a task of the tab; a
//! move that cannot go the whole way stops at the end and says so in a toast.

use bongos_review_model::PrFile;
use futures::StreamExt as _;
use gpui::{AsyncWindowContext, Context, WeakEntity, Window};

use crate::actions::show_toast;
use crate::surface::{HunkSummary, RevealTarget, Side};
use crate::view::ReviewView;

/// What `n` says at the last hunk of the last file.
pub const LAST_HUNK: &str = "Last hunk";
/// What `p` says at the first hunk of the first file.
pub const FIRST_HUNK: &str = "First hunk";
/// What `N` says on the last file.
pub const LAST_FILE: &str = "Last file";
/// What `P` says on the first file.
pub const FIRST_FILE: &str = "First file";

/// The first hunk that starts below the 1-based `line` of the head: the one `n` goes to from there.
/// A cursor inside a hunk goes to the hunk after it.
pub fn first_hunk_after(hunks: &[HunkSummary], line: u32) -> Option<usize> {
    hunks.iter().position(|hunk| hunk.new_range.start > line)
}

/// The last hunk that ends above `line`: the one `p` goes to from there. A cursor inside a hunk
/// goes to the hunk before it.
pub fn last_hunk_before(hunks: &[HunkSummary], line: u32) -> Option<usize> {
    hunks
        .iter()
        .rposition(|hunk| hunk.new_range.end.max(hunk.new_range.start + 1) <= line)
}

/// The hunk one step from `at` among `len` hunks, or `None` at the end.
pub fn step_index(len: usize, at: usize, forward: bool) -> Option<usize> {
    if forward {
        (at + 1 < len).then_some(at + 1)
    } else {
        at.checked_sub(1)
    }
}

/// The file `count` files from `current` among `len` files, and whether the end stopped the move
/// short. `len` is at least 1.
pub fn file_target(current: usize, count: usize, len: usize, forward: bool) -> (usize, bool) {
    let last = len.saturating_sub(1);
    if forward {
        let wanted = current.saturating_add(count);
        (wanted.min(last), wanted > last)
    } else {
        (current.saturating_sub(count), count > current)
    }
}

/// Where a move starts.
struct Start {
    files: Vec<PrFile>,
    /// The file of the cursor, else of the selected row of the list.
    index: Option<usize>,
    /// The 1-based line of the head under the cursor.
    line: Option<u32>,
    /// Whether the file of the cursor shows only a placeholder, so the line means nothing.
    placeholder: bool,
}

/// Waits until the hunks of `file` are known (loading it when needed) and gives them. `None` when
/// the tab or its diff is gone.
async fn settle(
    this: &WeakEntity<ReviewView>,
    file: &PrFile,
    cx: &mut AsyncWindowContext,
) -> Option<Vec<HunkSummary>> {
    let diff = this
        .update_in(cx, |this, window, cx| {
            let diff = this.diff().cloned()?;
            let file = file.clone();
            diff.update(cx, |diff, cx| diff.request_file(file, window, cx));
            Some(diff)
        })
        .ok()??;
    let (sender, mut woken) = futures::channel::mpsc::unbounded::<()>();
    let _subscription = cx
        .update(|_, cx| {
            cx.observe(&diff, move |_, _| {
                sender.unbounded_send(()).ok();
            })
        })
        .ok()?;
    loop {
        let (settled, hunks) = diff.read_with(cx, |diff, _| {
            (diff.is_settled(&file.path), diff.hunks(&file.path))
        });
        if settled {
            return Some(hunks);
        }
        woken.next().await?;
    }
}

/// Shows `message` as a toast of the tab's workspace.
fn say(this: &WeakEntity<ReviewView>, message: &str, cx: &mut AsyncWindowContext) {
    let workspace = this
        .read_with(cx, |this, cx| {
            this.diff().map(|diff| diff.read(cx).workspace.clone())
        })
        .ok()
        .flatten();
    if let Some(workspace) = workspace {
        let message = message.to_string();
        workspace
            .update(cx, |workspace, cx| show_toast(workspace, message, cx))
            .ok();
    }
}

impl ReviewView {
    fn nav_start(&self, cx: &mut Context<Self>) -> Start {
        let files = self.pr_files(cx);
        let cursor = self.diff().and_then(|diff| diff.read(cx).cursor(cx));
        let place = |path: &str| files.iter().position(|file| file.path == path);
        let by_cursor = cursor
            .as_ref()
            .and_then(|(path, _)| place(path).map(|index| (index, path.clone())));
        let (index, placeholder) = match by_cursor {
            Some((index, path)) => {
                let empty = self
                    .diff()
                    .is_some_and(|diff| diff.read(cx).hunks(&path).is_empty());
                (Some(index), empty)
            }
            None => {
                let selected = self.file_list().read(cx).selected().map(str::to_string);
                let selected = selected.and_then(|key| {
                    let path = key.strip_prefix("f:")?;
                    place(path)
                });
                (selected, true)
            }
        };
        Start {
            files,
            index,
            line: cursor.map(|(_, point)| point.row + 1),
            placeholder,
        }
    }

    /// Selects the file of `path` in the list and puts the cursor on its hunk `hunk` (the top of
    /// the file without one), loading the file when needed.
    fn show_place(
        &mut self,
        path: &str,
        hunk: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = RevealTarget {
            file: path.to_string(),
            line: None,
            side: Side::Right,
            hunk,
        };
        self.show_target(target, window, cx);
    }

    /// Selects the file of `target` in the list and reveals `target` in the diff.
    pub(crate) fn show_target(
        &mut self,
        target: RevealTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.current_thread = None;
        self.file_list().clone().update(cx, |files, cx| {
            files.select(&format!("f:{}", target.file), cx)
        });
        if let Err(error) = self.reveal(target, window, cx) {
            log::warn!("could not show the hunk: {error}");
        }
        cx.notify();
    }

    /// `review: next hunk` (`delta` above 0) and `review: previous hunk` (below 0): moves
    /// `delta.abs()` hunks from the cursor, across files. Past the last file the cursor stops at the
    /// last hunk and a message says so. Moving into another file loads it first.
    pub fn step_hunk(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.node_chip.is_some() {
            self.step_chip(delta, window, cx);
            return;
        }
        let forward = delta >= 0;
        let count = delta.unsigned_abs().max(1);
        self.nav = cx.spawn_in(window, async move |this, cx| {
            let Ok(start) = this.update(cx, |this, cx| this.nav_start(cx)) else {
                return;
            };
            let files = start.files;
            if files.is_empty() {
                return;
            }
            let mut file = start
                .index
                .unwrap_or(if forward { 0 } else { files.len() - 1 });
            let Some(mut hunks) = settle(&this, &files[file], cx).await else {
                return;
            };
            let mut line = match (start.line, start.placeholder) {
                (Some(line), false) => line,
                _ if forward => 0,
                _ => u32::MAX,
            };
            let mut at: Option<usize> = None;
            let mut landing: Option<(usize, usize)> = None;
            let mut remaining = count;
            let mut clamped = false;
            while remaining > 0 {
                let next = match at {
                    Some(at) => step_index(hunks.len(), at, forward),
                    None if forward => first_hunk_after(&hunks, line),
                    None => last_hunk_before(&hunks, line),
                };
                if let Some(index) = next {
                    at = Some(index);
                    landing = Some((file, index));
                    remaining -= 1;
                    continue;
                }
                // Past the end of this file: the first (last) hunk of the next (previous) file
                // that has one.
                let mut found = false;
                loop {
                    let neighbor = if forward {
                        Some(file + 1).filter(|next| *next < files.len())
                    } else {
                        file.checked_sub(1)
                    };
                    let Some(neighbor) = neighbor else { break };
                    file = neighbor;
                    let Some(shown) = settle(&this, &files[file], cx).await else {
                        return;
                    };
                    hunks = shown;
                    line = if forward { 0 } else { u32::MAX };
                    at = None;
                    if !hunks.is_empty() {
                        let index = if forward { 0 } else { hunks.len() - 1 };
                        at = Some(index);
                        landing = Some((file, index));
                        remaining -= 1;
                        found = true;
                        break;
                    }
                }
                if !found {
                    clamped = true;
                    break;
                }
            }
            if let Some((file, index)) = landing {
                let path = files[file].path.clone();
                this.update_in(cx, |this, window, cx| {
                    this.show_place(&path, Some(index), window, cx)
                })
                .ok();
            }
            if clamped {
                say(&this, if forward { LAST_HUNK } else { FIRST_HUNK }, cx);
            }
        });
    }

    /// `n` and `p` while a node chip is set: moves `delta.abs()` hunks of the node, stopping at its
    /// first or last and saying so.
    fn step_chip(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chip) = self.node_chip.as_ref() else {
            return;
        };
        let len = chip.hunks.len() as isize;
        if len == 0 {
            return;
        }
        let wanted = self.chip_at as isize + delta;
        let index = wanted.clamp(0, len - 1);
        let clamped = wanted != index;
        let target = chip.hunks[index as usize].clone();
        self.chip_at = index as usize;
        let forward = delta >= 0;
        self.nav = cx.spawn_in(window, async move |this, cx| {
            this.update_in(cx, |this, window, cx| this.show_target(target, window, cx))
                .ok();
            if clamped {
                say(&this, if forward { LAST_HUNK } else { FIRST_HUNK }, cx);
            }
        });
    }

    /// `review: next file` and `review: previous file`: moves `delta.abs()` files from the file of
    /// the cursor and puts the cursor on its first hunk, loading it. At the end it stays and says
    /// so.
    pub fn step_file(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let forward = delta >= 0;
        let count = delta.unsigned_abs().max(1);
        self.nav = cx.spawn_in(window, async move |this, cx| {
            let Ok(start) = this.update(cx, |this, cx| this.nav_start(cx)) else {
                return;
            };
            let files = start.files;
            if files.is_empty() {
                return;
            }
            let (target, clamped) = match start.index {
                Some(current) => file_target(current, count, files.len(), forward),
                None => (if forward { 0 } else { files.len() - 1 }, false),
            };
            let message = if forward { LAST_FILE } else { FIRST_FILE };
            if start.index == Some(target) {
                say(&this, message, cx);
                return;
            }
            let Some(hunks) = settle(&this, &files[target], cx).await else {
                return;
            };
            let path = files[target].path.clone();
            let hunk = (!hunks.is_empty()).then_some(0);
            this.update_in(cx, |this, window, cx| {
                this.show_place(&path, hunk, window, cx)
            })
            .ok();
            if clamped {
                say(&this, message, cx);
            }
        });
    }

    /// `review: toggle viewed`: flips the viewed mark of the file at the cursor (else the selected
    /// row of the list), the same mark the list's checkbox flips.
    pub fn toggle_viewed_at_point(&mut self, cx: &mut Context<Self>) {
        let start = self.nav_start(cx);
        let Some(file) = start.index.map(|index| start.files[index].clone()) else {
            return;
        };
        self.file_list()
            .clone()
            .update(cx, |files, cx| files.toggle_viewed(&file.path, cx));
        cx.notify();
    }
}
