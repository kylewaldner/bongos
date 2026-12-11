use crate::id::BlockId;
use crate::placeholder::{PLACEHOLDER_SCHEME, parse_placeholder, placeholder_link};

fn id() -> BlockId {
    "3c4d5e6f3c4d4e6f8c4d5e6f7a8b9c0d".parse().unwrap()
}

#[test]
fn the_link_has_the_documented_shape() {
    assert_eq!(
        placeholder_link("callout", "Heads up", &id()),
        "[Notion callout: Heads up (kept as is)](notion-block:3c4d5e6f3c4d4e6f8c4d5e6f7a8b9c0d)"
    );
    assert!(PLACEHOLDER_SCHEME.ends_with(':'));
}

#[test]
fn a_placeholder_round_trips() {
    for (words, label) in [
        ("callout", "Heads up"),
        ("child page", "Sub page"),
        ("synced block", ""),
        ("embed", "a [bracketed] label \\ with a slash"),
        ("bookmark", "ends with a slash \\"),
        ("pdf", "two\nlines"),
        (
            "link preview",
            "](notion-block:00000000000000000000000000000000",
        ),
    ] {
        let link = placeholder_link(words, label, &id());
        assert!(!link.contains('\n'));
        assert_eq!(parse_placeholder(&link), Some(id()), "{link}");
        assert_eq!(parse_placeholder(&format!("  {link}\n")), Some(id()));
    }
}

#[test]
fn only_a_line_that_is_exactly_one_placeholder_parses() {
    let link = placeholder_link("callout", "x", &id());
    assert_eq!(parse_placeholder(""), None);
    assert_eq!(parse_placeholder("plain text"), None);
    assert_eq!(parse_placeholder(&format!("before {link}")), None);
    assert_eq!(parse_placeholder(&format!("{link} after")), None);
    assert_eq!(parse_placeholder(&format!("{link}{link}")), None);
    assert_eq!(parse_placeholder(&format!("{link} {link}")), None);
    assert_eq!(
        parse_placeholder("[Notion callout: x](notion-block:3c4d5e6f3c4d4e6f8c4d5e6f7a8b9c0d)"),
        None
    );
    assert_eq!(
        parse_placeholder("[Notion callout: x (kept as is)](https://example.com/)"),
        None
    );
    assert_eq!(
        parse_placeholder("[Notion callout: x (kept as is)](notion-block:short)"),
        None
    );
}
