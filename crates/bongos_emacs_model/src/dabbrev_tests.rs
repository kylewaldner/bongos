use crate::dabbrev::*;

#[test]
fn backward_nearest_first_then_forward_then_others() {
    let text = "foo_a x foo_b y fo z foo_c foo_d";
    let cursor = text.find("fo z").unwrap() + 2;
    let got = candidates("fo", text, cursor, &["foo_e foo_a", "foo_f"]);
    assert_eq!(got, ["foo_b", "foo_a", "foo_c", "foo_d", "foo_e", "foo_f"]);
}

#[test]
fn duplicates_and_prefix_are_dropped() {
    let text = "fo foo fo foo foobar foo";
    let got = candidates("fo", text, 2, &["foo foobar fo"]);
    assert_eq!(got, ["foo", "foobar"]);
}

#[test]
fn empty_prefix_gives_nothing() {
    assert!(candidates("", "abc def", 0, &["xyz"]).is_empty());
}

#[test]
fn case_is_kept_and_matched_exactly() {
    let got = candidates("fo", "Foo foo FOO fo", 14, &[]);
    assert_eq!(got, ["foo"]);
}

#[test]
fn word_being_typed_is_not_a_candidate() {
    let got = candidates("foo", "foo foobar", 3, &[]);
    assert_eq!(got, ["foobar"]);
    assert!(candidates("foo", "foobar", 3, &[]).is_empty());
}

#[test]
fn cursor_is_clamped() {
    assert_eq!(candidates("a", "ab a", 99, &[]), ["ab"]);
}
