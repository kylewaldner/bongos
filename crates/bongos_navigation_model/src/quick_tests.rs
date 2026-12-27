use super::*;

#[test]
fn plain_state_is_empty() {
    let query = QuickQuery::plain();
    assert_eq!(query, QuickQuery::default());
    assert!(query.text.is_empty() && !query.regex && !query.case_sensitive);
    assert!(!query.whole_word && !query.open_buffers && query.dir.is_none());
    assert!(query.include.is_empty() && query.exclude.is_empty());
}

#[test]
fn set_is_idempotent_and_toggle_flips() {
    let mut query = QuickQuery::plain();
    query.set(Mode::WholeWord);
    query.set(Mode::WholeWord);
    assert!(query.whole_word);
    query.toggle(Mode::WholeWord);
    assert!(!query.whole_word);
    query.toggle(Mode::Regex);
    assert!(query.regex);
    query.set(Mode::Include("*.kt".into()));
    query.set(Mode::Include("*.kt".into()));
    assert_eq!(query.include, "*.kt");
    query.toggle(Mode::Include("*.kt".into()));
    assert!(query.include.is_empty());
}

#[test]
fn regex_and_case_sensitive_together() {
    let mut query = QuickQuery::plain();
    query.set(Mode::Regex);
    query.set(Mode::CaseSensitive);
    assert!(query.regex && query.case_sensitive);
    query.toggle(Mode::Regex);
    assert!(!query.regex && query.case_sensitive);
}

#[test]
fn from_prefix_values() {
    assert_eq!(QuickQuery::from_prefix(4), vec![Mode::Regex]);
    assert_eq!(QuickQuery::from_prefix(16), vec![Mode::CaseSensitive]);
    let both = vec![Mode::Regex, Mode::CaseSensitive];
    assert_eq!(QuickQuery::from_prefix(64), both);
    assert_eq!(QuickQuery::from_prefix(256), both);
    assert!(QuickQuery::from_prefix(1).is_empty());
}

#[test]
fn smart_case_rule() {
    let mut query = QuickQuery::plain();
    query.text = "foo".into();
    assert!(!query.case_for_search());
    query.text = "Foo".into();
    assert!(query.case_for_search());
    query.text = "foo".into();
    query.set(Mode::CaseSensitive);
    assert!(query.case_for_search());
}

#[test]
fn prompt_shows_only_set_marks_and_fixed_modal_title() {
    let mut query = QuickQuery::plain();
    assert_eq!(query.prompt(PromptStyle::Minibuffer), "Project search: ");
    query.set(Mode::Regex);
    assert_eq!(
        query.prompt(PromptStyle::Minibuffer),
        "Project search [.*]: "
    );
    query.set(Mode::CaseSensitive);
    query.set(Mode::WholeWord);
    query.open_buffers = true;
    query.dir = Some("src".into());
    query.set(Mode::Include("*.kt".into()));
    query.set(Mode::Exclude("**/*Test.kt".into()));
    assert_eq!(
        query.prompt(PromptStyle::Minibuffer),
        "Project search [.*][Aa][w][buf] in: src include: *.kt exclude: **/*Test.kt: "
    );
    assert_eq!(query.prompt(PromptStyle::Modal), "Project search: ");
}

#[test]
fn serde_round_trip() {
    let mut query = QuickQuery::plain();
    query.text = "Foo".into();
    query.set(Mode::Regex);
    query.dir = Some("src".into());
    query.set(Mode::Exclude("*.md".into()));
    let json = serde_json::to_string(&query).unwrap();
    assert_eq!(serde_json::from_str::<QuickQuery>(&json).unwrap(), query);
}
