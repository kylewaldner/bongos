//! Broken note references in the editor. A buffer of a task's `prompts.txt` or of a note (a file
//! under the `notes/` of a task or project) is scanned for `notes/...` and absolute note paths;
//! each one that does not resolve (see [`bongos_notes_model::resolve`]) is drawn in the error
//! color. This only marks: nothing is rewritten here.
//!
//! The scan runs when the editor opens, 300 ms after the last edit ([`IDLE`]) and whenever the
//! [`NoteCounts`] change (a note appeared or went away). A buffer outside every scope is never
//! scanned, and nothing is scanned or drawn while `notes.enabled` is false.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::time::Duration;

use bongos_notes_model::{Resolution, resolve};
use bongos_work_model::layout::{NOTES_DIR, prompts_file};
use bongos_work_model::store::WorkTree;
use editor::{Editor, EditorEvent, HighlightKey, NavigationOverlayKey};
use gpui::{App, AppContext as _, Context, HighlightStyle, Subscription, Task, WeakEntity};
use multi_buffer::{Anchor, MultiBufferOffset};
use project::File as ProjectFile;
use settings::{Settings as _, SettingsStore};
use theme::ActiveTheme as _;

use crate::{NoteCounts, NotesSettings};

/// How long after the last edit the references are checked again.
pub const IDLE: Duration = Duration::from_millis(300);

/// The highlight key of the broken references.
struct BrokenReferences;

pub(crate) fn key() -> HighlightKey {
    HighlightKey::NavigationOverlay(NavigationOverlayKey::unique::<BrokenReferences>())
}

/// How many scans ran in this app, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct Scans(pub usize);

#[cfg(test)]
impl gpui::Global for Scans {}

/// The byte ranges of the note references in `text`: a word that starts with `notes/`, or an
/// absolute path that has a `notes/` folder in it. Quotes, brackets and commas end a reference,
/// and so do trailing sentence marks.
pub(crate) fn find_references(text: &str) -> Vec<Range<usize>> {
    let is_break = |c: char| c.is_whitespace() || "\"'`()[]{}<>,;".contains(c);
    let mut found = Vec::new();
    let mut start = None;
    let finish = |start: usize, end: usize, found: &mut Vec<Range<usize>>| {
        let word = text[start..end].trim_end_matches(['.', ':', '!', '?']);
        let is_reference = (word.starts_with("notes/") && word.len() > "notes/".len())
            || (word.starts_with('/')
                && word
                    .find("/notes/")
                    .is_some_and(|at| at + "/notes/".len() < word.len()));
        if is_reference {
            found.push(start..start + word.len());
        }
    };
    for (index, c) in text.char_indices() {
        match (is_break(c), start) {
            (true, Some(begun)) => {
                finish(begun, index, &mut found);
                start = None;
            }
            (false, None) => start = Some(index),
            _ => {}
        }
    }
    if let Some(begun) = start {
        finish(begun, text.len(), &mut found);
    }
    found
}

/// The task directory and the project directory a reference in the file `path` resolves against,
/// when `path` is the `prompts.txt` or a note of a task in `tree`.
fn dirs_of(path: &Path, tree: &WorkTree) -> Option<(PathBuf, PathBuf)> {
    let task = tree.tasks().into_iter().find(|task| {
        path == prompts_file(&task.dir) || path.starts_with(task.dir.join(NOTES_DIR))
    })?;
    let id = task.id().unwrap_or_default();
    let project_dir = tree
        .projects
        .iter()
        .find(|project| {
            project.task.dir == task.dir
                || project
                    .task
                    .id()
                    .is_some_and(|top| tree.is_ancestor(top, id))
        })
        .map_or_else(|| task.dir.clone(), |project| project.task.dir.clone());
    Some((task.dir.clone(), project_dir))
}

/// What the next check of an editor found out.
struct Plan {
    text: String,
    references: Vec<Range<usize>>,
    anchors: Vec<Range<Anchor>>,
    task_dir: PathBuf,
    project_dir: PathBuf,
}

