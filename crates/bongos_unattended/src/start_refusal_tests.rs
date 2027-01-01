use bongos_workflow::{OnRefusal, StartRefusalPolicy};
use bongos_workflow_model::record::RunToml;
use bongos_workflow_model::{Failure, FailureReason};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

fn run() -> RunToml {
    RunToml::parse(
        r#"
schema = 1
id = "0190a0a0-0000-7000-8000-000000000001"
workflow = "single"
layer = "shipped"
task_id = "leaf"
created = "2026-01-01T00:00:00Z"
started_by = "person"
"#,
    )
    .unwrap()
}

fn refusal() -> Failure {
    Failure::new(
        FailureReason::ProfileVerifyFailed,
        None,
        "drive 'fast' is not mounted",
    )
}

fn set_enabled(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(on);
            });
        });
    });
}

#[gpui::test]
fn a_refused_start_waits_only_while_unattended_runs_are_on(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        // With no policy set a refused start ends.
        assert_eq!(
            StartRefusalPolicy::choose(&run(), &refusal(), cx),
            OnRefusal::End
        );
        <bongos_workflow::WorkflowsSettings as settings::Settings>::register(cx);
        crate::init(cx);
        // The setting is on by default: the start waits.
        assert_eq!(
            StartRefusalPolicy::choose(&run(), &refusal(), cx),
            OnRefusal::Wait
        );
    });
    set_enabled(false, cx);
    cx.update(|cx| {
        assert_eq!(
            StartRefusalPolicy::choose(&run(), &refusal(), cx),
            OnRefusal::End
        );
    });
    set_enabled(true, cx);
    cx.update(|cx| {
        assert_eq!(
            StartRefusalPolicy::choose(&run(), &refusal(), cx),
            OnRefusal::Wait
        );
    });
}
