use crate::paragraph::*;

const TEXT: &str = "one\ntwo\n\n  \nthree\nfour";

#[test]
fn inside_a_paragraph() {
    assert_eq!(paragraph_range(TEXT, 5), 0..8);
    assert_eq!(paragraph_range(TEXT, 0), 0..8);
    assert_eq!(paragraph_range(TEXT, TEXT.len()), 12..TEXT.len());
}

#[test]
fn at_a_blank_line_gives_the_next_paragraph() {
    assert_eq!(paragraph_range(TEXT, 8), 12..TEXT.len());
    assert_eq!(paragraph_range(TEXT, 9), 12..TEXT.len());
}

#[test]
fn blank_line_at_end_is_empty() {
    let text = "a\n\n";
    assert_eq!(paragraph_range(text, 2), 3..3);
    assert_eq!(paragraph_range(text, 3), 3..3);
    assert_eq!(paragraph_range("", 0), 0..0);
    assert_eq!(paragraph_range("\n\n", 0), 2..2);
}

#[test]
fn offset_is_clamped_and_floored() {
    let text = "é\n\nb";
    assert_eq!(paragraph_range(text, 1), 0..3);
    assert_eq!(paragraph_range(text, 99), 4..5);
}
