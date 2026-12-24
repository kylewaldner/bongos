use serde_json::json;

use super::*;
use crate::format::Extra;

fn binding(start_line: u32, end_line: u32, symbol: Option<&str>, snippet: &[&str]) -> CodeBinding {
    CodeBinding {
        path: "src/App.kt".into(),
        start_line,
        end_line,
        symbol: symbol.map(str::to_string),
        snippet: (!snippet.is_empty())
            .then(|| snippet.iter().map(|line| line.to_string()).collect()),
        state: None,
        proposal: None,
        extra: Extra::new(),
    }
}

fn moved(start_line: u32, end_line: u32) -> Resolution {
    Resolution::Moved {
        start_line,
        end_line,
    }
}

fn is_stale(resolution: &Resolution) -> bool {
    matches!(resolution, Resolution::Stale { .. })
}

const GET: &[&str] = &["fun get(): Int {", "    return 1", "}"];

const ANNOTATED: &[&str] = &["@Composable", "fun get(): Int {", "    return 1", "}"];

const FILE: &str = "package app\n\nfun get(): Int {\n    return 1\n}\n\nfun other() {\n}\n";

#[test]
fn unchanged_text_is_ok() {
    assert_eq!(
        resolve(&binding(3, 5, Some("get"), GET), FILE),
        Resolution::Ok
    );
    assert_eq!(resolve(&binding(3, 5, None, GET), FILE), Resolution::Ok);
}

#[test]
fn lines_inserted_above_move_the_range() {
    let text = format!("// one\n// two\n{FILE}");
    assert_eq!(
        resolve(&binding(3, 5, Some("get"), GET), &text),
        moved(5, 7)
    );
}

#[test]
fn snippet_found_twice_falls_back_to_the_symbol() {
    let text = "// header\nfun get(): Int {\n    return 1\n}\nfun set(): Int {\n    return 1\n}\n";
    let bound = binding(2, 3, Some("set"), &["    return 1", "}"]);
    assert_eq!(resolve(&bound, text), moved(5, 6));
}

#[test]
fn snippet_and_symbol_both_found_twice_is_stale() {
    let text =
        "// header\nfun get(): Int {\n    return 1\n}\nfun get(x: Int): Int {\n    return 1\n}\n";
    let bound = binding(2, 3, Some("get"), &["    return 1", "}"]);
    assert_eq!(
        resolve(&bound, text),
        Resolution::Stale {
            reason: "symbol `get` declared more than once".into()
        }
    );
}

#[test]
fn renamed_symbol_and_changed_snippet_is_stale() {
    let text = "package app\n\nfun fetch(): Int {\n    return 2\n}\n";
    assert!(is_stale(&resolve(&binding(3, 5, Some("get"), GET), text)));
}

#[test]
fn code_changed_in_place_is_stale() {
    let text = "package app\n\nfun get(): Int {\n    return 2\n}\n";
    assert_eq!(
        resolve(&binding(3, 5, Some("get"), GET), text),
        Resolution::Stale {
            reason: "code at the bound lines changed".into()
        }
    );
}

#[test]
fn code_changed_and_moved_follows_the_symbol() {
    let text = "package app\n\n// a\n// b\n// c\nfun get(): Int {\n    return 2\n}\n";
    assert_eq!(resolve(&binding(3, 5, Some("get"), GET), text), moved(6, 8));
}

#[test]
fn missing_file_is_stale() {
    let bound = binding(3, 5, Some("get"), GET);
    assert_eq!(
        resolve_file(&bound, None),
        Resolution::Stale {
            reason: "file not found".into()
        }
    );
    assert_eq!(resolve_file(&bound, Some(FILE)), Resolution::Ok);
    assert!(is_stale(&resolve_read(&bound, Err("permission denied"))));
    assert_eq!(resolve_read(&bound, Ok(FILE)), Resolution::Ok);
}

fn hunk_binding(head: &str) -> HunkBinding {
    HunkBinding {
        pr: json!({"owner": "acme", "repo": "app", "number": 7}),
        head: head.into(),
        hunks: None,
        extra: Extra::new(),
    }
}

#[test]
fn hunk_binding_with_an_old_head_is_stale_and_never_moved() {
    let bound = hunk_binding("0123456789abcdef");
    let resolution = resolve_hunks(&bound, "fedcba9876543210");
    assert!(is_stale(&resolution));
    assert_eq!(resolution.state(), BindingState::Stale);
    assert_eq!(resolve_hunks(&bound, "0123456789abcdef"), Resolution::Ok);
}

