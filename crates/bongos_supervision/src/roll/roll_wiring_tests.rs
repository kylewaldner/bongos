use crate::core::project_reads::log_has_verifying;

#[test]
fn a_verifying_event_is_found_among_other_lines() {
    let log =
        "{\"event\":\"Started\"}\nnot json\n\n{\"event\":\"Verifying\"}\n{\"event\":\"Done\"}\n";
    assert!(log_has_verifying(log));
}

#[test]
fn a_verifying_event_on_an_unterminated_last_line_counts() {
    assert!(log_has_verifying(
        "{\"event\":\"Started\"}\r\n{\"event\":\"Verifying\"}"
    ));
}

#[test]
fn no_verifying_event_is_false() {
    assert!(!log_has_verifying(""));
    assert!(!log_has_verifying(
        "{\"event\":\"Started\"}\n{\"event\":\"Verif"
    ));
}
