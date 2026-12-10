//! The note commands of the diagram tab, a child of [`super`] so they reach its state.
//!
//! `diagram: add note` (`n`) writes the note of the selected box in this order, so a failure at
//! any step leaves nothing half done: the note file first, atomically (a new one through
//! [`write_box_note`], which gives a human-only diagram's note its human-only manifest entry
//! before the file exists; an existing one by [`notes::append_heading`], which re-reads the note
//! right before the rename), and only then the box's `bongos.note` in the canvas, through the
//! store's typed edit. A failed note write shows an error and changes nothing; a failed canvas
//! write leaves the note, which its box still owns by its file name ([`notes::read_notes`]). A new
//! note needs the work store, to know whether the diagram is human-only; without one the command
//! shows an error and writes nothing.
//!
//! `diagram: show notes` (`N`) lists the notes of the diagram by box, with the notes whose box is
//! gone under "Unattached". The badge of a box and this list read the same [`DiagramNotes`].

use std::rc::Rc;
use std::sync::Arc;

use bongos_diagram_model::notes::{NoteHeader, new_note};
use bongos_review_model::Clock;
use bongos_work::WorkStore;
use bongos_work_model::commands::Context as WorkContext;
use editor::scroll::Autoscroll;
use editor::{Editor, SelectionEffects};
use gpui::{
    AppContext as _, ClickEvent, Context, Entity, FontWeight, MouseButton, Task, Window, div,
    prelude::*, px,
};
use text::Point as TextPoint;
use theme::ActiveTheme as _;
use workspace::{OpenOptions, Workspace};

use super::DiagramView;
use crate::actions;
use crate::notes::{self, DiagramNotes, Target, UNATTACHED_HEADING};
use crate::paint::Decoration;
use crate::store::artifacts::write_box_note;
use crate::store::disk::canvas_key;
use crate::store::edit::DiagramEdit;

/// Where the cursor was put in a note: the note, the byte offset and the row and column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteCursor {
    /// The note's path relative to the task's directory.
    pub path: String,
    pub offset: usize,
    pub row: u32,
    pub column: u32,
}

/// A note written: where it is and what it says now.
struct Written {
    key: String,
    text: String,
    cursor: usize,
}

/// What the background step of `diagram: add note` found.
enum Step {
    /// The box had a note: a dated heading is appended already.
    Appended(Written),
    /// The box has no note: this one is to be created.
    Create(String),
}

impl DiagramView {
    /// Reads the date for a note's heading from `clock` instead of the system's.
    pub fn set_clock(&mut self, clock: Arc<dyn Clock>) {
        self.clock = clock;
    }

    /// Writes a note's manifest entry through `work` instead of the global work store.
    pub fn set_work_store(&mut self, work: Option<Entity<WorkStore>>) {
        self.work = work;
    }

    /// The work store the tab writes manifest entries through: the one it was given, else the
    /// global one.
    pub(crate) fn work_store(&self, cx: &gpui::App) -> Option<Entity<WorkStore>> {
        self.work.clone().or_else(|| WorkStore::global(cx))
    }

    /// The notes of the diagram that exist, as last read.
    pub fn notes(&self) -> &DiagramNotes {
        &self.notes
    }

    /// Whether the side list of the notes shows.
    pub fn notes_open(&self) -> bool {
        self.notes_open
    }

    /// Where the cursor was put in the note `diagram: add note` wrote last.
    pub fn note_cursor(&self) -> Option<&NoteCursor> {
        self.note_cursor.as_ref()
    }

    /// Reads which notes exist and fills the badges. The newest read wins.
    pub(crate) fn read_notes(&mut self, cx: &mut Context<Self>) {
        let Some(diagram) = self.diagram.clone() else {
            self.notes = DiagramNotes::default();
            self.apply_note_counts();
            return;
        };
        let (dir, slug) = (self.task_dir.clone(), self.row.slug.clone());
        let read = cx.background_spawn(async move { notes::read_notes(&dir, &slug, &diagram) });
        self.notes_read = Some(cx.spawn(async move |this, cx| {
            let found = read.await;
            this.update(cx, |this, cx| {
                if this.notes != found {
                    this.notes = found;
                    this.apply_note_counts();
                    crate::freeform::outline_file::changed(this, cx);
                    cx.notify();
                }
                // A note's text can change while the list of notes stays the same.
                crate::freeform::sticky::notes_read(this, cx);
            })
            .ok();
        }));
    }