#[test]
fn no_snippet_resolves_by_range_and_symbol() {
    // No symbol: the range alone decides.
    assert_eq!(resolve(&binding(3, 5, None, &[]), FILE), Resolution::Ok);
    assert!(is_stale(&resolve(&binding(3, 50, None, &[]), FILE)));
    // The symbol's declaration inside the range.
    assert_eq!(
        resolve(&binding(3, 5, Some("get"), &[]), FILE),
        Resolution::Ok
    );
    // Declared once elsewhere: moved there, keeping the range's length.
    assert_eq!(
        resolve(&binding(1, 2, Some("other"), &[]), FILE),
        moved(7, 8)
    );
    // Not declared anywhere.
    assert!(is_stale(&resolve(&binding(3, 5, Some("gone"), &[]), FILE)));
    // An empty snippet list counts as no snippet.
    let mut empty = binding(3, 5, None, &[]);
    empty.snippet = Some(Vec::new());
    assert_eq!(resolve(&empty, FILE), Resolution::Ok);
}

#[test]
fn no_snippet_with_symbol_declared_twice_uses_the_range() {
    let text = "fun get() {\n}\nfun get(x: Int) {\n}\n";
    assert_eq!(
        resolve(&binding(3, 4, Some("get"), &[]), text),
        Resolution::Ok
    );
    assert!(is_stale(&resolve(&binding(9, 10, Some("get"), &[]), text)));
}

#[test]
fn moved_range_is_cut_at_the_end_of_the_file() {
    let text = "// a\n// b\nfun last() {}\n";
    assert_eq!(
        resolve(&binding(1, 5, Some("last"), &[]), text),
        moved(3, 3)
    );
}

#[test]
fn symbol_matches_whole_words_only() {
    let text = "fun getter() {}\n\nfun get() {}\n";
    assert_eq!(
        resolve(&binding(10, 10, Some("get"), &[]), text),
        moved(3, 3)
    );
    let only_getter = "fun getter() {}\nfun get_all() {}\n";
    assert!(is_stale(&resolve(
        &binding(10, 10, Some("get"), &[]),
        only_getter
    )));
}

#[test]
fn declaration_words_are_whole_words() {
    let javascript = "function get() {}\n";
    assert!(is_stale(&resolve(
        &binding(5, 5, Some("get"), &[]),
        javascript
    )));
    let kotlin = "\nfun get() {}\n";
    assert_eq!(
        resolve(&binding(5, 5, Some("get"), &[]), kotlin),
        moved(2, 2)
    );
    // A call is not a declaration.
    let call = "\nprintln(get())\n";
    assert!(is_stale(&resolve(&binding(5, 5, Some("get"), &[]), call)));
}

#[test]
fn crlf_text_resolves_like_lf() {
    let text = FILE.replace('\n', "\r\n");
    assert_eq!(
        resolve(&binding(3, 5, Some("get"), GET), &text),
        Resolution::Ok
    );
    let shifted = format!("// new\r\n{text}");
    assert_eq!(
        resolve(&binding(3, 5, Some("get"), GET), &shifted),
        moved(4, 6)
    );
    let crlf_snippet = ["fun get(): Int {\r", "    return 1\r", "}\r"];
    assert_eq!(
        resolve(&binding(3, 5, None, &crlf_snippet), FILE),
        Resolution::Ok
    );
}

#[test]
fn trailing_spaces_are_a_difference() {
    let text = FILE.replace("return 1", "return 1  ");
    assert!(is_stale(&resolve(&binding(3, 5, None, GET), &text)));
}

#[test]
fn empty_text_is_stale() {
    assert!(is_stale(&resolve(&binding(3, 5, Some("get"), GET), "")));
    assert!(is_stale(&resolve(&binding(1, 1, None, &[]), "")));
    assert!(is_stale(&resolve(&binding(1, 1, Some("get"), &[]), "")));
}

#[test]
fn snippet_at_the_end_of_the_file_is_found() {
    let text = "// a\n// b\nfun get(): Int {\n    return 1\n}";
    assert_eq!(resolve(&binding(1, 3, None, GET), text), moved(3, 5));
    assert_eq!(resolve(&binding(3, 5, None, GET), text), Resolution::Ok);
}