fn plan(editor: &mut Editor, cx: &mut Context<Editor>) -> Option<Plan> {
    let tree = NoteCounts::global(cx)
        .and_then(|counts| counts.read(cx).tree().cloned())
        .filter(|_| NotesSettings::get_global(cx).enabled);
    let path = editor.buffer().read(cx).as_singleton().and_then(|buffer| {
        let file = ProjectFile::from_dyn(buffer.read(cx).file())?;
        Some(file.worktree.read(cx).absolutize(&file.path))
    });
    let scope = tree
        .as_deref()
        .zip(path)
        .and_then(|(tree, path)| dirs_of(&path, tree));
    let Some((task_dir, project_dir)) = scope else {
        editor.clear_highlights(key(), cx);
        return None;
    };
    #[cfg(test)]
    {
        cx.default_global::<Scans>().0 += 1;
    }
    let text = editor.text(cx);
    let references = find_references(&text);
    let snapshot = editor.buffer().read(cx).snapshot(cx);
    let anchors = references
        .iter()
        .map(|range| {
            snapshot.anchor_before(MultiBufferOffset(range.start))
                ..snapshot.anchor_after(MultiBufferOffset(range.end))
        })
        .collect();
    Some(Plan {
        text,
        references,
        anchors,
        task_dir,
        project_dir,
    })
}

/// The checking of one editor's references.
struct Marks {
    editor: WeakEntity<Editor>,
    was_enabled: bool,
    /// The wait before a check, or a check about to start.
    idle: Option<Task<()>>,
    /// The check running.
    check: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl Marks {
    fn new(editor: &gpui::Entity<Editor>, cx: &mut Context<Self>) -> Self {
        let mut subscriptions = vec![
            cx.subscribe(editor, |this, _, event: &EditorEvent, cx| {
                if matches!(event, EditorEvent::BufferEdited) {
                    this.after_edit(cx);
                }
            }),
            cx.observe_global::<SettingsStore>(|this, cx| {
                let enabled = NotesSettings::get_global(cx).enabled;
                if enabled != this.was_enabled {
                    this.was_enabled = enabled;
                    this.check_soon(cx);
                }
            }),
        ];
        if let Some(counts) = NoteCounts::global(cx) {
            subscriptions.push(cx.observe(&counts, |this, _, cx| this.check_soon(cx)));
        }
        Self {
            editor: editor.downgrade(),
            was_enabled: NotesSettings::get_global(cx).enabled,
            idle: None,
            check: None,
            _subscriptions: subscriptions,
        }
    }

    /// Checks once the executor is free, replacing a check or wait that has not started.
    fn check_soon(&mut self, cx: &mut Context<Self>) {
        self.idle = Some(cx.spawn(async move |this, cx| {
            this.update(cx, |this, cx| this.recheck(cx)).ok();
        }));
    }

    /// Checks after [`IDLE`] without another edit.
    fn after_edit(&mut self, cx: &mut Context<Self>) {
        self.idle = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(IDLE).await;
            this.update(cx, |this, cx| this.recheck(cx)).ok();
        }));
    }

    fn recheck(&mut self, cx: &mut Context<Self>) {
        self.check = None;
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        let Some(plan) = editor.update(cx, plan) else {
            return;
        };
        self.check = Some(cx.spawn(async move |this, cx| {
            let Plan {
                text,
                references,
                anchors,
                task_dir,
                project_dir,
            } = plan;
            let broken = cx
                .background_spawn(async move {
                    references
                        .iter()
                        .map(|range| {
                            matches!(
                                resolve(&text[range.clone()], &task_dir, &project_dir),
                                Resolution::Broken
                            )
                        })
                        .collect::<Vec<bool>>()
                })
                .await;
            let ranges: Vec<Range<Anchor>> = anchors
                .into_iter()
                .zip(broken)
                .filter_map(|(range, broken)| broken.then_some(range))
                .collect();
            this.update(cx, |this, cx| this.apply(ranges, cx)).ok();
        }));
    }

    fn apply(&mut self, ranges: Vec<Range<Anchor>>, cx: &mut Context<Self>) {
        let Some(editor) = self.editor.upgrade() else {
            return;
        };
        editor.update(cx, |editor, cx| {
            if ranges.is_empty() {
                editor.clear_highlights(key(), cx);
                return;
            }
            let style = HighlightStyle {
                color: Some(cx.theme().status().error),
                ..HighlightStyle::default()
            };
            editor.highlight_text_key(key(), ranges, style, false, cx);
        });
    }
}

/// Marks broken references in every editor that opens, from here on.
pub fn init(cx: &mut App) {
    cx.observe_new::<Editor>(|editor, _window, cx| {
        if editor.buffer().read(cx).as_singleton().is_none() {
            return;
        }
        let handle = cx.entity();
        let marks = cx.new(|cx| Marks::new(&handle, cx));
        marks.update(cx, |marks, cx| marks.check_soon(cx));
        cx.on_release(move |_, _| drop(marks)).detach();
    })
    .detach();
}
