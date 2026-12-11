use crate::prelude::*;
use gpui::{AnyElement, FontWeight, Hsla, IntoElement, ParentElement, Styled};

/// Alpha applied to a badge's color to get its fill.
pub const BADGE_FILL_OPACITY: f32 = 0.16;

/// Height of a pill, border included.
const BADGE_HEIGHT: f32 = 17.;

/// The closed vocabulary of badges. A new word is a new variant here, with its
/// color, never a copy elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BadgeKind {
    NeedsYou,
    Blocked,
    Stale,
    Waiting,
    Healed,
    Unverified,
    Checks,
    Pr,
    Preview,
    Inbox,
}

impl BadgeKind {
    /// Every kind, in vocabulary order.
    pub const ALL: [BadgeKind; 10] = [
        BadgeKind::NeedsYou,
        BadgeKind::Blocked,
        BadgeKind::Stale,
        BadgeKind::Waiting,
        BadgeKind::Healed,
        BadgeKind::Unverified,
        BadgeKind::Checks,
        BadgeKind::Pr,
        BadgeKind::Preview,
        BadgeKind::Inbox,
    ];

    /// The fixed color of the kind, resolved from the theme at render time.
    pub fn color(self) -> Color {
        match self {
            BadgeKind::NeedsYou => Color::Warning,
            BadgeKind::Blocked => Color::Error,
            BadgeKind::Stale => Color::Placeholder,
            BadgeKind::Waiting => Color::Info,
            BadgeKind::Healed => Color::Success,
            BadgeKind::Unverified => Color::Error,
            BadgeKind::Checks => Color::Muted,
            BadgeKind::Pr => Color::Info,
            BadgeKind::Preview => Color::Muted,
            BadgeKind::Inbox => Color::Info,
        }
    }

    fn fixed_word(self) -> Option<&'static str> {
        match self {
            BadgeKind::NeedsYou => Some("needs you"),
            BadgeKind::Blocked => Some("blocked"),
            BadgeKind::Stale => Some("stale"),
            BadgeKind::Waiting => Some("waiting"),
            BadgeKind::Healed => Some("healed"),
            BadgeKind::Unverified => Some("unverified"),
            BadgeKind::Preview => Some("preview"),
            BadgeKind::Checks | BadgeKind::Pr | BadgeKind::Inbox => None,
        }
    }
}

/// What a badge paints: the only input of its rendering.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BadgeStyle {
    pub text: Hsla,
    pub fill: Option<Hsla>,
    pub border: Option<Hsla>,
    pub dashed: bool,
}

impl BadgeStyle {
    pub fn of(kind: BadgeKind, cx: &App) -> Self {
        let color = kind.color().color(cx);
        if kind == BadgeKind::Unverified {
            // A dashed outline with no fill, so it never reads as approved.
            Self {
                text: color,
                fill: None,
                border: Some(color),
                dashed: true,
            }
        } else {
            Self {
                text: color,
                fill: Some(color.opacity(BADGE_FILL_OPACITY)),
                border: None,
                dashed: false,
            }
        }
    }
}

/// A pill with a lowercase word from the closed vocabulary. No constructor
/// takes free text.
#[derive(Clone, Debug, PartialEq, Eq, IntoElement, RegisterComponent)]
pub struct Badge {
    kind: BadgeKind,
    count: Option<u64>,
}

impl Badge {
    /// A badge with a fixed word. `Checks` and `Pr` need a number: use
    /// `Badge::checks` or `Badge::number`.
    pub fn new(kind: BadgeKind) -> Self {
        debug_assert!(kind.fixed_word().is_some(), "{kind:?} badges need a number");
        Self { kind, count: None }
    }

    /// `checks N`.
    pub fn checks(count: u64) -> Self {
        Self {
            kind: BadgeKind::Checks,
            count: Some(count),
        }
    }

    /// An issue or pull request number, shown bare.
    pub fn number(number: u64) -> Self {
        Self {
            kind: BadgeKind::Pr,
            count: Some(number),
        }
    }

    /// `N need you`, the attention pill.
    pub fn need_you(count: u64) -> Self {
        Self {
            kind: BadgeKind::NeedsYou,
            count: Some(count),
        }
    }

    /// `inbox N`, or `inbox 99+` above 99.
    pub fn inbox(count: u64) -> Self {
        Self {
            kind: BadgeKind::Inbox,
            count: Some(count),
        }
    }

    pub fn kind(&self) -> BadgeKind {
        self.kind
    }

    pub fn label(&self) -> SharedString {
        match (self.kind, self.count) {
            (BadgeKind::Checks, Some(n)) => format!("checks {n}").into(),
            (BadgeKind::NeedsYou, Some(n)) => format!("{n} need you").into(),
            (BadgeKind::Inbox, Some(n)) if n > 99 => "inbox 99+".into(),
            (BadgeKind::Inbox, Some(n)) => format!("inbox {n}").into(),
            (_, Some(n)) => n.to_string().into(),
            (kind, None) => kind.fixed_word().unwrap_or_default().into(),
        }
    }
}

impl RenderOnce for Badge {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let style = BadgeStyle::of(self.kind, cx);
        let label = self.label();
        let font = theme::theme_settings(cx).ui_font(cx).family.clone();
        let size = TextSize::Ui.pixels(cx) - px(3.);
        let (padding, line_height) = if style.dashed {
            (px(6.), px(15.))
        } else {
            (px(7.), px(17.))
        };

        h_flex()
            .debug_selector({
                let label = label.clone();
                move || format!("badge-{label}")
            })
            .flex_none()
            .h(px(BADGE_HEIGHT))
            .px(padding)
            .rounded(px(9.))
            .when_some(style.fill, |this, fill| this.bg(fill))
            .when(style.dashed, |this| this.border_1().border_dashed())
            .when_some(style.border, |this, border| this.border_color(border))
            .whitespace_nowrap()
            .font_family(font)
            .text_size(size)
            .line_height(line_height)
            .font_weight(FontWeight::NORMAL)
            .text_color(style.text)
            .child(label)
    }
}

impl Component for Badge {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> &'static str {
        "A pill with a lowercase word from a closed vocabulary, colored by meaning. \
        Not interactive."
    }

    fn preview(_window: &mut Window, _cx: &mut App) -> AnyElement {
        let examples = vec![
            single_example(
                "Needs you",
                Badge::new(BadgeKind::NeedsYou).into_any_element(),
            ),
            single_example("Blocked", Badge::new(BadgeKind::Blocked).into_any_element()),
            single_example("Stale", Badge::new(BadgeKind::Stale).into_any_element()),
            single_example("Waiting", Badge::new(BadgeKind::Waiting).into_any_element()),
            single_example("Healed", Badge::new(BadgeKind::Healed).into_any_element()),
            single_example(
                "Unverified",
                Badge::new(BadgeKind::Unverified).into_any_element(),
            ),
            single_example("Checks", Badge::checks(2).into_any_element()),
            single_example("Number", Badge::number(941).into_any_element()),
            single_example("Preview", Badge::new(BadgeKind::Preview).into_any_element()),
            single_example("Need you", Badge::need_you(2).into_any_element()),
            single_example("Inbox", Badge::inbox(14).into_any_element()),
            single_example("Inbox, capped", Badge::inbox(100).into_any_element()),
        ];

        example_group(examples).vertical().into_any_element()
    }
}
