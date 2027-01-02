//! The wiring of the hosted setting `approvals.unattended` to the engine: which project's engine
//! switch is on, when it is cleared, the `ask` policy it refuses, and what a hosted run does with
//! the switch on under deferred approvals.

use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_workflow::gate_policy::{FixedGateRules, GateRules};
use bongos_workflow::start_preflight::StartPreflights;
use bongos_workflow::test_world::{World, auto_runner, gates, linked, with_workflow};
use bongos_workflow::{OnRefusal, RunStatus, StartRefusalPolicy, WorkflowsSettings};
use bongos_workflow_model::record::RunToml;
use bongos_workflow_model::{Failure, FailureReason};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::deferred_approvals::{DeferredLog, on_change};
use crate::deferred_approvals_tests::{FakeHalts, FakeSystem, at, blocked_state};
use crate::engine_waits::EngineWaits;
use crate::participant::UnattendedParticipant;
use crate::{
    ASK_CONFLICT, ApprovalsSwitch, apply_approvals_switch, approvals_switch, policy_asks,
    sync_unattended_approvals,
};
use bongos_engine_host::WriterParticipant as _;
use std::rc::Rc;
use std::time::Duration;

const COMMIT: &str = "0123456789abcdef0123";

fn run_toml() -> RunToml {
    RunToml::parse(&format!(
        r#"
schema = 1
id = "0190a0a0-0000-7000-8000-000000000001"
workflow = "single"
layer = "shipped"
task_id = "leaf"
created = "{}"
started_by = "person"
"#,
        at().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
    ))
    .unwrap()
}

const INTERVAL: Duration = Duration::from_secs(60);

fn participant() -> UnattendedParticipant {
    UnattendedParticipant::new(Rc::new(EngineWaits), INTERVAL)
}

fn refused_switch(
    linked: &bongos_workflow::test_world::Linked,
    project: &str,
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        cx.set_global(linked.engine.clone());
        apply_approvals_switch(&linked.engine, project, &ApprovalsSwitch::Refused, cx);
    });
}

fn switched_on(
    linked: &bongos_workflow::test_world::Linked,
    project: &str,
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        cx.set_global(linked.engine.clone());
        let on = ApprovalsSwitch::On(COMMIT.to_string());
        apply_approvals_switch(&linked.engine, project, &on, cx);
    });
    assert_eq!(
        linked.engine.unattended_approvals(project).as_deref(),
        Some(COMMIT)
    );
}

#[gpui::test]
fn a_sync_with_no_open_repository_clears_a_stale_switch(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    switched_on(&linked, "p", cx);
    cx.update(|cx| sync_unattended_approvals("p", cx));
    assert_eq!(linked.engine.unattended_approvals("p"), None);

    // A refused project is cleared the same way: its starts are no longer refused.
    refused_switch(&linked, "p", cx);
    cx.update(|cx| sync_unattended_approvals("p", cx));
    cx.update(|cx| {
        let refused = cx
            .try_global::<crate::Registration>()
            .is_some_and(|registration| registration.refused.contains("p"));
        assert!(!refused);
    });
}

#[gpui::test]
fn a_tick_with_unattended_runs_off_clears_a_stale_switch(cx: &mut TestAppContext) {
    with_settings(cx);
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    cx.update(|cx| {
        crate::UnattendedRunsSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(false);
            });
        });
        assert!(!crate::is_enabled(cx));
    });
    let participant = participant();
    cx.update(|cx| participant.started("p", cx));
    switched_on(&linked, "p", cx);
    cx.executor().advance_clock(INTERVAL);
    cx.run_until_parked();
    assert_eq!(linked.engine.unattended_approvals("p"), None);
}

#[gpui::test]
fn draining_the_writer_clears_the_switch_and_the_refusal(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    let participant = participant();
    switched_on(&linked, "p", cx);
    refused_switch(&linked, "p", cx);
    cx.update(|cx| {
        let refused = cx
            .try_global::<crate::Registration>()
            .is_some_and(|registration| registration.refused.contains("p"));
        assert!(refused);
        participant.drain("p", cx).detach();
        let refused = cx
            .try_global::<crate::Registration>()
            .is_some_and(|registration| registration.refused.contains("p"));
        assert!(!refused);
    });
    assert_eq!(linked.engine.unattended_approvals("p"), None);
}

fn set_ask(on: bool, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .unattended_runs
                    .get_or_insert_default()
                    .unattended
                    .get_or_insert_default()
                    .policy = on.then(|| "ask".to_string());
            });
        });
    });
}

