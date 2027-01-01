//! The time spans the Lanes sections write.

use std::time::Duration;

use crate::lanes_sections::duration_text;

#[test]
fn duration_text_writes_the_largest_unit_and_the_next_one_down() {
    let text = |seconds: u64| duration_text(Duration::from_secs(seconds));
    assert_eq!(text(0), "0s");
    assert_eq!(text(59), "59s");
    assert_eq!(text(60), "1m");
    assert_eq!(text(3599), "59m");
    assert_eq!(text(3600), "1h");
    assert_eq!(text(3600 + 20 * 60), "1h 20m");
    assert_eq!(text(86_399), "23h 59m");
    assert_eq!(text(86_400), "1d");
    assert_eq!(text(2 * 86_400 + 3 * 3600), "2d 3h");
}
