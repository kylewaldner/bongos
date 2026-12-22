use crate::flaky::{Registry, parse, signature};

const FULL: &str = r#"version = 1

[registry]
queue = "fixes"

[[test]]
check = "unit"
key = "crate::a::slow"
group = "timing"
first_seen = "first run"
evidence = ["run 1", "run 2"]
item = "FIX-1"

[[test]]
check = "unit"
key = "crate::b"

[[test]]
check = "smoke"
key = "crate::a::slow"
"#;

fn lines(text: &str) -> (Registry, Vec<usize>) {
    let (registry, findings) = parse(text);
    assert!(findings.iter().all(|f| f.is_error()));
    (registry, findings.iter().map(|f| f.line.unwrap()).collect())
}

#[test]
fn a_full_file_parses() {
    let (registry, findings) = parse(FULL);
    assert!(findings.is_empty(), "{findings:?}");
    assert_eq!(registry.queue, "fixes");
    assert_eq!(registry.tests.len(), 3);
    let first = &registry.tests[0];
    assert_eq!(first.group.as_deref(), Some("timing"));
    assert_eq!(first.first_seen.as_deref(), Some("first run"));
    assert_eq!(first.evidence, ["run 1", "run 2"]);
    assert_eq!(first.item.as_deref(), Some("FIX-1"));
    assert_eq!(first.line, 6);
    assert!(registry.tests[1].evidence.is_empty());
    assert_eq!(registry.tests[1].group, None);
}

#[test]
fn a_missing_queue_is_refused() {
    let (_, found) = lines("version = 1\n\n[registry]\n\n[[test]]\ncheck = \"a\"\nkey = \"b\"\n");
    assert_eq!(found, [3]);
}

#[test]
fn an_unknown_key_is_refused_at_its_line() {
    let text = "version = 1\n[registry]\nqueue = \"fixes\"\n[[test]]\ncheck = \"a\"\nkey = \"b\"\nbogus = 1\n";
    let (_, found) = lines(text);
    assert_eq!(found, [7]);
}

#[test]
fn a_duplicate_is_refused_at_the_second() {
    let text = "version = 1\n[registry]\nqueue = \"q\"\n[[test]]\ncheck = \"a\"\nkey = \"b\"\n\n[[test]]\ncheck = \"a\"\nkey = \"b\"\n";
    let (registry, found) = lines(text);
    assert_eq!(found, [8]);
    assert_eq!(registry.tests.len(), 1);
}

#[test]
fn a_key_with_a_line_break_is_refused() {
    let text = "version = 1\n[registry]\nqueue = \"q\"\n[[test]]\ncheck = \"a\"\nkey = \"b\\nc\"\n";
    let (registry, found) = lines(text);
    assert_eq!(found, [6]);
    assert!(registry.tests.is_empty());
}

#[test]
fn version_two_is_refused() {
    let text = "version = 2\n[registry]\nqueue = \"q\"\n";
    let (_, found) = lines(text);
    assert_eq!(found, [1]);
}

#[test]
fn text_that_is_not_toml_gives_an_empty_registry() {
    let (registry, findings) = parse("version = \n");
    assert_eq!(registry, Registry::default());
    assert_eq!(findings.len(), 1);
    assert!(findings[0].line.is_some());
}

#[test]
fn lookup_matches_only_byte_equal_strings() {
    let (registry, _) = parse(FULL);
    assert!(registry.lookup("unit", "crate::b").is_some());
    assert!(registry.lookup("unit", "crate::b ").is_none());
    assert!(registry.lookup("unit", "Crate::b").is_none());
    assert!(registry.lookup("unit", "crate::").is_none());
    assert!(registry.lookup("Unit", "crate::b").is_none());
}

#[test]
fn the_same_key_under_two_checks_is_two_entries() {
    let (registry, _) = parse(FULL);
    let unit = registry.lookup("unit", "crate::a::slow").unwrap();
    let smoke = registry.lookup("smoke", "crate::a::slow").unwrap();
    assert_ne!(unit.line, smoke.line);
}

#[test]
fn the_signature_is_stable_and_differs_by_check() {
    let sig = signature("unit", "crate::a");
    assert_eq!(sig, signature("unit", "crate::a"));
    assert_ne!(sig, signature("smoke", "crate::a"));
    assert!(sig.starts_with("flaky-"));
    let hex = &sig["flaky-".len()..];
    assert_eq!(hex.len(), 16);
    assert!(hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
    assert_eq!(sig, "flaky-3487bcde75d38385");
}
