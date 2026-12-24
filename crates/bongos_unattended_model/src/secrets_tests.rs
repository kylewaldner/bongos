use crate::secrets::{
    MAX_LOGGED_CHARS, PROJECT_LIST, PatternList, SecretPatterns, UNATTENDED_LIST, redact,
    redact_short,
};

fn patterns(project: &[&str], unattended: &[&str]) -> SecretPatterns {
    let list = |name: &str, items: &[&str]| {
        PatternList::new(
            name,
            &items
                .iter()
                .map(|item| item.to_string())
                .collect::<Vec<_>>(),
        )
    };
    SecretPatterns::compile(&[
        list(PROJECT_LIST, project),
        list(UNATTENDED_LIST, unattended),
    ])
}

#[test]
fn redact_names_the_pattern_and_never_keeps_the_value() {
    let token = format!("ghp_{}", "Zz09".repeat(9));
    let patterns = patterns(
        &["AKIA[0-9A-Z]{16}", "gh[pousr]_[A-Za-z0-9]{36}"],
        &["DEPLOY-[0-9]{6}"],
    );
    let text = format!("push with {token} and DEPLOY-123456, then AKIAABCDEFGHIJKLMNOP");
    let redacted = redact(&text, &patterns);
    assert_eq!(
        redacted,
        "push with [redacted: secret pattern 2 (project_repository.secret_patterns)] and \
         [redacted: secret pattern 1 (unattended.secret_patterns)], then \
         [redacted: secret pattern 1 (project_repository.secret_patterns)]"
    );
    assert!(!redacted.contains(&token));
    assert_eq!(redact("nothing here", &patterns), "nothing here");
}

#[test]
fn overlapping_matches_are_redacted_whole() {
    // The second pattern's match starts inside the first one's and runs past it.
    let patterns = patterns(&["key-[a-z]{4}", "[a-z]{2}SECRETTAIL"], &[]);
    let redacted = redact("key-abcdSECRETTAIL end", &patterns);
    assert_eq!(
        redacted,
        "[redacted: secret pattern 1 (project_repository.secret_patterns)] end"
    );
    assert!(!redacted.contains("SECRET"));
}

#[test]
fn a_pattern_that_does_not_compile_withholds_the_whole_text() {
    let patterns = patterns(&["ok-[0-9]+"], &["("]);
    assert_eq!(
        patterns.invalid(),
        ["secret pattern 1 (unattended.secret_patterns)".to_string()]
    );
    assert_eq!(
        redact("ok-1 and the rest", &patterns),
        "[withheld: secret pattern 1 (unattended.secret_patterns) does not compile]"
    );
}

#[test]
fn a_pattern_matching_no_characters_hides_nothing_and_never_hits() {
    let patterns = patterns(&["x*"], &[]);
    assert_eq!(redact("abc", &patterns), "abc");
    assert!(patterns.first_hit("abc").is_none());
    assert_eq!(
        patterns.first_hit("axxb").map(|hit| hit.name()),
        Some("secret pattern 1 (project_repository.secret_patterns)".to_string())
    );
}

#[test]
fn redact_short_redacts_before_it_cuts() {
    let patterns = patterns(&["SECRET[0-9]{4}"], &[]);
    let text = format!("{}SECRET1234", "a".repeat(MAX_LOGGED_CHARS - 6));
    let short = redact_short(&text, &patterns);
    assert!(!short.contains("SECRET"));
    assert!(short.ends_with('…'));
    assert_eq!(short.chars().count(), MAX_LOGGED_CHARS + 1);
    assert_eq!(redact_short("short", &patterns), "short");
}