fn with_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        WorkflowsSettings::register(cx);
    });
}

fn commit() -> Option<String> {
    Some(COMMIT.to_string())
}

#[test]
fn the_switch_is_on_only_for_a_deferred_authority_with_the_setting_on() {
    assert_eq!(
        approvals_switch(true, true, false, commit()),
        ApprovalsSwitch::On(COMMIT.to_string())
    );
    // A local authority gives approvals here: the setting changes nothing.
    assert_eq!(
        approvals_switch(false, true, false, commit()),
        ApprovalsSwitch::Off
    );
    assert_eq!(
        approvals_switch(false, true, true, commit()),
        ApprovalsSwitch::Off
    );
    // The setting off (or never read) is as on main, whatever the policy.
    assert_eq!(
        approvals_switch(true, false, false, commit()),
        ApprovalsSwitch::Off
    );
    assert_eq!(
        approvals_switch(true, false, true, commit()),
        ApprovalsSwitch::Off
    );
    // No verified master commit to name: off.
    assert_eq!(
        approvals_switch(true, true, false, None),
        ApprovalsSwitch::Off
    );
    assert_eq!(
        approvals_switch(true, true, true, commit()),
        ApprovalsSwitch::Refused
    );
}

#[gpui::test]
fn the_engine_is_switched_on_for_a_github_project_and_off_for_a_local_one(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    cx.update(|cx| {
        let github = approvals_switch(true, true, false, commit());
        let local = approvals_switch(false, true, false, commit());
        apply_approvals_switch(&linked.engine, "github-project", &github, cx);
        apply_approvals_switch(&linked.engine, "local-project", &local, cx);
    });
    assert_eq!(
        linked
            .engine
            .unattended_approvals("github-project")
            .as_deref(),
        Some(COMMIT)
    );
    assert_eq!(linked.engine.unattended_approvals("local-project"), None);
}

#[gpui::test]
fn the_engine_switch_is_cleared_when_the_setting_goes_off_or_the_authority_changes(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    let on = |linked: &bongos_workflow::test_world::Linked, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let switch = approvals_switch(true, true, false, commit());
            apply_approvals_switch(&linked.engine, "p", &switch, cx);
        });
        assert_eq!(
            linked.engine.unattended_approvals("p").as_deref(),
            Some(COMMIT)
        );
    };
    // The setting goes off.
    on(&linked, cx);
    cx.update(|cx| {
        let switch = approvals_switch(true, false, false, commit());
        apply_approvals_switch(&linked.engine, "p", &switch, cx);
    });
    assert_eq!(linked.engine.unattended_approvals("p"), None);
    // The authority changes to a local one.
    on(&linked, cx);
    cx.update(|cx| {
        let switch = approvals_switch(false, true, false, commit());
        apply_approvals_switch(&linked.engine, "p", &switch, cx);
    });
    assert_eq!(linked.engine.unattended_approvals("p"), None);
}

#[gpui::test]
async fn with_the_ask_policy_the_run_fails_at_start_with_a_reason_naming_both_settings(
    cx: &mut TestAppContext,
) {
    with_settings(cx);
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    cx.update(|cx| {
        assert!(!policy_asks(cx));
        let switch = approvals_switch(true, true, policy_asks(cx), commit());
        apply_approvals_switch(&linked.engine, "p", &switch, cx);
    });
    assert_eq!(
        linked.engine.unattended_approvals("p").as_deref(),
        Some(COMMIT)
    );

    set_ask(true, cx);
    let (refusal, other) = cx.update(|cx| {
        assert!(policy_asks(cx));
        let switch = approvals_switch(true, true, policy_asks(cx), commit());
        assert_eq!(switch, ApprovalsSwitch::Refused);
        apply_approvals_switch(&linked.engine, "p", &switch, cx);
        (
            StartPreflights::check(&"p".to_string(), &run_toml(), cx),
            StartPreflights::check(&"another".to_string(), &run_toml(), cx),
        )
    });
    // The switch stays off, and the run of the project is refused with both settings named.
    assert_eq!(linked.engine.unattended_approvals("p"), None);
    let reason = refusal.await.unwrap_err();
    assert_eq!(reason, ASK_CONFLICT);
    assert!(reason.contains("approvals.unattended"), "{reason}");
    assert!(reason.contains("unattended.policy"), "{reason}");
    // A project this does not name starts as before.
    assert_eq!(other.await, Ok(()));

    // The refusal ends the run (an unattended start refusal otherwise waits on the environment).
    cx.update(|cx| {
        crate::init(cx);
        let failure = Failure::new(
            FailureReason::ProfileVerifyFailed,
            None,
            ASK_CONFLICT.to_string(),
        );
        assert_eq!(
            StartRefusalPolicy::choose(&run_toml(), &failure, cx),
            OnRefusal::End
        );
        let other = Failure::new(FailureReason::ProfileVerifyFailed, None, "drive missing");
        assert_eq!(
            StartRefusalPolicy::choose(&run_toml(), &other, cx),
            OnRefusal::Wait
        );
    });

    // The policy goes back: the project is no longer refused.
    set_ask(false, cx);
    let after = cx.update(|cx| {
        let switch = approvals_switch(true, true, policy_asks(cx), commit());
        apply_approvals_switch(&linked.engine, "p", &switch, cx);
        StartPreflights::check(&"p".to_string(), &run_toml(), cx)
    });
    assert_eq!(after.await, Ok(()));
    assert_eq!(
        linked.engine.unattended_approvals("p").as_deref(),
        Some(COMMIT)
    );
}

