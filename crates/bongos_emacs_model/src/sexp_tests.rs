use std::ops::Range;

use crate::sexp::*;

fn fwd(text: &str, offset: usize) -> Result<usize, SexpError> {
    forward_sexp(text, &[], &[], offset)
}

fn back(text: &str, offset: usize) -> Result<usize, SexpError> {
    backward_sexp(text, &[], &[], offset)
}

#[test]
fn brackets_match_across_lines() {
    let text = "foo (a\n  [b {c}]\n  d) bar";
    assert_eq!(fwd(text, 3), Ok(text.find(") bar").unwrap() + 1));
    assert_eq!(back(text, text.find(" bar").unwrap()), Ok(4));
}

#[test]
fn brackets_in_strings_and_comments_are_skipped() {
    let text = "(a \")\" b ; )\n c)";
    let strings = [3..6];
    let comments = [9..12];
    assert_eq!(forward_sexp(text, &strings, &comments, 0), Ok(text.len()));
    assert_eq!(backward_sexp(text, &strings, &comments, text.len()), Ok(0));
}

#[test]
fn string_is_one_expression() {
    let text = "  \"a (b\" c";
    let strings = [2..8];
    assert_eq!(forward_sexp(text, &strings, &[], 0), Ok(8));
    assert_eq!(sexp_range(text, &strings, &[], 0), Some(2..8));
    assert_eq!(backward_sexp(text, &strings, &[], 8), Ok(2));
}

#[test]
fn symbols_and_whitespace() {
    let text = "  foo_bar$1 + baz";
    assert_eq!(fwd(text, 0), Ok(12 - 1));
    assert_eq!(sexp_range(text, &[], &[], 0), Some(2..11));
    assert_eq!(fwd(text, 11), Ok(13));
    assert_eq!(back(text, 11), Ok(2));
    assert_eq!(back(text, text.len()), Ok(14));
}

#[test]
fn comment_skipped_before_expression() {
    let text = "; (\nfoo";
    assert_eq!(forward_sexp(text, &[], &[0..3], 0), Ok(7));
}

#[test]
fn unbalanced_reports_error() {
    let err = fwd("(a (b)", 0).unwrap_err();
    assert_eq!(err.to_string(), "Containing expression ends prematurely");
    assert!(fwd("a ) b", 2).is_err());
    assert!(back("a b)", 4).is_err());
    assert!(fwd("(a]", 0).is_err());
    assert!(fwd("", 0).is_err());
    assert!(back("  ", 2).is_err());
    assert_eq!(sexp_range("(a", &[], &[], 0), None);
}

#[test]
fn angle_brackets_are_not_brackets() {
    assert_eq!(fwd("(<a)", 0), Ok(4));
    assert_eq!(fwd("<a b>", 0), Ok(1));
}

#[test]
fn bad_ranges_and_offsets_are_tolerated() {
    let text = "é (x)";
    assert_eq!(
        forward_sexp(text, &[Range { start: 9, end: 2 }, 0..1, 50..60], &[], 1),
        Ok(2)
    );
    assert_eq!(fwd(text, 100), Err(SexpError));
}
