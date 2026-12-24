use crate::hosted_approvals::{UNATTENDED_LINE, Unattended, unattended_approvals, unattended_line};

#[test]
fn no_file_no_table_and_no_key_are_off_without_a_problem() {
    let off = Unattended::default();
    assert_eq!(unattended_approvals(None), off);
    assert_eq!(unattended_approvals(Some("")), off);
    assert_eq!(unattended_approvals(Some("schema = 1\n")), off);
    assert_eq!(unattended_approvals(Some("[approvals]\n")), off);
    assert_eq!(unattended_approvals(Some("[approvals]\nother = 1\n")), off);
}

#[test]
fn true_is_on_and_false_is_off() {
    let found = unattended_approvals(Some("schema = 1\n[approvals]\nunattended = true\n"));
    assert_eq!(
        found,
        Unattended {
            on: true,
            problem: None
        }
    );
    let found = unattended_approvals(Some("[approvals]\nunattended = false\n"));
    assert_eq!(found, Unattended::default());
}

#[test]
fn a_value_that_is_not_a_boolean_is_off_with_a_problem() {
    for text in [
        "[approvals]\nunattended = \"true\"\n",
        "[approvals]\nunattended = 1\n",
        "approvals = 3\n",
    ] {
        let found = unattended_approvals(Some(text));
        assert!(!found.on, "{text}");
        assert!(found.problem.is_some(), "{text}");
    }
}

#[test]
fn text_that_is_not_toml_is_off_with_a_problem() {
    let found = unattended_approvals(Some("[approvals\nunattended = true\n"));
    assert!(!found.on);
    assert!(found.problem.unwrap().contains("not valid TOML"));
}

#[test]
fn the_line_names_the_eight_character_commit() {
    let line = unattended_line("0123456789abcdef0123");
    assert!(line.starts_with(UNATTENDED_LINE), "{line}");
    assert_eq!(
        line,
        "approved automatically: unattended approvals (definitions/github/github.toml at 01234567)"
    );
    assert!(unattended_line("abc").ends_with("at abc)"));
}