fn pending_decision(run: &str) -> Decision {
    Decision {
        id: "d1".to_string(),
        question: "Start work?".to_string(),
        options: vec!["approve".to_string(), "cancel".to_string()],
        default: "approve".to_string(),
        run: run.to_string(),
        node: "work#1".to_string(),
        task: "t2".to_string(),
        at: (at() - chrono::Duration::hours(1)).to_rfc3339(),
        status: DecisionStatus::Pending,
        ..Decision::default()
    }
}

/// With the engine switched on by the wiring, a hosted run's node gate closes at once with its
/// default taken (one pending decision), so deferred approvals do not halt it; a step blocked on
/// the stop list still is halted, and with the setting off the gate asks and halts as on main.
#[gpui::test]
fn a_taken_default_does_not_halt_a_hosted_run_but_a_stop_list_hit_does(cx: &mut TestAppContext) {
    let world = gates::world();
    let linked = linked(&world, auto_runner(), cx);
    let source = FixedGateRules::new(GateRules::Read(Vec::new()));
    linked
        .engine
        .test_lifecycle()
        .runtime_mut()
        .set_gate_rules(Box::new(source.clone()));
    let github = FakeSystem::github();

    // The setting is off: the gate opens and halts the run for a person.
    let asking = linked.start(with_workflow("gatedone"), cx);
    linked.drive(cx);
    assert_eq!(linked.status(&asking), RunStatus::WaitingOnYou);
    assert_eq!(linked.open_gates(&asking).len(), 1);
    let state = linked.engine.read(|view| view.state(&asking)).unwrap();
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = DeferredLog::of_run_dir(dir.path());
    on_change(&github, &asking, &log, &state, &[], &mut halts, at()).unwrap();
    assert_eq!(halts.halts.as_slice(), std::slice::from_ref(&asking));
    linked.engine.test_lifecycle().cancel(&asking).unwrap();
    linked.drive(cx);

    // The setting is on: the wiring switches the engine and the gate closes by policy.
    cx.update(|cx| {
        let switch = approvals_switch(true, true, false, commit());
        apply_approvals_switch(&linked.engine, "p", &switch, cx);
    });
    source.set_unattended(linked.engine.unattended_approvals("p").as_deref());
    let hosted = linked.start(with_workflow("gatedone"), cx);
    linked.drive(cx);
    assert!(linked.open_gates(&hosted).is_empty());
    assert_ne!(linked.status(&hosted), RunStatus::WaitingOnYou);
    let state = linked.engine.read(|view| view.state(&hosted)).unwrap();
    assert!(state.blocked.is_empty());
    assert!(!state.decisions.is_empty(), "a taken default is recorded");
    let dir = TempDir::new().unwrap();
    let mut halts = FakeHalts::default();
    let log = DeferredLog::of_run_dir(dir.path());
    let shown = on_change(
        &github,
        &hosted,
        &log,
        &state,
        &[pending_decision(&hosted)],
        &mut halts,
        at(),
    )
    .unwrap();
    assert_eq!(shown, None);
    assert!(halts.halts.is_empty());
    assert!(log.entries().unwrap().is_empty());

    // A step blocked on the stop list is still halted for a person.
    let mut blocked = state.clone();
    blocked.blocked = blocked_state().blocked;
    on_change(
        &github,
        &hosted,
        &log,
        &blocked,
        &[pending_decision(&hosted)],
        &mut halts,
        at(),
    )
    .unwrap();
    assert_eq!(halts.halts, [hosted]);
}
