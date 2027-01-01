//! The preview of the highlighted row of a navigation picker.
//!
//! A [`PreviewSession`] lives as long as a picker and owns at most one pane slot (see
//! `Pane::set_preview`). The slot shows an open item's own view, or a transient read-only editor
//! over a file that is never a workspace item, or a one-line message. Nothing else in the
//! workspace changes: no item is activated, no navigation history is pushed and no real editor
//! scrolls or moves its selections. The slot is cleared when the picker confirms or cancels, when
//! the session is released, and when the pane holding it is removed.
//!
//! A transient editor in a pane slot is framed by [`PreviewFrame`]: a header in the toolbar's
//! place with the file's breadcrumbs and, when the session asks for it ([`PreviewSession::with_badge`]),
//! a `preview` badge. An open item previewed as itself keeps its own toolbar, and a one-line
//! message has no header.
//!
//! When the picker's host is a large minibuffer dialog, the preview goes to the dialog's preview
//! column instead (see `Workspace::offer_modal_preview`) and no pane slot is used. There an open
//! item is never drawn through its own view: an editor item previews through a transient editor
//! over its buffer, any other item as a message with its tab title.

use std::{ops::Range, rc::Rc};

use anyhow::Result;
use bongos_minibuffer::{Preview as SessionPreview, Value};
use bongos_navigation_model::size;
use breadcrumbs::Breadcrumbs;
use editor::{
    Editor, HighlightKey, RowHighlightOptions, SelectionEffects, ToPoint as _, scroll::Autoscroll,
};
use gpui::{AnyView, App, Entity, EntityId, Subscription, Task, TextStyleRefinement, WeakEntity};
use language::{Buffer, Point};
use project::{Project, ProjectPath};
use settings::Settings as _;
use ui::{Badge, BadgeKind, TextSize, prelude::*};
use util::ResultExt as _;
use workspace::{
    DialogSize, ItemHandle, ModalPreview, Pane, ToolbarItemView as _, Workspace, pane,
};

use crate::NavigationSettings;

/// The line a slot shows when a file cannot be opened.
pub const NO_PREVIEW: &str = "No preview";

/// How much smaller than the buffer font the text of a preview in a dialog is.
pub const DIALOG_FONT_SIZE_DECREMENT: Pixels = px(2.);
/// The line height of a preview in a dialog.
pub const DIALOG_LINE_HEIGHT: Pixels = px(21.);

/// The row highlight that fills the line of interest of a preview in a dialog.
pub enum LineOfInterest {}

/// What a picker tells its preview session.
pub enum Preview {
    /// A row is highlighted.
    Highlight(PreviewTarget),
    /// The picker has no row to highlight.
    NoCandidate,
    /// The picker confirmed its row; the slot is cleared before the caller acts.
    Confirmed,
    /// The picker was cancelled; the slot is cleared and the workspace is as before.
    Cancelled,
}

/// What a highlighted row previews.
pub enum PreviewTarget {
    /// An open item and the pane holding it.
    Item {
        pane: Entity<Pane>,
        item: Box<dyn ItemHandle>,
    },
    /// A file, with an optional row to center and match ranges to paint, in the pane the caller
    /// chose.
    Path {
        path: ProjectPath,
        row: Option<u32>,
        ranges: Vec<Range<Point>>,
        pane: Entity<Pane>,
    },
}

type LoadBuffer =
    Rc<dyn Fn(&Entity<Project>, ProjectPath, &mut App) -> Task<Result<Entity<Buffer>>>>;

struct Slot {
    pane: WeakEntity<Pane>,
    _subscriptions: [Subscription; 2],
}

struct PathEditor {
    path: ProjectPath,
    editor: Entity<Editor>,
}

/// The preview of one picker session.
pub struct PreviewSession {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    slot: Option<Slot>,
    /// The view this session last offered to the dialog's preview column.
    dialog_view: Option<EntityId>,
    path_editor: Option<PathEditor>,
    /// The transient editor over the buffer of the last previewed editor item, in a dialog.
    item_editor: Option<Entity<Editor>>,
    /// Bumped by every update, so a load that finishes for an older highlight is dropped.
    generation: usize,
    load: Option<Task<()>>,
    load_buffer: LoadBuffer,
    /// Whether the header of a transient editor in a pane slot carries the `preview` badge.
    badge: bool,
    /// The frame of the transient editor this session shows in a pane slot.
    frame: Option<Entity<PreviewFrame>>,
}

