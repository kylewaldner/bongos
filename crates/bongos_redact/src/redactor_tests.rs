use std::borrow::Cow;

use regex::Regex;
use serde_json::json;

use crate::cases::Kind;
use crate::check::{check_patterns, check_values, run_table};
use crate::walk::toml_document_strings;
use crate::{DEFAULT_MARKER, Keys, Redactor, SecretValue};

fn values(values: &[&str]) -> Redactor {
    Redactor::new(values.iter().map(|value| SecretValue::new(*value)))
}

fn pattern(pattern: &str) -> Regex {
    Regex::new(pattern).unwrap()
}

fn of_case(case: &crate::cases::Case) -> Redactor {
    values(case.values).with_patterns(case.patterns.iter().map(|p| pattern(p)))
}

#[test]
fn the_redactor_passes_every_values_and_patterns_case() {
    run_table(Kind::Values, |case| {
        of_case(case).redact_str(case.text).into_owned()
    });
    run_table(Kind::Patterns, |case| {
        of_case(case).redact_str(case.text).into_owned()
    });
    check_values(|secrets, text| {
        Redactor::new(secrets.iter().cloned())
            .redact_str(text)
            .into_owned()
    });
    check_patterns(|patterns, text| {
        Redactor::default()
            .with_patterns(patterns.iter().map(|p| pattern(p)))
            .redact_str(text)
            .into_owned()
    });
}

#[test]
fn redact_str_borrows_exactly_when_nothing_matched() {
    let redactor = values(&["hunter2"]).with_patterns([pattern("tok_[a-z]{4}")]);
    assert!(matches!(
        redactor.redact_str("nothing here"),
        Cow::Borrowed(_)
    ));
    assert!(matches!(
        Redactor::default().redact_str("a b"),
        Cow::Borrowed(_)
    ));
    assert!(matches!(values(&[""]).redact_str("a b"), Cow::Borrowed(_)));
    let owned = redactor.redact_str("use hunter2 now");
    assert!(matches!(owned, Cow::Owned(_)));
    assert_eq!(owned, "use <secret> now");
    assert!(matches!(redactor.redact_str("tok_abcd"), Cow::Owned(_)));
}

#[test]
fn substring_and_overlapping_values_leave_no_tail_in_either_order() {
    for given in [["abc", "abcdef"], ["abcdef", "abc"]] {
        assert_eq!(
            values(&given).redact_str("x abcdef y").as_ref(),
            "x <secret> y"
        );
    }
    for given in [["ab", "bcdef"], ["bcdef", "ab"]] {
        assert_eq!(values(&given).redact_str("xabcdefx").as_ref(), "x<secret>x");
    }
    assert_eq!(
        values(&["abc"])
            .with_marker("[hidden]")
            .redact_str("abc")
            .as_ref(),
        "[hidden]"
    );
}

#[test]
fn values_and_pattern_matches_merge_into_one_marker() {
    let redactor = values(&["abc"]).with_patterns([pattern("cd[0-9]")]);
    assert_eq!(redactor.redact_str("a abcd1 b").as_ref(), "a <secret> b");
    // Touching spans merge too.
    assert_eq!(redactor.redact_str("abccd1").as_ref(), "<secret>");
    // An empty match is dropped: only the real match is replaced.
    let empty = Redactor::default().with_patterns([pattern("x*")]);
    assert!(matches!(empty.redact_str("abc"), Cow::Borrowed("abc")));
    assert_eq!(empty.redact_str("axxb").as_ref(), "a<secret>b");
    assert_eq!(empty.spans("axxb"), vec![1..3]);
}

