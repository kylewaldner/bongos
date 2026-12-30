use crate::{Secret, SecretKind, clean_message};
use proptest::prelude::*;

struct TestKey;

impl SecretKind for TestKey {
    const MARKER: &'static str = "[hidden]";
    const DEBUG: &'static str = "TestKey(..)";
    const PATTERNS: &'static [&'static str] = &["pre_[A-Za-z0-9_-]*"];
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] = &["post_[A-Za-z0-9_-]*"];
}

struct Plain;

impl SecretKind for Plain {
    const MARKER: &'static str = "[x]";
    const DEBUG: &'static str = "Plain";
    const PATTERNS: &'static [&'static str] = &[];
    const PATTERNS_AFTER_CONTROL: &'static [&'static str] = &[];
}

fn key(text: &str) -> Secret<TestKey> {
    Secret::new(text).expect("a non-empty secret")
}

#[derive(Debug)]
struct Holder {
    #[allow(dead_code)]
    secret: Secret<TestKey>,
}

#[test]
fn secret_trims_and_rejects_empty() {
    assert_eq!(key("  abc123 \n").expose(), "abc123");
    assert!(Secret::<TestKey>::new("").is_none());
    assert!(Secret::<TestKey>::new(" \t\n ").is_none());
}

#[test]
fn secret_debug_prints_the_kind_text_only() {
    let secret = key("topsecret");
    assert_eq!(format!("{secret:?}"), "TestKey(..)");
    let holder = Holder { secret };
    let shown = format!("{holder:?}");
    assert!(shown.contains("TestKey(..)"));
    assert!(!shown.contains("topsecret"));
}

#[test]
fn secret_header_value_is_sensitive() {
    let value = key("abc").header_value().expect("a header value");
    assert!(value.is_sensitive());
    assert_eq!(value.to_str().ok(), Some("abc"));
    assert!(key("ab\ncd").header_value().is_none());
}

#[test]
fn secret_redactor_hides_value_and_patterns() {
    let redactor = key("topsecret").redactor();
    let out = redactor.redact_str("a topsecret b pre_Ab-1 c post_zz");
    assert_eq!(out, "a [hidden] b [hidden] c post_zz");
}

#[test]
fn secret_kind_without_patterns_redacts_the_value() {
    let secret = Secret::<Plain>::new("abc").expect("secret");
    assert_eq!(clean_message("x abc y", &secret, 100), "x [x] y");
}

#[test]
fn secret_touching_occurrences_give_one_marker() {
    let out = key("abc").redactor().redact_str("abcabc").into_owned();
    assert_eq!(out, "[hidden]");
    let out = key("abc")
        .redactor()
        .redact_str("x abcabcabc y")
        .into_owned();
    assert_eq!(out, "x [hidden] y");
}

#[test]
fn clean_message_runs_its_steps_in_order() {
    let secret = key("topsecret");
    // Step 1 hides the value, step 2 turns the newline into a space, step 3 hides the key.
    assert_eq!(
        clean_message("topsecret\nok post_a1", &secret, 100),
        "[hidden] ok [hidden]"
    );
    // A control character inside a after-control key is a space by step 3, so the key ends there.
    assert_eq!(clean_message("post_ab\u{7}cd", &secret, 100), "[hidden] cd");
    // Control characters in a value are not a match for step 1 only when they split it.
    assert_eq!(clean_message("top\u{0}secret", &secret, 100), "top secret");
}

#[test]
fn clean_message_cuts_to_chars_not_bytes() {
    let secret = key("topsecret");
    assert_eq!(clean_message("héllo wörld", &secret, 4), "héll");
    assert_eq!(clean_message("日本語日本語", &secret, 3), "日本語");
    assert_eq!(clean_message("abc", &secret, 0), "");
    // The cut comes after redaction: a marker is cut as text, the value never shows.
    assert_eq!(clean_message("topsecret tail", &secret, 3), "[hi");
}

proptest! {
    #[test]
    fn secret_redactor_matches_str_replace(
        value in "[A-Za-z0-9_-]{4,12}",
        parts in proptest::collection::vec("[ .,:;!?]{1,3}[a-z]{0,6}", 1..5),
    ) {
        prop_assume!(!value.starts_with("pre_"));
        let secret = key(&value);
        // Parts start with a separator, so occurrences of the value never touch each other.
        let text = parts.iter().map(|part| format!("{part}{value}")).collect::<String>();
        prop_assume!(!text.contains("pre_"));
        let expected = text.replace(&value, TestKey::MARKER);
        prop_assert_eq!(secret.redactor().redact_str(&text).into_owned(), expected);
    }
}