impl PreviewSession {
    pub fn new(workspace: &Entity<Workspace>, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this, cx| this.clear_slot(cx)).detach();
        Self {
            workspace: workspace.downgrade(),
            project: workspace.read(cx).project().clone(),
            slot: None,
            dialog_view: None,
            path_editor: None,
            item_editor: None,
            generation: 0,
            load: None,
            load_buffer: Rc::new(|project, path, cx| {
                project.update(cx, |project, cx| project.open_buffer(path, cx))
            }),
            badge: false,
            frame: None,
        }
    }

    /// The handler a navigation prompt installs as its session's `on_preview`: a highlighted value
    /// maps through `map` into a preview target (or no candidate), and the other events pass
    /// through. `session` is asked for the preview session, with `create` true for a highlight
    /// (the only event that may need to make one) and false otherwise; it returns `None` when
    /// there is none yet, and the event is then dropped.
    pub fn driver(
        session: impl Fn(bool, &mut App) -> Option<Entity<PreviewSession>> + 'static,
        map: impl Fn(&Value, &mut App) -> Option<PreviewTarget> + 'static,
    ) -> impl Fn(SessionPreview, &mut Window, &mut App) + 'static {
        move |event, window, cx| {
            let create = matches!(event, SessionPreview::Highlight(_));
            let Some(preview) = session(create, cx) else {
                return;
            };
            let event = match event {
                SessionPreview::Highlight(value) => {
                    map(&value, cx).map_or(Preview::NoCandidate, Preview::Highlight)
                }
                SessionPreview::NoCandidate => Preview::NoCandidate,
                SessionPreview::Confirmed => Preview::Confirmed,
                SessionPreview::Cancelled => Preview::Cancelled,
            };
            preview.update(cx, |preview, cx| preview.update(event, window, cx));
        }
    }

    /// Puts the `preview` badge in the header of a transient editor in a pane slot.
    pub fn with_badge(mut self) -> Self {
        self.badge = true;
        self
    }

    pub fn update(&mut self, preview: Preview, window: &mut Window, cx: &mut Context<Self>) {
        match preview {
            Preview::Highlight(PreviewTarget::Item { pane, item }) => {
                self.highlight_item(pane, item, window, cx)
            }
            Preview::Highlight(PreviewTarget::Path {
                path,
                row,
                ranges,
                pane,
            }) => self.highlight_path(path, row, ranges, pane, window, cx),
            Preview::NoCandidate => {
                self.forget_load();
                self.clear_slot(cx);
            }
            Preview::Confirmed => self.confirmed(cx),
            Preview::Cancelled => self.cancelled(cx),
        }
    }

    /// Clears the slot; call before acting on the confirmed row.
    pub fn confirmed(&mut self, cx: &mut Context<Self>) {
        self.end(cx);
    }

    /// Clears the slot, leaving the workspace as it was before the picker opened.
    pub fn cancelled(&mut self, cx: &mut Context<Self>) {
        self.end(cx);
    }

    /// The pane whose slot this session holds.
    pub fn slot_pane(&self) -> Option<Entity<Pane>> {
        self.slot.as_ref().and_then(|slot| slot.pane.upgrade())
    }

    /// The transient editor of the last previewed file.
    pub fn path_editor(&self) -> Option<Entity<Editor>> {
        self.path_editor
            .as_ref()
            .map(|path_editor| path_editor.editor.clone())
    }

    #[cfg(test)]
    pub(crate) fn set_load_buffer(&mut self, load_buffer: LoadBuffer) {
        self.load_buffer = load_buffer;
    }

    fn end(&mut self, cx: &mut Context<Self>) {
        self.forget_load();
        self.clear_slot(cx);
        self.path_editor = None;
        self.item_editor = None;
    }

    fn forget_load(&mut self) -> usize {
        self.generation += 1;
        self.load = None;
        self.generation
    }

    fn highlight_item(
        &mut self,
        holding_pane: Entity<Pane>,
        item: Box<dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.forget_load();
        let Some(workspace) = self.workspace.upgrade() else {
            self.clear_slot(cx);
            return;
        };
        if dialog_takes_preview(&workspace, cx) {
            self.highlight_item_in_dialog(&holding_pane, item.as_ref(), window, cx);
            return;
        }
        // The item's own view goes to a pane slot only, never to the dialog.
        if workspace.read(cx).pane_is_visible(&holding_pane, cx) {
            let is_active = holding_pane
                .read(cx)
                .active_item()
                .is_some_and(|active| active.item_id() == item.item_id());
            if is_active {
                self.clear_slot(cx);
            } else {
                self.show_in_pane(&holding_pane, item.to_any_view(), cx);
            }
        } else if let Some(center_pane) = active_center_pane(&workspace, cx) {
            self.show_in_pane(&center_pane, item.to_any_view(), cx);
        } else {
            self.clear_slot(cx);
        }
    }

    /// Previews an item in the dialog without drawing its own view a second time: an editor
    /// over one buffer through a transient editor at the item's cursor row, anything else as a
    /// message with its tab title.
    fn highlight_item_in_dialog(
        &mut self,
        holding_pane: &Entity<Pane>,
        item: &dyn ItemHandle,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let title = item.tab_content_text(0, cx);
        let header = item
            .project_path(cx)
            .map(|path| self.path_header(&path, cx))
            .unwrap_or_else(|| title.clone());
        let buffer_and_row = item.act_as::<Editor>(cx).and_then(|editor| {
            let editor = editor.read(cx);
            let multi_buffer = editor.buffer().read(cx);
            let buffer = multi_buffer.as_singleton()?;
            let snapshot = multi_buffer.snapshot(cx);
            let row = editor
                .selections
                .newest_anchor()
                .head()
                .to_point(&snapshot)
                .row;
            Some((buffer, row))
        });
        // An item that is not an editor, or a multi-buffer editor, shows its tab title.
        let Some((buffer, row)) = buffer_and_row else {
            self.item_editor = None;
            let message = cx.new(|_| PreviewMessage { text: title });
            self.show(holding_pane, header, message.into(), None, window, cx);
            return;
        };
        let editor = match &self.item_editor {
            Some(editor) if editor_buffer(editor, cx).as_ref() == Some(&buffer) => editor.clone(),
            _ => {
                let editor = cx.new(|cx| transient_editor(buffer, true, window, cx));
                self.item_editor = Some(editor.clone());
                editor
            }
        };
        show_row(&editor, Some(row), &[], true, window, cx);
        self.show(
            holding_pane,
            header,
            editor.clone().into(),
            Some(&editor),
            window,
            cx,
        );
    }

    /// The header of a preview of `path` in the dialog: its path in the project.
    fn path_header(&self, path: &ProjectPath, cx: &App) -> SharedString {
        let style = self.project.read(cx).path_style(cx);
        path.path.display(style).into_owned().into()
    }

    fn highlight_path(
        &mut self,
        path: ProjectPath,
        row: Option<u32>,
        ranges: Vec<Range<Point>>,
        pane: Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let generation = self.forget_load();
        let header = self.path_header(&path, cx);
        let in_dialog = self
            .workspace
            .upgrade()
            .is_some_and(|workspace| dialog_takes_preview(&workspace, cx));
        if let Some(path_editor) = &self.path_editor
            && path_editor.path == path
        {
            let editor = path_editor.editor.clone();
            show_row(&editor, row, &ranges, in_dialog, window, cx);
            self.show(
                &pane,
                header,
                editor.clone().into(),
                Some(&editor),
                window,
                cx,
            );
            return;
        }

        let limit = NavigationSettings::get_global(cx).preview_max_file_size;
        let (known_size, abs_path, fs) = {
            let project = self.project.read(cx);
            (
                project.entry_for_path(&path, cx).map(|entry| entry.size),
                project.absolute_path(&path, cx),
                project.fs().clone(),
            )
        };
        if let Some(size) = known_size
            && !size::preview_allowed(size, limit)
        {
            self.show_message(&pane, header, size::skipped_label(size), window, cx);
            return;
        }

        self.load = Some(cx.spawn_in(window, async move |this, cx| {
            let size = match (known_size, abs_path) {
                (Some(size), _) => Some(size),
                (None, Some(abs_path)) => fs
                    .metadata(&abs_path)
                    .await
                    .log_err()
                    .flatten()
                    .map(|metadata| metadata.len),
                (None, None) => None,
            };
            if let Some(size) = size
                && !size::preview_allowed(size, limit)
            {
                this.update_in(cx, |this, window, cx| {
                    if this.generation == generation {
                        let label = size::skipped_label(size);
                        this.show_message(&pane, header.clone(), label, window, cx);
                    }
                })
                .log_err();
                return;
            }

            let Some(load) = this
                .update(cx, |this, cx| {
                    let load_buffer = this.load_buffer.clone();
                    load_buffer(&this.project, path.clone(), cx)
                })
                .log_err()
            else {
                return;
            };
            let buffer = load.await;
            this.update_in(cx, |this, window, cx| {
                if this.generation != generation {
                    return;
                }
                match buffer {
                    Ok(buffer) => {
                        let editor = cx.new(|cx| transient_editor(buffer, in_dialog, window, cx));
                        show_row(&editor, row, &ranges, in_dialog, window, cx);
                        this.path_editor = Some(PathEditor {
                            path,
                            editor: editor.clone(),
                        });
                        this.show(
                            &pane,
                            header,
                            editor.clone().into(),
                            Some(&editor),
                            window,
                            cx,
                        );
                    }
                    Err(error) => {
                        log::debug!("no preview of {path:?}: {error:#}");
                        this.show_message(&pane, header, NO_PREVIEW.to_string(), window, cx);
                    }
                }
            })
            .log_err();
        }));
    }

    fn show_message(
        &mut self,
        pane: &Entity<Pane>,
        header: SharedString,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let message = cx.new(|_| PreviewMessage { text: text.into() });
        self.show(pane, header, message.into(), None, window, cx);
    }

    /// Offers `view` under `header` to the dialog's preview column and, when the host refuses
    /// it (not a large dialog), shows `view` in `pane`'s slot instead. When `view` is the
    /// transient `editor`, the slot shows it in a [`PreviewFrame`].
    fn show(
        &mut self,
        pane: &Entity<Pane>,
        header: SharedString,
        view: AnyView,
        editor: Option<&Entity<Editor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.offer_to_dialog(header, view.clone(), cx) {
            self.clear_pane_slot(cx);
        } else {
            let view = match editor {
                Some(editor) => self.frame(editor, window, cx).into(),
                None => view,
            };
            self.show_in_pane(pane, view, cx);
        }
    }

    /// The frame around `editor`, reused across highlights so the header follows the selection.
    fn frame(
        &mut self,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PreviewFrame> {
        if let Some(frame) = &self.frame {
            frame.update(cx, |frame, cx| frame.set_editor(editor, window, cx));
            return frame.clone();
        }
        let badge = self.badge;
        let frame = cx.new(|cx| PreviewFrame::new(editor, badge, window, cx));
        self.frame = Some(frame.clone());
        frame
    }

    /// Offers `view` to the active modal's preview column; true when the dialog keeps it.
    fn offer_to_dialog(&mut self, header: SharedString, view: AnyView, cx: &mut App) -> bool {
        let Some(workspace) = self.workspace.upgrade() else {
            return false;
        };
        let view_id = view.entity_id();
        let taken = workspace.update(cx, |workspace, cx| {
            workspace.offer_modal_preview(Some(ModalPreview { header, view }), cx)
        });
        self.dialog_view = taken.then_some(view_id);
        taken
    }

    /// Shows `view` in `pane`'s slot, first clearing the slot this session holds in another pane.
    fn show_in_pane(&mut self, pane: &Entity<Pane>, view: AnyView, cx: &mut Context<Self>) {
        let holds_pane = self
            .slot
            .as_ref()
            .is_some_and(|slot| slot.pane == pane.downgrade());
        if !holds_pane {
            self.clear_pane_slot(cx);
            let subscriptions = [
                cx.subscribe(pane, |this, _, event: &pane::Event, cx| {
                    if matches!(event, pane::Event::Remove { .. }) {
                        this.end(cx);
                    }
                }),
                cx.observe_release(pane, |this, _, _| {
                    this.forget_load();
                    this.slot = None;
                }),
            ];
            self.slot = Some(Slot {
                pane: pane.downgrade(),
                _subscriptions: subscriptions,
            });
        }
        pane.update(cx, |pane, cx| pane.set_preview(Some(view), cx));
    }

    /// Empties the pane slot this session holds and the dialog's preview column when it still
    /// shows this session's view.
    fn clear_slot(&mut self, cx: &mut App) {
        self.clear_pane_slot(cx);
        self.withdraw_from_dialog(cx);
    }

    fn clear_pane_slot(&mut self, cx: &mut App) {
        self.frame = None;
        if let Some(slot) = self.slot.take()
            && let Some(pane) = slot.pane.upgrade()
        {
            pane.update(cx, |pane, cx| pane.set_preview(None, cx));
        }
    }

    /// Offers `None` to the dialog's preview column if it shows this session's view, so a
    /// session that ends after another dialog opened never empties that dialog's column.
    fn withdraw_from_dialog(&mut self, cx: &mut App) {
        let Some(view_id) = self.dialog_view.take() else {
            return;
        };
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let layer = workspace.read(cx).modal_layer().clone();
        layer.update(cx, |layer, cx| {
            let ours = layer
                .dialog_preview()
                .is_some_and(|preview| preview.view.entity_id() == view_id);
            if ours {
                layer.offer_modal_preview(None, cx);
            }
        });
    }
}