#[test]
fn json_and_toml_output_parses_and_keys_follow_the_choice() {
    let redactor = values(&["hunter2"]);
    let source = json!({"hunter2": ["use hunter2", 7, true, null], "n": {"k": "hunter2"}});
    let mut kept = source.clone();
    redactor.redact_json(&mut kept, Keys::Keep);
    assert_eq!(
        kept,
        json!({"hunter2": ["use <secret>", 7, true, null], "n": {"k": "<secret>"}})
    );
    let mut redacted = source;
    redactor.redact_json(&mut redacted, Keys::Redact);
    assert_eq!(
        redacted,
        json!({"<secret>": ["use <secret>", 7, true, null], "n": {"k": "<secret>"}})
    );
    assert!(serde_json::from_str::<serde_json::Value>(&redacted.to_string()).is_ok());

    let source: toml::Value = toml::from_str(
        "hunter2 = \"use hunter2\"\nn = 7\nok = true\n[t]\nl = [\"hunter2\", 1.5]\n",
    )
    .unwrap();
    let mut kept = source.clone();
    redactor.redact_toml(&mut kept, Keys::Keep);
    assert_eq!(
        kept,
        toml::from_str::<toml::Value>(
            "hunter2 = \"use <secret>\"\nn = 7\nok = true\n[t]\nl = [\"<secret>\", 1.5]\n"
        )
        .unwrap()
    );
    let mut redacted = source;
    redactor.redact_toml(&mut redacted, Keys::Redact);
    let text = toml::to_string(&redacted).unwrap();
    assert!(!text.contains("hunter2"), "{text}");
    assert!(toml::from_str::<toml::Value>(&text).is_ok());
    assert_eq!(redacted["<secret>"].as_str(), Some("use <secret>"));
    assert_eq!(redacted["n"].as_integer(), Some(7));
    assert_eq!(redacted["ok"].as_bool(), Some(true));
}

#[test]
fn debug_shows_counts_and_never_a_value() {
    let redactor = values(&["hunter2-needle"]).with_patterns([pattern("needle-[0-9]+")]);
    let shown = format!("{redactor:?}");
    assert_eq!(
        shown,
        "Redactor { values: 1, patterns: 1, heuristics: false }"
    );
    assert!(!shown.contains("hunter2") && !shown.contains("needle"));
    let secret = SecretValue::new("hunter2-needle");
    assert_eq!(
        format!("{secret:?}{secret}"),
        "<secret value><secret value>"
    );
    assert_eq!(
        format!("{:?}", Redactor::default()),
        "Redactor { values: 0, patterns: 0, heuristics: false }"
    );
}

#[test]
fn equality_compares_values_marker_and_patterns() {
    let make = || values(&["a", "b"]).with_patterns([pattern("x+"), pattern("y")]);
    assert_eq!(make(), make());
    // Order of the values and a repeated value do not matter; the stored forms do.
    assert_eq!(values(&["b", "a", "a"]), values(&["a", "b"]));
    assert_ne!(values(&["a"]), values(&["b"]));
    assert_ne!(make().with_marker("[x]"), make());
    assert_eq!(make().with_marker(DEFAULT_MARKER), make());
    assert_eq!(make().with_marker("[x]"), make().with_marker("[x]"));
    assert_ne!(
        make(),
        values(&["a", "b"]).with_patterns([pattern("x+"), pattern("z")])
    );
    // Patterns compare in order.
    assert_ne!(
        values(&[]).with_patterns([pattern("x"), pattern("y")]),
        values(&[]).with_patterns([pattern("y"), pattern("x")])
    );
    assert_ne!(make(), values(&["a", "b"]));
    assert_eq!(Redactor::default(), values(&[""]));
}

#[test]
fn a_secret_split_across_an_escape_is_caught_in_a_toml_document() {
    let redactor = values(&["ABC", "K9q\"Zx\\Vb"]);
    let document = "id = \"run-7\"\nn = 3\n# no quote here\nsplit = \"A\\u0042C and \\u004Bx\"\nquoted = \"K9q\\\"Zx\\\\Vb\"\n";
    let redacted = redactor.redact_toml_document(document);
    assert_eq!(
        redacted,
        "id = \"run-7\"\nn = 3\n# no quote here\nsplit = \"<secret> and Kx\"\nquoted = \"<secret>\"\n"
    );
    let parsed: toml::Table = toml::from_str(&redacted).unwrap();
    assert_eq!(parsed["split"].as_str(), Some("<secret> and Kx"));
    assert_eq!(parsed["quoted"].as_str(), Some("<secret>"));
    // The walk takes any function, and escapes what it returns.
    let shouted = toml_document_strings("a = \"b\\nc\"\n", &|text| format!("{text}\"!"));
    assert_eq!(shouted, "a = \"b\\nc\\\"!\"\n");
    assert!(toml::from_str::<toml::Table>(&shouted).is_ok());
    // An empty redactor leaves the document as it stands.
    let odd = "a = \"\\q\"";
    assert_eq!(Redactor::default().redact_toml_document(odd), odd);
}
