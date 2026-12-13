use super::*;

fn c(kind: TitleKind, title: &str) -> (TitleKind, TitleCandidate) {
    (
        kind,
        TitleCandidate {
            title: title.to_string(),
            detail: None,
        },
    )
}

fn titles(ranked: &[RankedTitle]) -> Vec<&str> {
    ranked.iter().map(|r| r.candidate.title.as_str()).collect()
}

#[test]
fn prefers_case_sensitive_prefix() {
    let ranked = rank_titles(
        "Au",
        vec![
            c(TitleKind::Symbol, "auth"),
            c(TitleKind::Symbol, "AuthService"),
        ],
    );
    assert_eq!(titles(&ranked), vec!["AuthService", "auth"]);
}

#[test]
fn then_shorter_then_kind() {
    let ranked = rank_titles(
        "a",
        vec![
            c(TitleKind::Title, "ab"),
            c(TitleKind::Symbol, "abc"),
            c(TitleKind::File, "ab2"),
            c(TitleKind::Symbol, "ab3"),
        ],
    );
    assert_eq!(titles(&ranked), vec!["ab", "ab3", "abc", "ab2"]);
    let ranked = rank_titles(
        "a",
        vec![
            c(TitleKind::Title, "ax"),
            c(TitleKind::File, "ay"),
            c(TitleKind::Symbol, "az"),
        ],
    );
    assert_eq!(titles(&ranked), vec!["az", "ay", "ax"]);
}

#[test]
fn dedupes_keeping_best_kind() {
    let ranked = rank_titles(
        "a",
        vec![c(TitleKind::Title, "abc"), c(TitleKind::Symbol, "abc")],
    );
    assert_eq!(ranked.len(), 1);
    assert_eq!(ranked[0].kind, TitleKind::Symbol);
}

#[test]
fn drops_non_matching() {
    let ranked = rank_titles("a", vec![c(TitleKind::Symbol, "xyz")]);
    assert!(ranked.is_empty());
}

#[test]
fn suffix_rules() {
    assert_eq!(completion_suffix("au", "auth"), Some("th".to_string()));
    assert_eq!(completion_suffix("Au", "auth"), Some("th".to_string()));
    assert_eq!(completion_suffix("auth", "auth"), None);
    assert_eq!(completion_suffix("x", "auth"), None);
}

#[test]
fn unicode_safe() {
    assert_eq!(completion_suffix("é", "école"), Some("cole".to_string()));
    assert_eq!(completion_suffix("日", "日本語"), Some("本語".to_string()));
    assert_eq!(completion_suffix("日本語x", "日本語"), None);
}

#[test]
fn best_completion_picks_top_with_suffix() {
    let cands = vec![c(TitleKind::Title, "auth"), c(TitleKind::Symbol, "authz")];
    assert_eq!(best_completion("auth", cands), Some("z".to_string()));
    assert_eq!(best_completion("", vec![c(TitleKind::Symbol, "a")]), None);
}