/// Whether the active modal is a large dialog, which takes previews in its own column (the rule
/// of `Workspace::offer_modal_preview`).
fn dialog_takes_preview(workspace: &Entity<Workspace>, cx: &App) -> bool {
    workspace
        .read(cx)
        .modal_layer()
        .read(cx)
        .dialog_shape()
        .is_some_and(|shape| shape.size == DialogSize::Large)
}

fn editor_buffer(editor: &Entity<Editor>, cx: &App) -> Option<Entity<Buffer>> {
    editor.read(cx).buffer().read(cx).as_singleton()
}

/// The active pane when it is in the center, else the center pane activated most recently.
fn active_center_pane(workspace: &Entity<Workspace>, cx: &App) -> Option<Entity<Pane>> {
    let workspace = workspace.read(cx);
    let center_panes = workspace.center_panes();
    let active = workspace.active_pane();
    if center_panes.contains(active) {
        return Some(active.clone());
    }
    center_panes
        .into_iter()
        .max_by_key(|pane| pane.read(cx).last_activation_timestamp())
}

/// A read-only editor over `buffer`. In a dialog it is the bare editor (no gutter, no header of
/// its own: the dialog draws the header) in the buffer font two points smaller with a 21 px line
/// height.
fn transient_editor(
    buffer: Entity<Buffer>,
    in_dialog: bool,
    window: &mut Window,
    cx: &mut Context<Editor>,
) -> Editor {
    let mut editor = Editor::for_buffer(buffer, None, window, cx);
    editor.set_read_only(true);
    editor.set_input_enabled(false);
    if in_dialog {
        let font_size = TextSize::Editor.pixels(cx) - DIALOG_FONT_SIZE_DECREMENT;
        editor.set_text_style_refinement(TextStyleRefinement {
            font_size: Some(font_size.into()),
            line_height: Some(DIALOG_LINE_HEIGHT.into()),
            ..Default::default()
        });
        editor.set_show_gutter(false, cx);
    }
    editor
}

