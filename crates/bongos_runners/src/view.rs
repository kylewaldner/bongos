//! A view of a runners buffer: a read-only editor over the model's text, so point, the mark,
//! isearch, copy and the motion commands are the editor's. The page's style spans are text
//! highlights; the text is never changed by styling. Each cursor, selection and the mark keep
//! their row across a redraw.

use bongos_buffers_model::ModeName;
use bongos_runners_model::{ColorRole, Page, RowKey, RunState, SpanSlot};
use editor::{Editor, EditorEvent, HighlightKey, SelectionEffects};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    HighlightStyle, InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Window, canvas, div,
};
use language::Point;
use language::language_settings::SoftWrap;
use multi_buffer::ToPoint as _;
use ui::Color;
use workspace::item::{Item, ItemBufferKind, ItemEvent, ItemHandle};

#[cfg(debug_assertions)]
use crate::Dump;
use crate::RUNNERS_MODE;
use crate::buffers::buffer_name;
use crate::model::RunnersModel;
#[cfg(debug_assertions)]
use crate::{OFF_MESSAGE, RunnersSettings};

/// Where a cursor end was, as a row of the page and a column.
#[derive(Clone, Debug)]
struct Place {
    key: Option<RowKey>,
    line: usize,
    /// The column, in chars.
    column: usize,
    /// The keys of the lines after it in its group, nearest first.
    following: Vec<RowKey>,
}

/// The places of a view's selections and mark before a redraw.
struct Remembered {
    selections: Vec<(Place, Place)>,
    mark: Option<Place>,
}

/// A view of one project's runners buffer.
pub struct RunnersView {
    model: Entity<RunnersModel>,
    editor: Entity<Editor>,
    remembered: Option<Remembered>,
    /// The highlight slots set at the last redraw.
    slots: Vec<u8>,
    _subscriptions: Vec<gpui::Subscription>,
}

impl RunnersView {
    pub(crate) fn new(
        model: Entity<RunnersModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let buffer = model.read(cx).buffer().clone();
        let editor = cx.new(|cx| {
            let mut editor = Editor::for_buffer(buffer, None, window, cx);
            editor.set_read_only(true);
            editor.set_soft_wrap_mode(SoftWrap::None, cx);
            editor.set_show_gutter(false, cx);
            editor.set_show_line_numbers(false, cx);
            editor
        });
        let this = cx.weak_entity();
        model.update(cx, |model, _| model.add_view(this));
        let subscriptions = vec![
            cx.subscribe(&editor, |_, _, event: &EditorEvent, cx| {
                cx.emit(event.clone())
            }),
            cx.observe_in(&model, window, |this, _, window, cx| {
                this.model_changed(window, cx)
            }),
        ];
        let mut view = Self {
            model,
            editor,
            remembered: None,
            slots: Vec::new(),
            _subscriptions: subscriptions,
        };
        view.apply_highlights(cx);
        view
    }

    /// The read-only editor that shows the page.
    pub fn editor(&self) -> &Entity<Editor> {
        &self.editor
    }

    /// The model every view of this project shares.
    pub fn model(&self) -> &Entity<RunnersModel> {
        &self.model
    }

    /// The text the view shows.
    pub fn text(&self, cx: &App) -> String {
        self.editor.read(cx).text(cx)
    }

    /// Records where each selection and the mark are on `old`, the page about to be replaced.
    pub(crate) fn remember(&mut self, old: &Page, cx: &mut Context<Self>) {
        let selections = self.editor.update(cx, |editor, cx| {
            let snapshot = editor.display_snapshot(cx);
            editor.selections.all::<Point>(&snapshot)
        });
        let selections = selections
            .iter()
            .map(|selection| {
                (
                    place_of(old, selection.tail()),
                    place_of(old, selection.head()),
                )
            })
            .collect();
        let mark = bongos_emacs::mark::mark_for(&self.editor, cx).map(|anchor| {
            let snapshot = self.editor.read(cx).buffer().read(cx).snapshot(cx);
            place_of(old, anchor.to_point(&snapshot))
        });
        self.remembered = Some(Remembered { selections, mark });
    }

