//! Tests of the strip's input line: its measures.

use gpui::px;

#[test]
fn strip_line_is_34_px_tall_with_12_px_hints() {
    assert_eq!(picker::STRIP_HEIGHT, px(34.));
    assert_eq!(picker::STRIP_HINT_TEXT_SIZE, px(12.));
}