/// Paints `ranges` and centers `row` (or the first range's row) in the transient editor; with
/// `mark_line` the row is also filled with `editor.active_line.background`.
fn show_row(
    editor: &Entity<Editor>,
    row: Option<u32>,
    ranges: &[Range<Point>],
    mark_line: bool,
    window: &mut Window,
    cx: &mut App,
) {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        let anchors = ranges
            .iter()
            .map(|range| snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end))
            .collect::<Vec<_>>();
        editor.clear_background_highlights(HighlightKey::PickerPreview, cx);
        if !anchors.is_empty() {
            editor.highlight_background(
                HighlightKey::PickerPreview,
                &anchors,
                |_, theme| theme.colors().search_match_background,
                cx,
            );
        }
        let row = row
            .or_else(|| ranges.first().map(|range| range.start.row))
            .unwrap_or(0)
            .min(snapshot.max_point().row);
        let cursor = Point::new(row, 0);
        if mark_line {
            editor.clear_row_highlights::<LineOfInterest>();
            let max_point = snapshot.max_point();
            let end = if row < max_point.row {
                Point::new(row + 1, 0)
            } else {
                max_point
            };
            editor.highlight_rows::<LineOfInterest>(
                snapshot.anchor_before(cursor)..snapshot.anchor_before(end),
                |cx| cx.theme().colors().editor_active_line_background,
                RowHighlightOptions::default(),
                cx,
            );
        }
        editor.change_selections(
            SelectionEffects::scroll(Autoscroll::center()).nav_history(false),
            window,
            cx,
            |selections| selections.select_ranges([cursor..cursor]),
        );
    });
}

