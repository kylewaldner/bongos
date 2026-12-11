use crate::prelude::*;
use crate::{Badge, BadgeKind, DotState, StatusDot};
use gpui::{AnyElement, IntoElement, ParentElement, Styled};

/// The title color of a row: faded wins, then selected, else muted.
pub fn title_color(selected: bool, faded: bool) -> Color {
    if faded {
        Color::Disabled
    } else if selected {
        Color::Default
    } else {
        Color::Muted
    }
}

/// The content of a list row: an optional leading element, a truncating
/// title, trailing badges and an optional end element. Put it inside a
/// `ListItem`, which keeps hover and selection.
#[derive(IntoElement, RegisterComponent)]
pub struct StatusRow {
    title: SharedString,
    leading: Option<AnyElement>,
    badges: Vec<Badge>,
    end: Option<AnyElement>,
    selected: bool,
    faded: bool,
}

impl StatusRow {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            leading: None,
            badges: Vec::new(),
            end: None,
            selected: false,
            faded: false,
        }
    }

    /// The dot or disclosure triangle before the title.
    pub fn leading(mut self, element: impl IntoElement) -> Self {
        self.leading = Some(element.into_any_element());
        self
    }

    pub fn badge(mut self, badge: Badge) -> Self {
        self.badges.push(badge);
        self
    }

    pub fn badges(mut self, badges: impl IntoIterator<Item = Badge>) -> Self {
        self.badges.extend(badges);
        self
    }

    /// An element after the badges, such as a progress bar.
    pub fn end(mut self, element: impl IntoElement) -> Self {
        self.end = Some(element.into_any_element());
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn faded(mut self, faded: bool) -> Self {
        self.faded = faded;
        self
    }
}

impl RenderOnce for StatusRow {
    fn render(self, _: &mut Window, _cx: &mut App) -> impl IntoElement {
        let color = title_color(self.selected, self.faded);
        h_flex()
            .w_full()
            .min_h(LIST_ROW_HEIGHT)
            .gap(px(8.))
            .when_some(self.leading, |this, leading| this.child(leading))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(Label::new(self.title).color(color).truncate()),
            )
            .when(!self.badges.is_empty(), |this| {
                this.child(h_flex().flex_none().gap(px(4.)).children(self.badges))
            })
            .when_some(self.end, |this, end| this.child(end))
    }
}

impl Component for StatusRow {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> &'static str {
        "The body of a list row: a dot, a truncating title and trailing badges."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        let examples = vec![
            single_example(
                "Selected",
                StatusRow::new("Round line amounts")
                    .leading(StatusDot::new(DotState::InProgress))
                    .badge(Badge::number(941))
                    .selected(true)
                    .into_any_element(),
            ),
            single_example(
                "Blocked",
                StatusRow::new("Half-even totals")
                    .leading(StatusDot::new(DotState::Ring))
                    .badge(Badge::new(BadgeKind::Blocked))
                    .into_any_element(),
            ),
            single_example(
                "Faded",
                StatusRow::new("Rounding mode options")
                    .leading(StatusDot::new(DotState::Done))
                    .badge(Badge::new(BadgeKind::Stale))
                    .faded(true)
                    .into_any_element(),
            ),
        ];

        example_group(examples).vertical().into_any_element()
    }
}
