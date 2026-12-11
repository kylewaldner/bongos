use super::*;

#[test]
fn all_four_combinations() {
    assert_eq!(tab_decision(true, true), TabDecision::AcceptTitle);
    assert_eq!(tab_decision(true, false), TabDecision::AcceptTitle);
    assert_eq!(tab_decision(false, true), TabDecision::AcceptGhost);
    assert_eq!(tab_decision(false, false), TabDecision::Fallthrough);
}

#[test]
fn second_tab_after_title_accept_falls_through() {
    assert_eq!(tab_decision(true, false), TabDecision::AcceptTitle);
    assert_eq!(tab_decision(false, false), TabDecision::Fallthrough);
}

#[test]
fn second_tab_after_title_accept_takes_canvas_ghost() {
    assert_eq!(tab_decision(true, true), TabDecision::AcceptTitle);
    assert_eq!(tab_decision(false, true), TabDecision::AcceptGhost);
}