/// A transient editor in a pane slot under a header in the toolbar's place: the editor's
/// breadcrumbs and, when the session asked for it, the `preview` badge.
pub struct PreviewFrame {
    editor: Entity<Editor>,
    breadcrumbs: Entity<Breadcrumbs>,
    badge: bool,
}

impl PreviewFrame {
    fn new(
        editor: &Entity<Editor>,
        badge: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let breadcrumbs = cx.new(|_| Breadcrumbs::new());
        point_breadcrumbs(&breadcrumbs, editor, window, cx);
        Self {
            editor: editor.clone(),
            breadcrumbs,
            badge,
        }
    }

    fn set_editor(&mut self, editor: &Entity<Editor>, window: &mut Window, cx: &mut Context<Self>) {
        if &self.editor != editor {
            self.editor = editor.clone();
            point_breadcrumbs(&self.breadcrumbs, editor, window, cx);
        }
        cx.notify();
    }

    /// The transient editor below the header.
    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    /// The breadcrumbs of the header.
    pub fn breadcrumbs(&self) -> &Entity<Breadcrumbs> {
        &self.breadcrumbs
    }

    /// Whether the header carries the `preview` badge.
    pub fn has_badge(&self) -> bool {
        self.badge
    }
}

fn point_breadcrumbs(
    breadcrumbs: &Entity<Breadcrumbs>,
    editor: &Entity<Editor>,
    window: &mut Window,
    cx: &mut App,
) {
    breadcrumbs.update(cx, |breadcrumbs, cx| {
        breadcrumbs.set_active_pane_item(Some(editor as &dyn ItemHandle), window, cx);
    });
}

