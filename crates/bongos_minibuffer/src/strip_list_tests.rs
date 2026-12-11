//! Tests of the strip's list box: its measures and its shadow.

use gpui::{hsla, point, px};

#[test]
fn strip_list_casts_a_soft_black_shadow_upward() {
    let shadow = picker::strip_list_shadow();
    assert_eq!(shadow.color, hsla(0., 0., 0., 0x40 as f32 / 255.));
    assert_eq!(shadow.offset, point(px(0.), px(-8.)));
    assert_eq!(shadow.blur_radius, px(24.));
    assert_eq!(shadow.spread_radius, px(0.));
    assert!(!shadow.inset);
    assert_eq!(picker::STRIP_LIST_PADDING, px(6.));
    assert_eq!(picker::STRIP_ROW_GAP, px(1.));
}
