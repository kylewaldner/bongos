use crate::names::{
    NameError, default_from_buffer_name, next_numbered, safe_component, same_name,
    validate_note_name,
};

#[test]
fn accepts_ordinary_names() {
    assert_eq!(validate_note_name("meeting notes"), Ok(()));
    assert_eq!(validate_note_name("a.b"), Ok(()));
    assert_eq!(validate_note_name(&"x".repeat(200)), Ok(()));
}

#[test]
fn rejects_empty_and_too_long_names() {
    assert_eq!(validate_note_name(""), Err(NameError::Empty));
    assert_eq!(validate_note_name("  \t"), Err(NameError::Empty));
    assert_eq!(
        validate_note_name(&"x".repeat(201)),
        Err(NameError::TooLong)
    );
}

#[test]
fn rejects_separators_and_reserved_characters() {
    for c in ['/', '\\', '\0', '<', '>', ':', '"', '|', '?', '*', '\n'] {
        let name = format!("a{c}b");
        assert_eq!(
            validate_note_name(&name),
            Err(NameError::ForbiddenCharacter(c)),
            "{name:?}"
        );
    }
}

#[test]
fn rejects_leading_dots() {
    assert_eq!(validate_note_name(".hidden"), Err(NameError::LeadingDot));
    assert_eq!(validate_note_name("."), Err(NameError::Reserved));
    assert_eq!(validate_note_name(".."), Err(NameError::Reserved));
}

#[test]
fn safe_component_replaces_and_falls_back() {
    assert_eq!(safe_component("a/b"), "a-b");
    assert_eq!(safe_component(".hidden"), "hidden");
    assert_eq!(safe_component(""), "project");
    assert_eq!(safe_component("..."), "project");
}

#[test]
fn next_numbered_finds_the_lowest_gap() {
    let none: [&str; 0] = [];
    assert_eq!(next_numbered("scratch", &none), "scratch-1");
    assert_eq!(
        next_numbered("scratch", &["scratch-1", "scratch-3"]),
        "scratch-2"
    );
    assert_eq!(
        next_numbered("scratch", &["Scratch-1", "scratch-2"]),
        "scratch-3"
    );
}

#[test]
fn starred_names_give_their_inner_name() {
    assert_eq!(default_from_buffer_name("*sql*").as_deref(), Some("sql"));
    assert_eq!(default_from_buffer_name("plain").as_deref(), Some("plain"));
    assert_eq!(default_from_buffer_name("a/b").as_deref(), Some("a-b"));
}

#[test]
fn plain_scratch_buffers_give_none() {
    assert_eq!(default_from_buffer_name("*scratch*"), None);
    assert_eq!(default_from_buffer_name("*scratch-2*"), None);
}

#[test]
fn unusable_buffer_names_give_none() {
    assert_eq!(default_from_buffer_name("***"), None);
    assert_eq!(default_from_buffer_name(""), None);
}

#[test]
fn names_collide_ignoring_case() {
    assert!(same_name("Notes", "nOTES"));
    assert!(same_name("ÄB", "äb"));
    assert!(!same_name("notes", "note"));
}