impl Render for PreviewFrame {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let header = h_flex()
            .debug_selector(|| "preview-header".into())
            .w_full()
            .flex_none()
            .min_h_8()
            .py(DynamicSpacing::Base06.rems(cx))
            .px(DynamicSpacing::Base08.rems(cx))
            .gap(DynamicSpacing::Base08.rems(cx))
            .border_b_1()
            .border_color(colors.border_variant)
            .bg(colors.toolbar_background)
            .child(
                h_flex()
                    .min_w_0()
                    .overflow_hidden()
                    .child(self.breadcrumbs.clone()),
            )
            .when(self.badge, |this| {
                this.child(Badge::new(BadgeKind::Preview))
            });
        v_flex().size_full().child(header).child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .overflow_hidden()
                .child(self.editor.clone()),
        )
    }
}

/// A one-line slot: `No preview` or `Preview skipped: <size>`.
pub struct PreviewMessage {
    text: SharedString,
}

impl PreviewMessage {
    pub fn text(&self) -> &SharedString {
        &self.text
    }
}

impl Render for PreviewMessage {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(cx.theme().colors().editor_background)
            .child(Label::new(self.text.clone()).color(Color::Muted))
    }
}

#[cfg(test)]
#[path = "preview_tests.rs"]
mod tests;
