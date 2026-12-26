//! The attach allowlist against the actions this build registers: every allowed name is a real
//! action, no registered action the classifier forbids is allowed, and an allowed name this build
//! does not register is left out of the runnable list and refused.

use bongos_attach_model::allowlist::{
    ALLOWED, check_runnable, forbidden, is_allowed, refusal, runnable,
};
use gpui::TestAppContext;

use super::tests::init_keymap_test;

fn registered_names(cx: &mut TestAppContext) -> Vec<&'static str> {
    init_keymap_test(cx);
    cx.update(|cx| cx.all_action_names().to_vec())
}

#[gpui::test]
async fn every_allowed_name_is_a_registered_action(cx: &mut TestAppContext) {
    let registered = registered_names(cx);
    assert!(registered.len() > 100, "only {} actions", registered.len());
    for name in ALLOWED {
        assert!(registered.contains(name), "{name} is not registered");
        cx.update(|cx| assert!(cx.build_action(name, None).is_ok(), "{name} does not build"));
    }
    assert_eq!(runnable(registered.iter().copied()), ALLOWED);
}

#[gpui::test]
async fn no_forbidden_registered_action_is_allowed(cx: &mut TestAppContext) {
    let registered = registered_names(cx);
    let flagged: Vec<&str> = registered
        .iter()
        .copied()
        .filter(|name| forbidden(name).is_some())
        .collect();
    assert!(
        !flagged.is_empty(),
        "the classifier flags no registered action"
    );
    for name in &flagged {
        assert!(!ALLOWED.contains(name), "{name} is forbidden and allowed");
        assert!(!is_allowed(name), "{name}");
        assert_eq!(
            check_runnable(name, registered.iter().copied()),
            Err(refusal(name))
        );
    }
}

#[gpui::test]
async fn an_allowed_name_missing_from_the_build_is_omitted_and_refused(cx: &mut TestAppContext) {
    let registered = registered_names(cx);
    let missing = ALLOWED[0];
    let without: Vec<&str> = registered
        .iter()
        .copied()
        .filter(|name| *name != missing)
        .collect();
    let names = runnable(without.iter().copied());
    assert!(!names.contains(&missing));
    assert_eq!(names, &ALLOWED[1..]);
    assert_eq!(
        check_runnable(missing, without.iter().copied()),
        Err(format!("{missing} is not on the attach allowlist"))
    );
    for name in &ALLOWED[1..] {
        assert_eq!(check_runnable(name, without.iter().copied()), Ok(*name));
    }
}
