//! The picker modal: the host shows the model, typing filters, the arrows move, `Enter` opens the
//! selected pull request and `Esc` or `C-g` close.

use bongos_review_model::PrKey;
use gpui::{BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};

use crate::entry::{self, PickerPurpose};
use crate::entry_tests::{Rig, active_review, key, rig};
use crate::pr_picker::{PrPicker, prompt, task_count_label};

fn keys() -> Vec<PrKey> {
    (1..=4)
        .map(|number| key(&format!("acme/widgets#{number}")))
        .collect()
}

fn open(rig: &Rig, purpose: PickerPurpose, cx: &mut VisualTestContext) -> Option<Entity<PrPicker>> {
    cx.update(|_, cx| crate::pr_picker::init(cx));
    let shown = rig.workspace.update_in(cx, |workspace, window, cx| {
        entry::open_picker(workspace, "l1", &keys(), purpose, window, cx)
    });
    shown?;
    cx.run_until_parked();
    rig.workspace
        .read_with(cx, |workspace, cx| workspace.active_modal::<PrPicker>(cx))
}

fn label(picker: &Entity<PrPicker>, cx: &mut VisualTestContext) -> String {
    picker.read_with(cx, |picker, _| picker.model().position_label())
}

#[gpui::test]
async fn open_picker_shows_the_modal_with_the_model(cx: &mut TestAppContext) {
    let (rig, cx) = rig(false, cx).await;
    let picker = open(&rig, PickerPurpose::Switch, cx).expect("the picker is shown");
    assert_eq!(label(&picker, cx), "1/4");
    picker.read_with(cx, |picker, _| {
        assert_eq!(picker.model().task_id(), "l1");
        assert_eq!(picker.purpose(), PickerPurpose::Switch);
    });
    assert_eq!(prompt(PickerPurpose::Switch), "Switch PR:");
    assert_eq!(task_count_label(4), "task has 4 PRs");
    assert_eq!(task_count_label(1), "task has 1 PR");
}

#[gpui::test]
async fn rows_carry_a_checks_label_when_fetched(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    let session = rig.setup.session(cx);
    let data = crate::entry_tests::stacked(&rig.head);
    session.update(cx, |session, cx| session.set_data_for_test(data, cx));
    let model = cx.update(|_, cx| {
        entry::picker_model(
            "l1",
            &[key("acme/widgets#1"), key("acme/widgets#2")],
            std::time::SystemTime::now(),
            cx,
        )
    });
    let items = model.items();
    assert_eq!(items[0].checks, None);
    assert_eq!(items[0].checks_label, "");
    assert!(items[1].checks.is_some());
    assert_eq!(items[1].checks_label, "checks 5/6");
}

#[gpui::test]
async fn typing_filters_and_the_count_updates(cx: &mut TestAppContext) {
    let (rig, cx) = rig(false, cx).await;
    let picker = open(&rig, PickerPurpose::Start, cx).expect("the picker is shown");
    cx.simulate_input("#3");
    assert_eq!(label(&picker, cx), "1/1");
    cx.simulate_keystrokes("backspace backspace");
    // The pull request that was selected stays selected.
    assert_eq!(label(&picker, cx), "3/4");
    cx.simulate_keystrokes("down");
    assert_eq!(label(&picker, cx), "4/4");
    cx.simulate_keystrokes("up up");
    assert_eq!(label(&picker, cx), "2/4");
}

#[gpui::test]
async fn enter_opens_the_selected_pull_request(cx: &mut TestAppContext) {
    let (rig, cx) = rig(true, cx).await;
    crate::entry_tests::give_result(
        &rig,
        "[result]\nkind = \"prs\"\nurls = [\"https://github.com/acme/widgets/pull/1\", \
         \"https://github.com/acme/widgets/pull/2\", \"https://github.com/acme/widgets/pull/3\", \
         \"https://github.com/acme/widgets/pull/4\"]",
        cx,
    );
    crate::entry_tests::wait_for_prs(&rig, 4, cx).await;
    let picker = open(&rig, PickerPurpose::Start, cx).expect("the picker is shown");
    cx.simulate_keystrokes("down down");
    cx.simulate_keystrokes("enter");
    cx.run_until_parked();
    let view = active_review(&rig, cx).expect("the tab opened");
    assert_eq!(
        view.read_with(cx, |view, cx| view.key(cx)),
        key("acme/widgets#3")
    );
    let still_open = rig
        .workspace
        .read_with(cx, |workspace, cx| workspace.active_modal::<PrPicker>(cx));
    assert!(still_open.is_none(), "the picker closed");
    drop(picker);
}

#[gpui::test]
async fn escape_and_control_g_close_without_choosing(cx: &mut TestAppContext) {
    let (rig, cx) = rig(false, cx).await;
    open(&rig, PickerPurpose::Start, cx).expect("the picker is shown");
    cx.simulate_keystrokes("escape");
    cx.run_until_parked();
    assert!(
        rig.workspace
            .read_with(cx, |workspace, cx| workspace.active_modal::<PrPicker>(cx))
            .is_none()
    );
    open(&rig, PickerPurpose::Start, cx).expect("the picker is shown again");
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
    assert!(
        rig.workspace
            .read_with(cx, |workspace, cx| workspace.active_modal::<PrPicker>(cx))
            .is_none()
    );
    assert!(active_review(&rig, cx).is_none(), "nothing opened");
}

#[gpui::test]
async fn nothing_shows_while_review_is_off(cx: &mut TestAppContext) {
    let (rig, cx) = rig(false, cx).await;
    cx.update(|_, cx| {
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.review.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    assert!(open(&rig, PickerPurpose::Start, cx).is_none());
}
