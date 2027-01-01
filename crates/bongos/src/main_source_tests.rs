//! The app's start in `main.rs` is four group functions, and the order lives in code (each view's
//! part is required where it starts), not in prose.

const MAIN: &str = include_str!("main.rs");

#[test]
fn main_has_no_prose_ordering_comment() {
    let needle = ["Call", "after"].join(" ");
    assert!(
        !MAIN.contains(&needle),
        "main.rs carries an ordering comment; require the part in code instead"
    );
}

#[test]
fn main_defines_the_four_start_groups() {
    for group in [
        "fn init_core(",
        "fn init_services_and_engines(",
        "fn init_extensions(",
        "fn init_ui(",
    ] {
        assert!(MAIN.contains(group), "main.rs no longer defines {group}");
    }
}

#[test]
fn the_start_groups_run_in_order_from_the_app_run_closure() {
    let run = MAIN
        .find("app.run(move |cx| {")
        .expect("main starts the app with a run closure");
    let mut at = run;
    for call in [
        "init_core(",
        "init_services_and_engines(",
        "init_extensions(",
        "init_ui(",
    ] {
        let found = MAIN[at..]
            .find(call)
            .unwrap_or_else(|| panic!("the run closure no longer calls {call} in order"));
        at += found + call.len();
    }
}
