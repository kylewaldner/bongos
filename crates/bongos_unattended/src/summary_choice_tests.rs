//! The pre-run summary's `unattended` choice and the project default it reads.

use std::collections::BTreeMap;

use bongos_workflow::{StartPreview, StartRequest, SummaryChoices};
use bongos_workflow_model::{UnattendedChoice, UnattendedSource};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

use crate::project_default::project_unattended;
use crate::summary_choice::{NAME, read};

fn setup(enabled: bool, runs_unattended: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        <bongos_workflow::WorkflowsSettings as settings::Settings>::register(cx);
        crate::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let unattended = content.unattended_runs.get_or_insert_default();
                unattended.enabled = Some(enabled);
                unattended.runs_unattended = Some(runs_unattended);
            });
        });
    });
}

fn preview(toggled: Option<bool>) -> StartPreview {
    StartPreview {
        project_id: Some("project-1".to_string()),
        toggled,
    }
}

#[gpui::test]
fn the_summary_shows_unattended_on_from_the_project_setting(cx: &mut TestAppContext) {
    setup(true, true, cx);
    let line = cx.update(|cx| read(&preview(None), cx)).unwrap().line();
    assert_eq!(line, "unattended: on (project setting)");
}

#[gpui::test]
fn the_unattended_user_default_is_what_a_project_without_a_value_gets(cx: &mut TestAppContext) {
    setup(true, false, cx);
    assert!(!cx.update(|cx| project_unattended("project-1", cx)));
    let line = cx.update(|cx| read(&preview(None), cx)).unwrap().line();
    assert_eq!(line, "unattended: off (project setting)");
}

#[gpui::test]
fn the_summary_shows_nothing_while_unattended_runs_are_off(cx: &mut TestAppContext) {
    setup(false, true, cx);
    assert_eq!(cx.update(|cx| read(&preview(None), cx)), None);
}

#[gpui::test]
fn an_unattended_toggle_writes_the_start_request_with_source_start(cx: &mut TestAppContext) {
    setup(true, true, cx);
    let toggled = BTreeMap::from([(NAME.to_string(), false)]);
    let shown = cx.update(|cx| SummaryChoices::read(Some("project-1"), &toggled, cx));
    assert_eq!(shown[0].1.line(), "unattended: off (your choice)");
    let mut request = StartRequest::new("task");
    cx.update(|cx| SummaryChoices::apply(&toggled, &mut request, cx));
    assert_eq!(
        request.unattended,
        Some(UnattendedChoice {
            value: false,
            source: UnattendedSource::Start,
        })
    );
    let mut untouched = StartRequest::new("task");
    cx.update(|cx| SummaryChoices::apply(&BTreeMap::new(), &mut untouched, cx));
    assert_eq!(untouched.unattended, None);
}
