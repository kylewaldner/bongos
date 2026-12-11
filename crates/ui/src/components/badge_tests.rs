use super::*;
use crate::prelude::*;
use crate::styles::shape::test_support::init_test_theme;
use crate::{DotState, DotStyle, title_color};
use gpui::{TestAppContext, point, size};

fn styled(cx: &mut TestAppContext, f: impl FnOnce(&App)) {
    cx.update(|cx| {
        init_test_theme(cx);
        f(cx);
    });
}

#[gpui::test]
fn badge_styles_follow_the_vocabulary(cx: &mut TestAppContext) {
    styled(cx, |cx| {
        let expected = [
            (BadgeKind::NeedsYou, cx.theme().status().warning),
            (BadgeKind::Blocked, cx.theme().status().error),
            (BadgeKind::Stale, cx.theme().colors().text_placeholder),
            (BadgeKind::Waiting, cx.theme().status().info),
            (BadgeKind::Healed, cx.theme().status().success),
            (BadgeKind::Unverified, cx.theme().status().error),
            (BadgeKind::Checks, cx.theme().colors().text_muted),
            (BadgeKind::Pr, cx.theme().status().info),
            (BadgeKind::Preview, cx.theme().colors().text_muted),
        ];
        assert_eq!(expected.len(), BadgeKind::ALL.len());
        for (kind, color) in expected {
            let style = BadgeStyle::of(kind, cx);
            assert_eq!(style.text, color, "{kind:?}");
            if kind == BadgeKind::Unverified {
                assert_eq!(style.fill, None);
                assert_eq!(style.border, Some(color));
                assert!(style.dashed);
            } else {
                assert_eq!(style.fill, Some(color.opacity(BADGE_FILL_OPACITY)));
                assert_eq!(style.border, None);
                assert!(!style.dashed);
            }
        }
        assert_eq!(BADGE_FILL_OPACITY, 0.16);
    });
}

#[test]
fn badge_labels() {
    let labels: Vec<_> = [
        Badge::new(BadgeKind::NeedsYou),
        Badge::new(BadgeKind::Blocked),
        Badge::new(BadgeKind::Stale),
        Badge::new(BadgeKind::Waiting),
        Badge::new(BadgeKind::Healed),
        Badge::new(BadgeKind::Unverified),
        Badge::checks(2),
        Badge::number(941),
        Badge::new(BadgeKind::Preview),
    ]
    .iter()
    .map(|badge| badge.label().to_string())
    .collect();
    assert_eq!(
        labels,
        [
            "needs you",
            "blocked",
            "stale",
            "waiting",
            "healed",
            "unverified",
            "checks 2",
            "941",
            "preview"
        ]
    );
}

#[gpui::test]
fn dot_styles(cx: &mut TestAppContext) {
    styled(cx, |cx| {
        let status = cx.theme().status();
        let muted = cx.theme().colors().text_muted;
        let of = |state| DotStyle::of(state, cx);
        assert_eq!(of(DotState::InProgress).fill, Some(status.info));
        assert_eq!(of(DotState::NeedsYou).fill, Some(status.warning));
        assert_eq!(of(DotState::Done).fill, Some(status.success));
        assert_eq!(of(DotState::Ring).fill, None);
        assert_eq!(of(DotState::Ring).ring, Some(muted));
        assert_eq!(of(DotState::Done).ring, None);
    });
}

#[test]
fn title_colors() {
    assert_eq!(title_color(false, false), Color::Muted);
    assert_eq!(title_color(true, false), Color::Default);
    assert_eq!(title_color(false, true), Color::Disabled);
    assert_eq!(title_color(true, true), Color::Disabled);
}

fn draw_pill(
    cx: &mut TestAppContext,
    badge: Badge,
    selector: &'static str,
) -> gpui::Bounds<Pixels> {
    let cx = cx.add_empty_window();
    cx.update(|_, cx| init_test_theme(cx));
    cx.draw(point(px(0.), px(0.)), size(px(400.), px(100.)), |_, _| {
        div().child(badge)
    });
    cx.debug_bounds(selector)
        .unwrap_or_else(|| panic!("{selector} was not drawn"))
}

#[gpui::test]
fn all_pills_are_17px_tall(cx: &mut TestAppContext) {
    let badges = [
        (Badge::new(BadgeKind::NeedsYou), "badge-needs you"),
        (Badge::new(BadgeKind::Blocked), "badge-blocked"),
        (Badge::new(BadgeKind::Stale), "badge-stale"),
        (Badge::new(BadgeKind::Waiting), "badge-waiting"),
        (Badge::new(BadgeKind::Healed), "badge-healed"),
        (Badge::new(BadgeKind::Unverified), "badge-unverified"),
        (Badge::checks(2), "badge-checks 2"),
        (Badge::number(941), "badge-941"),
        (Badge::new(BadgeKind::Preview), "badge-preview"),
    ];
    for (badge, selector) in badges {
        let bounds = draw_pill(cx, badge, selector);
        assert_eq!(bounds.size.height, px(17.), "{selector}");
        assert!(bounds.size.width > px(14.), "{selector}");
    }
}

#[gpui::test]
fn unverified_pill_is_drawn_dashed(cx: &mut TestAppContext) {
    let bounds = draw_pill(cx, Badge::new(BadgeKind::Unverified), "badge-unverified");
    assert_eq!(bounds.size.height, px(17.));
    cx.update(|cx| {
        let style = BadgeStyle::of(BadgeKind::Unverified, cx);
        assert!(style.dashed);
        assert_eq!(style.fill, None);
    });
}
