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
    // A control character inside an after-control key is a space by step 3, so the key ends there.
    assert_eq!(clean_message("post_ab\u{7}cd", &secret, 100), "[hidden] cd");
    // A control character splitting the value stops step 1 from matching it.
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

#[test]
fn secret_test_kind_patterns_are_valid_regexes() {
    for pattern in TestKey::PATTERNS
        .iter()
        .chain(TestKey::PATTERNS_AFTER_CONTROL)
    {
        regex::Regex::new(pattern).expect("a valid regex");
    }
}

#[test]
fn secret_separated_repeats_of_a_value_match_str_replace() {
    // Separators are outside the token alphabet, so the occurrences never touch or overlap.
    let text = " aaaa ~ aaaa  aaaa ";
    let out = key("aaaa").redactor().redact_str(text).into_owned();
    assert_eq!(out, text.replace("aaaa", TestKey::MARKER));
}

proptest! {
    #[test]
    fn secret_redactor_matches_str_replace(
        value in "[A-Za-z0-9_-]{4,12}",
        seps in proptest::collection::vec("[ ~=+.,:/]{1,4}", 2..6),
    ) {
        prop_assume!(!value.contains("pre_"));
        let secret = key(&value);
        // Separators come from outside the token alphabet and sit between every pair of
        // occurrences, so occurrences never touch or overlap and fillers never spell the value.
        let mut text = String::new();
        for sep in &seps {
            text.push_str(sep);
            text.push_str(&value);
        }
        text.push_str(&seps[0]);
        let expected = text.replace(&value, TestKey::MARKER);
        prop_assert_eq!(secret.redactor().redact_str(&text).into_owned(), expected);
    }
}
