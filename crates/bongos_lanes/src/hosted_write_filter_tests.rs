//! The hosted job's write filter over the job's scrub.

use bongos_hosted::scrub::Scrub;
use bongos_workflow::project_writes::{HostedWriteFilter, write_filter};
use gpui::TestAppContext;

use crate::hosted_write_filter::{ScrubWriteFilter, install};

const TOKEN: &str = "ghp_4c1d-hosted-write-token";
const PRIVATE: &str = "acme/private-plans";
const HOST: &str = "acme/public-workflows";

fn scrub() -> Scrub {
    Scrub::for_project(
        [TOKEN],
        Some(PRIVATE),
        &[("workflows", "https://github.com/acme/public-workflows")],
        Some("workflows"),
    )
}

#[test]
fn document_content_loses_its_secrets_but_keeps_its_repositories() {
    let filter = ScrubWriteFilter::new(scrub());
    let content = format!("push {PRIVATE} with {TOKEN}, then {HOST}\n");
    assert_eq!(
        filter.document_content(content),
        format!("push {PRIVATE} with <secret>, then {HOST}\n")
    );
}

#[test]
fn text_about_a_write_loses_its_secrets_and_private_repositories() {
    let filter = ScrubWriteFilter::new(scrub());
    let text = filter.text(&format!(
        "<document 1>: landing on https://github.com/{PRIVATE} with {TOKEN} failed"
    ));
    assert!(!text.contains(TOKEN), "{text}");
    assert!(!text.contains("private-plans"), "{text}");
    assert!(text.contains("<secret>"), "{text}");
    assert!(text.contains("<repository 1>"), "{text}");
    assert!(text.starts_with("<document 1>: "), "{text}");
    assert_eq!(filter.document_label(3), "<document 3>");
}

#[gpui::test]
fn install_sets_the_filter_of_the_process(cx: &mut TestAppContext) {
    assert!(cx.update(|cx| write_filter(cx)).is_none());
    cx.update(|cx| install(scrub(), cx));
    let filter = cx.update(|cx| write_filter(cx)).expect("a filter");
    assert_eq!(filter.document_content(format!("x {TOKEN}")), "x <secret>");
}

#[gpui::test]
fn install_sets_the_item_scrub_of_secrets_only(cx: &mut TestAppContext) {
    use crate::hosted_write_filter::{item_scrub, item_scrub_slot};
    assert!(cx.update(|cx| item_scrub(cx)).is_none());
    // A slot taken before `install` sees what it sets.
    let slot = cx.update(|cx| item_scrub_slot(cx));
    assert!(slot.get().is_none());
    cx.update(|cx| install(scrub(), cx));
    let scrub = cx.update(|cx| item_scrub(cx)).expect("an item scrub");
    assert_eq!(
        scrub.text(&format!("{PRIVATE} {TOKEN} {HOST}")),
        format!("{PRIVATE} <secret> {HOST}")
    );
    assert_eq!(scrub.text("<secret>"), "<secret>");
    assert!(slot.get().is_some());
}

#[gpui::test]
fn install_tells_the_observers_after_the_slot_is_set(cx: &mut TestAppContext) {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::hosted_write_filter::{item_scrub, on_item_scrub};
    let told = Rc::new(Cell::new(0));
    let saw_slot = Rc::new(Cell::new(false));
    cx.update(|cx| {
        let (told, saw_slot) = (told.clone(), saw_slot.clone());
        on_item_scrub(
            Rc::new(move |scrub, cx| {
                told.set(told.get() + 1);
                saw_slot.set(item_scrub(cx).is_some() && scrub.text("x") == "x");
                told.get() < 2
            }),
            cx,
        );
    });
    cx.update(|cx| install(scrub(), cx));
    cx.update(|cx| install(scrub(), cx));
    // The second answer was false: a third install does not tell it again.
    cx.update(|cx| install(scrub(), cx));
    assert_eq!(told.get(), 2);
    assert!(saw_slot.get());
}