    fn model_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(remembered) = self.remembered.take() {
            let page = self.model.read(cx).page().clone();
            let ranges: Vec<std::ops::Range<Point>> = remembered
                .selections
                .iter()
                .map(|(tail, head)| point_of(&page, tail)..point_of(&page, head))
                .collect();
            self.editor.update(cx, |editor, cx| {
                editor.change_selections(SelectionEffects::no_scroll(), window, cx, |s| {
                    s.select_ranges(ranges)
                });
            });
            if let Some(mark) = remembered.mark {
                let point = point_of(&page, &mark);
                let anchor = self
                    .editor
                    .read(cx)
                    .buffer()
                    .read(cx)
                    .snapshot(cx)
                    .anchor_before(point);
                bongos_emacs::mark::set_mark(&self.editor, anchor, cx);
            }
        }
        self.apply_highlights(cx);
        cx.notify();
    }

    /// Sets the text highlights of the page: one key per style slot, with that slot's ranges.
    fn apply_highlights(&mut self, cx: &mut Context<Self>) {
        let page = self.model.read(cx).page().clone();
        let mut by_slot: Vec<(u8, Vec<std::ops::Range<Point>>)> = Vec::new();
        for (row, (line, spans)) in page.lines.iter().zip(&page.spans).enumerate() {
            for span in spans {
                let slot = slot_index(span.slot);
                let range = Point::new(row as u32, byte_column(line, span.start))
                    ..Point::new(row as u32, byte_column(line, span.end));
                match by_slot.iter_mut().find(|(index, _)| *index == slot) {
                    Some((_, ranges)) => ranges.push(range),
                    None => by_slot.push((slot, vec![range])),
                }
            }
        }
        let styles: Vec<(u8, HighlightStyle)> = by_slot
            .iter()
            .map(|(slot, _)| (*slot, slot_style(*slot, cx)))
            .collect();
        let old = std::mem::take(&mut self.slots);
        self.slots = by_slot.iter().map(|(slot, _)| *slot).collect();
        self.editor.update(cx, |editor, cx| {
            for slot in old {
                if !by_slot.iter().any(|(index, _)| *index == slot) {
                    editor.clear_highlights(HighlightKey::Runners(slot), cx);
                }
            }
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            for ((slot, ranges), (_, style)) in by_slot.into_iter().zip(styles) {
                let anchors = ranges
                    .into_iter()
                    .map(|range| {
                        snapshot.anchor_before(range.start)..snapshot.anchor_after(range.end)
                    })
                    .collect();
                editor.highlight_text(HighlightKey::Runners(slot), anchors, style, cx);
            }
        });
    }

    /// The text highlights of `slot`, for tests.
    #[cfg(test)]
    pub(crate) fn highlighted(&self, slot: SpanSlot, cx: &App) -> Vec<String> {
        let editor = self.editor.read(cx);
        let snapshot = editor.buffer().read(cx).snapshot(cx);
        editor
            .text_highlights(HighlightKey::Runners(slot_index(slot)), cx)
            .map(|(_, ranges)| {
                ranges
                    .iter()
                    .map(|range| {
                        snapshot
                            .text_for_range(range.start..range.end)
                            .collect::<String>()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[cfg(debug_assertions)]
    fn dump(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !RunnersSettings::enabled(cx) {
            bongos_minibuffer::message(window, cx, OFF_MESSAGE);
            return;
        }
        let model = self.model.read(cx);
        let path = paths::logs_dir().join(format!("runners-{}.txt", model.slug()));
        if let Err(error) = std::fs::write(&path, model.text()) {
            log::error!("could not write {}: {error}", path.display());
        }
        // The width the page is laid out at, beside the text, for the scenarios.
        let width_path = path.with_extension("width");
        if let Err(error) = std::fs::write(&width_path, format!("{}\n", model.width())) {
            log::error!("could not write {}: {error}", width_path.display());
        }
    }
}

/// The byte column of char column `column` in `line`.
fn byte_column(line: &str, column: usize) -> u32 {
    let bytes = line
        .char_indices()
        .nth(column)
        .map_or(line.len(), |(at, _)| at);
    u32::try_from(bytes).unwrap_or(u32::MAX)
}

/// The place of `point` on `page`.
fn place_of(page: &Page, point: Point) -> Place {
    let line = (point.row as usize).min(page.lines.len().saturating_sub(1));
    let text = page.lines.get(line).map(String::as_str).unwrap_or_default();
    let column = text
        .get(..(point.column as usize).min(text.len()))
        .map_or(0, |before| before.chars().count());
    let key = page.keys.get(line).cloned().flatten();
    let following = match &key {
        Some(key) => page.keys[line + 1..]
            .iter()
            .flatten()
            .filter(|other| other.task == key.task && *other != key)
            .cloned()
            .collect(),
        None => Vec::new(),
    };
    Place {
        key,
        line,
        column,
        following,
    }
}

/// Where `place` is on `page`: its row, else the nearest following row of its group that is
/// still drawn, else its group's heading, else the same line number; the column clamped.
fn point_of(page: &Page, place: &Place) -> Point {
    let find = |key: &RowKey| {
        page.keys
            .iter()
            .position(|other| other.as_ref() == Some(key))
    };
    let line = place
        .key
        .as_ref()
        .and_then(|key| {
            find(key)
                .or_else(|| place.following.iter().find_map(|key| find(key)))
                .or_else(|| find(&RowKey::group(key.task.clone())))
        })
        .unwrap_or(place.line)
        .min(page.lines.len().saturating_sub(1));
    let text = page.lines.get(line).map(String::as_str).unwrap_or_default();
    let column = place.column.min(text.chars().count());
    Point::new(line as u32, byte_column(text, column))
}

const ROLES: [ColorRole; 7] = [
    ColorRole::Info,
    ColorRole::Warning,
    ColorRole::Success,
    ColorRole::Error,
    ColorRole::Muted,
    ColorRole::Placeholder,
    ColorRole::Disabled,
];
const ROLE_BASE: u8 = 10;
const HEADING_SLOT: u8 = 20;
const AXIS_SLOT: u8 = 21;
const GUTTER_SLOT: u8 = 22;

/// The highlight slot of a style: one per run state, one per color role, and the heading, axis
/// and gutter.
pub(crate) fn slot_index(slot: SpanSlot) -> u8 {
    match slot {
        SpanSlot::State(state) => RunState::ALL
            .iter()
            .position(|other| *other == state)
            .map_or(0, |index| index as u8),
        SpanSlot::Role(role) => {
            ROLE_BASE
                + ROLES
                    .iter()
                    .position(|other| *other == role)
                    .map_or(0, |index| index as u8)
        }
        SpanSlot::Heading => HEADING_SLOT,
        SpanSlot::Axis => AXIS_SLOT,
        SpanSlot::Gutter => GUTTER_SLOT,
    }
}

fn role_color(role: ColorRole) -> Color {
    match role {
        ColorRole::Info => Color::Info,
        ColorRole::Warning => Color::Warning,
        ColorRole::Success => Color::Success,
        ColorRole::Error => Color::Error,
        ColorRole::Muted => Color::Muted,
        ColorRole::Placeholder => Color::Placeholder,
        ColorRole::Disabled => Color::Disabled,
    }
}

/// The style of a slot, from the theme.
fn slot_style(slot: u8, cx: &App) -> HighlightStyle {
    let color = |color: Color| HighlightStyle {
        color: Some(color.color(cx)),
        ..HighlightStyle::default()
    };
    match slot {
        HEADING_SLOT => HighlightStyle {
            font_weight: Some(FontWeight::BOLD),
            ..HighlightStyle::default()
        },
        AXIS_SLOT | GUTTER_SLOT => color(Color::Muted),
        slot if slot >= ROLE_BASE => ROLES
            .get(usize::from(slot - ROLE_BASE))
            .map_or_else(HighlightStyle::default, |role| color(role_color(*role))),
        slot => RunState::ALL
            .get(usize::from(slot))
            .map_or_else(HighlightStyle::default, |state| {
                color(role_color(state.color_role()))
            }),
    }
}

/// The runners view `item` is, if it is one.
pub fn runners_view_of(item: &dyn ItemHandle, cx: &App) -> Option<Entity<RunnersView>> {
    item.act_as::<RunnersView>(cx)
}

impl EventEmitter<EditorEvent> for RunnersView {}

impl Focusable for RunnersView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.editor.focus_handle(cx)
    }
}

impl Render for RunnersView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A view that paints keeps the model's tick going.
        self.model.update(cx, |model, cx| model.painted(cx));
        // The page is laid out as wide as the editor shows text: the editor learns its width as
        // it lays out, so it is read after it, each frame, and a change lays the page out again.
        let editor = self.editor.clone();
        let model = self.model.clone();
        let width = canvas(
            move |_, _, cx| {
                let Some(columns) = editor.read(cx).visible_column_count() else {
                    return;
                };
                let columns = columns.floor().max(1.0) as usize;
                if model.read(cx).width() != columns {
                    cx.defer(move |cx| model.update(cx, |model, cx| model.set_width(columns, cx)));
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_0();
        let root = div()
            .key_context({
                let mut context = gpui::KeyContext::new_with_defaults();
                context.add("RunnersView");
                bongos_buffers_core::modes::apply(&mut context, &ModeName::new(RUNNERS_MODE), &[]);
                context
            })
            .size_full()
            .child(self.editor.clone())
            .child(width);
        let root = crate::navigation::bind(root, cx);
        let root = crate::row_actions::bind(root, cx);
        #[cfg(debug_assertions)]
        let root = root.on_action(cx.listener(|this, _: &Dump, window, cx| this.dump(window, cx)));
        root
    }
}

impl Item for RunnersView {
    type Event = EditorEvent;

    fn tab_content_text(&self, _: usize, cx: &App) -> SharedString {
        buffer_name(self.model.read(cx).slug())
    }

    fn to_item_events(event: &EditorEvent, f: &mut dyn FnMut(ItemEvent)) {
        Editor::to_item_events(event, f)
    }

    fn buffer_kind(&self, _: &App) -> ItemBufferKind {
        ItemBufferKind::Singleton
    }

    /// The editor learns its workspace, so the commands that open a prompt there (isearch) work.
    fn added_to_workspace(
        &mut self,
        workspace: &mut workspace::Workspace,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editor.update(cx, |editor, cx| {
            Item::added_to_workspace(editor, workspace, window, cx)
        });
    }

    fn major_mode(&self, _: &App) -> Option<ModeName> {
        Some(ModeName::new(RUNNERS_MODE))
    }

    fn is_dirty(&self, _: &App) -> bool {
        false
    }
}