    /// Puts the note count of every box on its decoration: the badge.
    fn apply_note_counts(&mut self) {
        let counts = self.notes.counts();
        let decorations = Rc::make_mut(&mut self.decorations);
        for (id, decoration) in decorations.iter_mut() {
            decoration.notes = counts.get(id).copied().unwrap_or(0);
        }
        decorations.retain(|_, decoration| *decoration != Decoration::default());
        for (id, count) in counts {
            decorations.entry(id).or_default().notes = count;
        }
    }

    /// `N`: shows or hides the side list of the notes, read afresh when it opens.
    pub fn toggle_notes(&mut self, cx: &mut Context<Self>) {
        self.notes_open = !self.notes_open;
        if self.notes_open {
            self.read_notes(cx);
        }
        cx.notify();
    }

    fn note_failed(&mut self, message: String, cx: &mut Context<Self>) {
        self.error = Some(format!("Could not save the note: {message}"));
        cx.notify();
    }

    /// `n`: adds a note to the selected box, or a dated heading to the one it has, and puts the
    /// cursor there. The task is done when the note and the box's link to it are written or the
    /// failure is shown.
    pub fn add_note(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let write = self.write_note(true, window, cx);
        cx.spawn(async move |_, _| {
            write.await;
        })
    }

    /// `diagram: add note` on the selected box; the note opens in an editor when `open`. Resolves
    /// to the note's path relative to the task's directory once it and the box's link to it are
    /// written, `None` when the failure is shown instead.
    pub(crate) fn write_note(
        &mut self,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Option<String>> {
        if self.note_busy {
            return Task::ready(None);
        }
        let Some(id) = self.selected.clone() else {
            self.note_failed("select a box first".to_string(), cx);
            return Task::ready(None);
        };
        let node = self
            .diagram
            .as_deref()
            .and_then(|diagram| diagram.nodes.iter().find(|node| node.id == id))
            .cloned();
        let Some(node) = node else {
            self.note_failed(format!("the diagram has no box {id}"), cx);
            return Task::ready(None);
        };
        if !notes::valid_box_id(&id) {
            self.note_failed(format!("the box id {id} cannot name a note file"), cx);
            return Task::ready(None);
        }
        let (task_id, task_dir, slug) = (
            self.row.task_id.clone(),
            self.task_dir.clone(),
            self.row.slug.clone(),
        );
        let work = self.work.clone().or_else(|| WorkStore::global(cx));
        let ctx: WorkContext = actions::at_keyboard(window, cx);
        let clock = self.clock.clone();
        let text = new_note(
            &notes::box_title(&node),
            &NoteHeader::for_node(&canvas_key(&slug), &node),
        );
        self.note_busy = true;
        self.error = None;

        // The note that is there already is appended to off the main thread, in one go.
        let step: Task<Result<Step, String>> = cx.background_spawn({
            let (dir, slug) = (task_dir.clone(), slug.clone());
            async move {
                match notes::target_of(&dir, &slug, &node) {
                    Target::New(key) => Ok(Step::Create(key)),
                    Target::Existing(key) => {
                        let file = notes::note_file(&dir, &key)
                            .ok_or_else(|| format!("{key} is not a path in the task"))?;
                        let appended = notes::append_heading(&file, clock.as_ref(), &|| Ok(()))
                            .map_err(|error| format!("could not write {key}: {error}"))?;
                        Ok(Step::Appended(Written {
                            key,
                            text: appended.text,
                            cursor: appended.cursor,
                        }))
                    }
                }
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let written: Result<Written, String> = async {
                let key = match step.await? {
                    Step::Appended(written) => return Ok(written),
                    Step::Create(key) => key,
                };
                let cursor = text.len();
                // Without the work store whether the diagram is human-only cannot be checked, so
                // a new note is not written: it could end up shared with agents.
                let work = work.ok_or_else(|| {
                    format!("could not check whether the diagram is human-only for {key}")
                })?;
                let made = {
                    let (id, task_dir, slug, text) =
                        (id.clone(), task_dir.clone(), slug.clone(), text.clone());
                    let write = cx
                        .update(|_, cx| {
                            write_box_note(&work, ctx, &task_id, &task_dir, &slug, &id, text, cx)
                        })
                        .map_err(|error| error.to_string())?;
                    write.await.map_err(|error| error.to_string())?
                };
                // A note that was there when the write came is left as it is; read what it says.
                let file = notes::note_file(&task_dir, &made)
                    .ok_or_else(|| format!("{made} is not a path in the task"))?;
                let on_disk = cx
                    .background_executor()
                    .spawn(async move { std::fs::read_to_string(file) })
                    .await
                    .unwrap_or_else(|_| text.clone());
                let cursor = if on_disk == text {
                    cursor
                } else {
                    on_disk.len()
                };
                Ok(Written {
                    key: made,
                    text: on_disk,
                    cursor,
                })
            }
            .await;
            this.update_in(cx, |this, window, cx| {
                this.finish_note(&id, written, open, window, cx)
            })
            .ok()
            .flatten()
        })
    }

    /// The end of `diagram: add note`: shows the failure, or links the box to its note in the
    /// canvas, shows the badge and, when `open`, opens the note. The note's path when written.
    fn finish_note(
        &mut self,
        id: &str,
        written: Result<Written, String>,
        open: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        self.note_busy = false;
        let written = match written {
            Ok(written) => written,
            Err(message) => {
                self.note_failed(message, cx);
                return None;
            }
        };
        let linked = self
            .diagram
            .as_deref()
            .and_then(|diagram| diagram.nodes.iter().find(|node| node.id == id))
            .is_some_and(|node| {
                node.bongos.as_ref().and_then(|meta| meta.note.as_deref()) == Some(&written.key)
            });
        if !linked {
            self.submit(
                vec![DiagramEdit::SetNote {
                    id: id.to_string(),
                    note: Some(written.key.clone()),
                }],
                None,
                cx,
            );
        }
        let (row, column) = notes::row_and_column(&written.text, written.cursor);
        self.note_cursor = Some(NoteCursor {
            path: written.key.clone(),
            offset: written.cursor,
            row,
            column,
        });
        self.read_notes(cx);
        if open && !self.show_note_in_focus(id, &written.key, (row, column), window, cx) {
            self.open_note(&written.key, Some((row, column)), window, cx);
        }
        cx.notify();
        Some(written.key)
    }

    /// In focus mode on the box `id`, shows its note `key` in the note pane (see
    /// [`crate::focus::show_written_note`]); false when focus mode is not on that box.
    fn show_note_in_focus(
        &mut self,
        id: &str,
        key: &str,
        at: (u32, u32),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.focus_strip.is_none() {
            return false;
        }
        let (Some(file), Some(workspace)) = (
            notes::note_file(&self.task_dir, key),
            Workspace::for_window(window, cx),
        ) else {
            return false;
        };
        crate::focus::show_written_note(
            &workspace,
            cx.entity_id(),
            id,
            file,
            key.to_string(),
            at,
            window,
            cx,
        )
    }

    /// Opens the note `key` (relative to the task's directory) in an editor, with the cursor at
    /// `at` (row and column) when given.
    pub fn open_note(
        &mut self,
        key: &str,
        at: Option<(u32, u32)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = notes::note_file(&self.task_dir, key) else {
            return;
        };
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let open = workspace.update(cx, |workspace, cx| {
            workspace.open_abs_path(file, OpenOptions::default(), window, cx)
        });
        cx.spawn_in(window, async move |_, cx| {
            let Ok(item) = open.await else {
                return;
            };
            let (Some(editor), Some((row, column))) = (item.downcast::<Editor>(), at) else {
                return;
            };
            editor
                .update_in(cx, |editor, window, cx| {
                    let end = editor.buffer().read(cx).snapshot(cx).max_point();
                    let place = TextPoint::new(row, column).min(end);
                    editor.change_selections(
                        SelectionEffects::scroll(Autoscroll::center()),
                        window,
                        cx,
                        |selections| selections.select_ranges([place..place]),
                    );
                })
                .ok();
        })
        .detach();
    }

    /// Activates a `[[target]]` link of a note: selects the box it names and moves the view to it.
    /// False when no box, or several, have that id or title.
    pub fn activate_link(&mut self, target: &str, cx: &mut Context<Self>) -> bool {
        let found = self
            .diagram
            .as_deref()
            .and_then(|diagram| notes::resolve_link(diagram, target));
        match found {
            Some(id) => {
                self.select_box(Some(id), true, cx);
                true
            }
            None => false,
        }
    }

    /// A click at the byte offset `at` of the note text `text`: activates the link there, if any.
    pub fn activate_link_at(&mut self, text: &str, at: usize, cx: &mut Context<Self>) -> bool {
        match notes::link_at(text, at) {
            Some(target) => self.activate_link(&target, cx),
            None => false,
        }
    }

    /// The side list of the notes: by box, then the unattached notes. A click on a box selects
    /// it; a click on a note opens it; a click on a `[[link]]` under a note selects the box it
    /// names, and does nothing when no box, or several, match.
    pub(super) fn render_notes_list(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        if !self.notes_open {
            return None;
        }
        let colors = cx.theme().colors().clone();
        let mut panel = div()
            .id("diagram-notes")
            .occlude()
            .absolute()
            .top_0()
            .right_0()
            .bottom_0()
            .w(px(280.0))
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .overflow_y_scroll()
            .border_l_1()
            .border_color(colors.border)
            .bg(colors.elevated_surface_background)
            .text_color(colors.text)
            .text_sm()
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        let diagram = self.diagram.clone();
        // A note's row opens it; under it, each `[[link]]` of its text selects the box it names.
        let note_row = |index: &mut usize, row: &notes::NoteRow, cx: &mut Context<Self>| {
            let path = row.path.clone();
            let mut entry = div().flex().flex_col().child(
                div()
                    .id(("diagram-note", *index))
                    .pl_2()
                    .cursor_pointer()
                    .child(row.title.clone())
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_note(&path, None, window, cx)
                    })),
            );
            *index += 1;
            for target in &row.links {
                let known = diagram
                    .as_deref()
                    .is_some_and(|diagram| notes::resolve_link(diagram, target).is_some());
                let click_target = target.clone();
                let selector = format!("diagram-note-link-{target}");
                entry = entry.child(
                    div()
                        .id(("diagram-note-link", *index))
                        .debug_selector(|| selector)
                        .pl_4()
                        .text_xs()
                        .text_color(if known {
                            colors.text_accent
                        } else {
                            colors.text_muted
                        })
                        .cursor_pointer()
                        .child(format!("[[{target}]]"))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.activate_link(&click_target, cx);
                        })),
                );
                *index += 1;
            }
            entry
        };
        let mut index = 0;
        for group in &self.notes.boxes {
            let id = group.box_id.clone();
            panel = panel.child(
                div()
                    .id(("diagram-note-box", index))
                    .font_weight(FontWeight::BOLD)
                    .cursor_pointer()
                    .child(group.title.clone())
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.select_box(Some(id.clone()), true, cx)
                    })),
            );
            index += 1;
            for row in &group.notes {
                panel = panel.child(note_row(&mut index, row, cx));
            }
        }
        if !self.notes.unattached.is_empty() {
            panel = panel.child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .text_color(colors.text_muted)
                    .child(UNATTACHED_HEADING),
            );
            for row in &self.notes.unattached {
                panel = panel.child(note_row(&mut index, row, cx));
            }
        }
        if self.notes.total() == 0 {
            panel = panel.child(
                div()
                    .text_color(colors.text_muted)
                    .child("No notes yet. Select a box and add one."),
            );
        }
        Some(panel)
    }
}

#[cfg(test)]
#[path = "view_notes_tests.rs"]
mod tests;
