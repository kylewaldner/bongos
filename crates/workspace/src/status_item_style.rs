//! The one look every status bar item shares: its height, padding, text size, text tones, and
//! the clickable button that holds a line of status text.

use gpui::{App, ElementId, HighlightStyle, Pixels, SharedString, StyledText, px};
use ui::{ButtonLike, ButtonSize, ButtonStyle, TextSize, prelude::*};

/// The height of an item inside the status bar.
pub const STATUS_ITEM_HEIGHT: Pixels = px(22.);

/// The horizontal padding inside a status item.
pub const STATUS_ITEM_PADDING: Pixels = px(8.);

/// The text size of status items: one pixel under the UI font size.
pub fn status_text_size(cx: &App) -> Pixels {
    TextSize::Ui.pixels(cx) - px(1.)
}

/// The tone of a piece of status text. Each maps to a theme color, so the color always follows
/// the active theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StatusTone {
    /// Normal system text.
    Muted,
    /// Text that names what the user is working on.
    Text,
    Info,
    /// A fallback or degraded state.
    Warning,
    /// A failure.
    Error,
    Placeholder,
}

impl StatusTone {
    pub fn color(self) -> Color {
        match self {
            StatusTone::Muted => Color::Muted,
            StatusTone::Text => Color::Default,
            StatusTone::Info => Color::Info,
            StatusTone::Warning => Color::Warning,
            StatusTone::Error => Color::Error,
            StatusTone::Placeholder => Color::Placeholder,
        }
    }
}

/// One line of status text made of toned segments. It never wraps: when it lacks room it
/// ends with an ellipsis, and it can shrink to nothing.
#[derive(IntoElement, Clone, Debug, Default, PartialEq)]
pub struct StatusText {
    segments: Vec<(SharedString, StatusTone)>,
}

impl StatusText {
    /// A line with one segment.
    pub fn new(text: impl Into<SharedString>, tone: StatusTone) -> Self {
        Self::default().segment(text, tone)
    }

    /// Appends a segment.
    pub fn segment(mut self, text: impl Into<SharedString>, tone: StatusTone) -> Self {
        self.segments.push((text.into(), tone));
        self
    }

    pub fn segments(&self) -> &[(SharedString, StatusTone)] {
        &self.segments
    }

    /// The whole line as plain text.
    pub fn text(&self) -> String {
        self.segments
            .iter()
            .map(|(text, _)| text.as_ref())
            .collect()
    }
}

impl RenderOnce for StatusText {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let mut line = String::new();
        let mut highlights = Vec::with_capacity(self.segments.len());
        for (text, tone) in &self.segments {
            let start = line.len();
            line.push_str(text);
            highlights.push((
                start..line.len(),
                HighlightStyle {
                    color: Some(tone.color().color(cx)),
                    ..HighlightStyle::default()
                },
            ));
        }
        div()
            .min_w_0()
            .truncate()
            .text_size(status_text_size(cx))
            .text_color(Color::Muted.color(cx))
            .child(StyledText::new(line).with_highlights(highlights))
    }
}

/// A clickable status item holding `text`: 22 px tall, the text padded 8 px, a ghost hover.
/// It is `Clickable` and `Toggleable`, so it can trigger a popover menu.
pub fn status_button(id: impl Into<ElementId>, text: StatusText) -> ButtonLike {
    ButtonLike::new(id)
        .size(ButtonSize::None)
        .style(ButtonStyle::Subtle)
        .height(STATUS_ITEM_HEIGHT.into())
        .child(div().min_w_0().px(STATUS_ITEM_PADDING).child(text))
}
