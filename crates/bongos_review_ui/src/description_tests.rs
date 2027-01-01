//! Tests of the description fields and the stack list, without a window.

use bongos_review_model::{PrState, RefName, StackEntry, parse_pr_ref};

use crate::description::{Description, dump_description, stack_rows};
use bongos_review::store_fixture::pull_request;

fn entry(number: u64, base: &str, head: &str) -> StackEntry {
    StackEntry {
        key: parse_pr_ref(&format!("acme/widgets#{number}")).unwrap(),
        title: format!("Title {number}"),
        state: PrState::Open,
        base_ref: RefName::new(base).unwrap(),
        head_ref: RefName::new(head).unwrap(),
    }
}

/// `acme/widgets#2` (head `feature`) sits between #1 and #3.
fn stack() -> Vec<StackEntry> {
    vec![
        entry(3, "feature", "invoice-rounding-3"),
        entry(1, "main", "invoice-rounding-1"),
    ]
}

#[test]
fn the_dump_lists_the_description_fields_and_the_stack() {
    let mut pr = pull_request("abc", "invoice-rounding-1");
    pr.labels = vec!["billing".into(), "rounding".into()];
    pr.reviewers = vec!["jonas".into(), "priya".into()];
    pr.linked_issues = vec![377];

    let description = Description::from_data(&pr, &stack());

    assert_eq!(description.stack_label().as_deref(), Some("2 of 3"));
    assert_eq!(
        dump_description(&description),
        "description author: alice\n\
         description labels: billing, rounding\n\
         description reviewers: jonas, priya\n\
         description linked issues: #377\n\
         stack: 2 of 3\n\
         stack row 1: #1 Title 1\n\
         stack row 2: #2 Round invoices half-up (this PR)\n\
         stack row 3: #3 Title 3\n"
    );
}

#[test]
fn stack_rows_are_ordered_bottom_up_and_carry_the_key_a_click_switches_to() {
    let pr = pull_request("abc", "invoice-rounding-1");

    let rows = stack_rows(&pr, &stack());

    let numbers: Vec<u64> = rows.iter().map(|row| row.key.number()).collect();
    assert_eq!(numbers, vec![1, 2, 3]);
    assert_eq!(
        rows.iter().map(|row| row.is_current).collect::<Vec<_>>(),
        vec![false, true, false]
    );
    assert_eq!(rows[0].key, parse_pr_ref("acme/widgets#1").unwrap());
}

#[test]
fn an_unstacked_pull_request_has_no_stack_and_a_cycle_ends() {
    let pr = pull_request("abc", "main");
    let plain = Description::from_data(&pr, &[]);
    assert!(plain.stack.is_empty() && plain.stack_label().is_none());
    assert!(dump_description(&plain).ends_with("stack: none\n"));
    assert!(dump_description(&plain).contains("description labels: none\n"));

    let cyclic = vec![entry(7, "feature", "other"), entry(8, "other", "feature")];
    let rows = stack_rows(&pull_request("abc", "other"), &cyclic);
    assert!(rows.len() <= 3);
}

/// A description is drawn at the editor's font sizes. The font sizes of the removed agent panel,
/// still in an old settings file, change nothing.
#[gpui::test]
fn a_description_uses_the_editor_font_size(cx: &mut gpui::TestAppContext) {
    use gpui::{BorrowAppContext as _, px};
    use settings::SettingsStore;

    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        cx.update_global(|store: &mut SettingsStore, cx| {
            store
                .set_user_settings(
                    r#"{
                        "ui_font_size": 17,
                        "buffer_font_size": 21,
                        "agent_ui_font_size": 30,
                        "agent_buffer_font_size": 9
                    }"#,
                    cx,
                )
                .unwrap();
        });
    });
    let cx = cx.add_empty_window();
    let (body, code) = cx.update(|window, cx| {
        let style = crate::description::description_style(window, cx);
        (
            style.base_text_style.font_size,
            style.code_block.text.font_size,
        )
    });
    assert_eq!(body, px(17.).into());
    assert_eq!(code, Some(px(21.).into()));
}
