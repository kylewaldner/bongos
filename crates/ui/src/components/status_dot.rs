use crate::prelude::*;
use gpui::{AnyElement, Hsla, IntoElement, Styled};

/// What a row's dot says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DotState {
    InProgress,
    NeedsYou,
    Done,
    Ring,
}

/// What a dot paints: the only input of its rendering.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DotStyle {
    pub fill: Option<Hsla>,
    pub ring: Option<Hsla>,
}

impl DotStyle {
    pub fn of(state: DotState, cx: &App) -> Self {
        let status = cx.theme().status();
        match state {
            DotState::InProgress => Self {
                fill: Some(status.info),
                ring: None,
            },
            DotState::NeedsYou => Self {
                fill: Some(status.warning),
                ring: None,
            },
            DotState::Done => Self {
                fill: Some(status.success),
                ring: None,
            },
            DotState::Ring => Self {
                fill: None,
                ring: Some(cx.theme().colors().text_muted),
            },
        }
    }
}

/// An 8 px status circle for a row.
#[derive(IntoElement, RegisterComponent)]
pub struct StatusDot {
    state: DotState,
}

impl StatusDot {
    pub fn new(state: DotState) -> Self {
        Self { state }
    }
}

impl RenderOnce for StatusDot {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let style = DotStyle::of(self.state, cx);
        div()
            .size(px(8.))
            .flex_none()
            .rounded_full()
            .when_some(style.fill, |this, fill| this.bg(fill))
            .when_some(style.ring, |this, ring| {
                this.border(px(1.5)).border_color(ring)
            })
    }
}

impl Component for StatusDot {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> &'static str {
        "An 8 px circle showing a row's state: in progress, needs you, done, or an empty ring."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        let examples = vec![
            single_example(
                "In progress",
                StatusDot::new(DotState::InProgress).into_any_element(),
            ),
            single_example(
                "Needs you",
                StatusDot::new(DotState::NeedsYou).into_any_element(),
            ),
            single_example("Done", StatusDot::new(DotState::Done).into_any_element()),
            single_example("Ring", StatusDot::new(DotState::Ring).into_any_element()),
        ];

        example_group(examples).vertical().into_any_element()
    }
}
