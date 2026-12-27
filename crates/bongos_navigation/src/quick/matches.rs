//! The shared pieces of quick project search that read and open the matches: the seed, the open
//! buffers, the directories, the preview of a match and the jump to one.

use std::ops::Range;

use bongos_emacs::mark;
use bongos_minibuffer::Candidate;
use editor::{Editor, SelectionEffects, scroll::Autoscroll};
use gpui::{App, Entity, WeakEntity, Window};
use language::{Buffer, Point};
use project::ProjectPath;
use settings::SeedQuerySetting;
use text::{Anchor, ToPoint as _};
use workspace::{Pane, Workspace, searchable::SearchableItem as _};

use crate::preview::PreviewTarget;
use crate::target::{self, PaneChoice};

/// The match `range` of `buffer`, previewed in the pane a confirm would open it in.
pub(crate) fn match_preview_target(
    workspace: &Entity<Workspace>,
    buffer: &Entity<Buffer>,
    range: &Range<Anchor>,
    cx: &App,
) -> Option<PreviewTarget> {
    let path = project_path(buffer, cx)?;
    let pane = target::resolve(workspace.read(cx), &PaneChoice::Default, cx).preview_pane;
    Some(PreviewTarget::Path {
        path,
        row: None,
        ranges: vec![point_range(buffer, range, cx)],
        pane,
    })
}

/// Opens the match `range` of `buffer` in `pane`, or in the default pane when `None`, selected.
/// The mark of `origin` and its place on the goto stack are pushed first.
pub(crate) fn open_match(
    origin: Option<&WeakEntity<Editor>>,
    workspace: &Entity<Workspace>,
    buffer: &Entity<Buffer>,
    range: &Range<Anchor>,
    pane: Option<Entity<Pane>>,
    window: &mut Window,
    cx: &mut App,
) {
    if let Some(origin) = origin.and_then(WeakEntity::upgrade) {
        mark::push_mark(&origin, None, false, window, cx);
        origin.update(cx, |origin, cx| origin.push_goto_origin_at_cursor(cx));
    }
    let selection = point_range(buffer, range, cx);
    workspace.update(cx, |workspace, cx| {
        let pane = pane.unwrap_or_else(|| {
            let resolved = target::resolve(workspace, &PaneChoice::Default, cx);
            target::realize(workspace, resolved, window, cx)
        });
        // The origin's push is the one entry of this jump.
        pane.update(cx, |pane, _| pane.disable_history());
        let editor = workspace.open_project_item::<Editor>(
            pane.clone(),
            buffer.clone(),
            true,
            true,
            false,
            false,
            window,
            cx,
        );
        editor.update(cx, |editor, cx| {
            editor.change_selections(
                SelectionEffects::scroll(Autoscroll::center()),
                window,
                cx,
                |selections| selections.select_ranges([selection]),
            );
        });
        pane.update(cx, |pane, _| pane.enable_history());
    });
}

fn project_path(buffer: &Entity<Buffer>, cx: &App) -> Option<ProjectPath> {
    let file = buffer.read(cx).file()?;
    Some(ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    })
}

fn point_range(buffer: &Entity<Buffer>, range: &Range<Anchor>, cx: &App) -> Range<Point> {
    let snapshot = buffer.read(cx).snapshot();
    range.start.to_point(&snapshot)..range.end.to_point(&snapshot)
}

/// The buffers of every editor open in the panes.
pub fn open_buffers(workspace: &Workspace, cx: &App) -> Vec<Entity<Buffer>> {
    let mut buffers: Vec<Entity<Buffer>> = Vec::new();
    for editor in workspace.items_of_type::<Editor>(cx) {
        for buffer in editor.read(cx).buffer().read(cx).all_buffers() {
            if !buffers.contains(&buffer) {
                buffers.push(buffer);
            }
        }
    }
    buffers
}

/// What the picker starts with: the active editor's region, else the word at its cursor, else
/// nothing.
pub(crate) fn seed(editor: Option<&Entity<Editor>>, window: &mut Window, cx: &mut App) -> String {
    editor.map_or_else(String::new, |editor| {
        editor.update(cx, |editor, cx| {
            editor.query_suggestion(Some(SeedQuerySetting::Always), window, cx)
        })
    })
}

/// The directories of the visible worktrees, as the scope names them.
pub fn directories(workspace: &Workspace, cx: &App) -> Vec<Candidate> {
    let several = workspace.visible_worktrees(cx).nth(1).is_some();
    let mut dirs: Vec<String> = Vec::new();
    for worktree in workspace.visible_worktrees(cx) {
        let worktree = worktree.read(cx);
        let root = worktree.root_name_str().to_string();
        for entry in worktree.snapshot().entries(false, 0) {
            let path = entry.path.as_unix_str();
            if !entry.is_dir() || path.is_empty() {
                continue;
            }
            dirs.push(if several {
                format!("{root}/{path}")
            } else {
                path.to_string()
            });
        }
    }
    dirs.sort();
    dirs.into_iter()
        .map(|dir| Candidate::new(dir.clone(), dir))
        .collect()
}