#[test]
fn range_beyond_the_file_never_panics() {
    // The snippet is still found.
    assert_eq!(resolve(&binding(40, 42, None, GET), FILE), moved(3, 5));
    // Nothing to find it by.
    assert!(is_stale(&resolve(&binding(40, 42, None, &["gone"]), FILE)));
    assert!(is_stale(&resolve(
        &binding(u32::MAX, u32::MAX, None, &[]),
        FILE
    )));
    assert_eq!(
        resolve(&binding(u32::MAX, u32::MAX, Some("get"), &[]), FILE),
        moved(3, 3)
    );
    assert_eq!(
        resolve(&binding(1, u32::MAX, Some("other"), &[]), FILE),
        moved(7, 8)
    );
    // Invalid ranges.
    assert!(is_stale(&resolve(&binding(0, 0, None, &[]), FILE)));
    assert!(is_stale(&resolve(&binding(5, 3, None, &[]), FILE)));
    assert!(is_stale(&resolve(&binding(0, 2, None, &["nope"]), FILE)));
    assert_eq!(resolve(&binding(5, 3, None, GET), FILE), moved(3, 5));
}

#[test]
fn resolution_maps_to_a_binding_state() {
    assert_eq!(Resolution::Ok.state(), BindingState::Ok);
    assert_eq!(moved(1, 2).state(), BindingState::Moved);
    assert_eq!(
        Resolution::Stale { reason: "x".into() }.state(),
        BindingState::Stale
    );
}

#[test]
fn snippet_found_twice_without_symbol_is_stale() {
    let text = "a\nb\nx\na\nb\n";
    assert_eq!(
        resolve(&binding(3, 4, None, &["a", "b"]), text),
        Resolution::Stale {
            reason: "code found more than once".into()
        }
    );
}

#[test]
fn declaration_inside_the_range_with_a_changed_body_is_stale() {
    let text = "// x\n@Composable\nfun get(): Int {\n    return 2\n}\n";
    assert_eq!(
        resolve(&binding(2, 5, Some("get"), ANNOTATED), text),
        Resolution::Stale {
            reason: "code at the bound lines changed".into()
        }
    );
}

#[test]
fn annotated_declaration_shifted_down_is_found_by_the_snippet() {
    let text = "// x\n// y\n// z\n@Composable\nfun get(): Int {\n    return 1\n}\n";
    assert_eq!(
        resolve(&binding(2, 5, Some("get"), ANNOTATED), text),
        moved(4, 7)
    );
}

#[test]
fn declaration_inside_a_range_past_the_end_of_the_file_is_stale() {
    let text = "package app\n\nfun get(): Int {\n    return 2\n";
    assert_eq!(
        resolve(&binding(3, 5, Some("get"), GET), text),
        Resolution::Stale {
            reason: "code at the bound lines changed".into()
        }
    );
}

#[test]
fn move_through_the_symbol_never_starts_before_the_first_line() {
    // The declaration is on line 1, but the snippet puts it second: the move starts at line 1.
    let text = "fun get(): Int {\n    return 2\n}\n// a\n// b\n// c\n// d\n// e\n";
    assert_eq!(
        resolve(&binding(5, 8, Some("get"), ANNOTATED), text),
        moved(1, 4)
    );
}

#[test]
fn move_through_the_symbol_keeps_the_snippet_offset() {
    let text = "// a\n// b\n// c\n// d\n// e\n@Composable\nfun get(): Int {\n    return 2\n}\n";
    assert_eq!(
        resolve(&binding(2, 5, Some("get"), ANNOTATED), text),
        moved(6, 9)
    );
}

#[test]
fn symbol_matches_whole_words_with_unicode_and_underscores() {
    for line in ["fun éget() {", "fun _get() {", "fun get_() {"] {
        let text = format!("// top\n{line}\n}}\n");
        assert_eq!(
            resolve(&binding(1, 1, Some("get"), &["gone"]), &text),
            Resolution::Stale {
                reason: "code and symbol `get` not found".into()
            },
            "{line}"
        );
    }
}

#[test]
fn symbol_with_surrounding_spaces_still_resolves() {
    let text = format!("// one\n{FILE}");
    assert_eq!(
        resolve(&binding(3, 5, Some("  get "), GET), &text),
        moved(4, 6)
    );
    let changed = "// one\npackage app\n\n// c\n// d\nfun get(): Int {\n    return 2\n}\n";
    assert_eq!(
        resolve(&binding(3, 5, Some(" get "), GET), changed),
        moved(6, 8)
    );
}
