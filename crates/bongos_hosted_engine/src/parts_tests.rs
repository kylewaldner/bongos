use std::sync::Arc;

use bongos_hosted_model::SelfHealing;
use bongos_hosted_model::parts::Gate;
use bongos_lanes::github_host::PassQueueNames;
use bongos_lanes::test_support::{FakeRemote, table};
use bongos_pools::hosted_pass::{ItemGiveBackRequest, PassHoldsRequest, PassTriggersRequest};
use bongos_project_repo_model::authority::{EngineId, RetryPolicy};
use gpui::{App, TestAppContext, UpdateGlobal as _};
use settings::SettingsStore;

use crate::parts::{HostedParts, HostedServices};

const NAMES: [&str; 15] = [
    "pass.triggers",
    "pass.holds",
    "pass.item_give_back",
    "pass.queues",
    "pass.watch",
    "healing.stop_sink",
    "healing.stop_triggers",
    "healing.heal_budget",
    "healing.probe",
    "healing.changed_records",
    "job.preflight",
    "job.verify",
    "settings.profile",
    "settings.heal_budgets",
    "settings.fix_queue",
];

/// The inits a writer process runs the hosted command with, in order, over the default settings.
fn production_inits(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        bongos_project_repo::init(cx);
        bongos_workflow::init(cx);
        bongos_checks::init(cx);
        bongos_lanes::init(cx);
        bongos_pools::init(cx);
        bongos_project_profile::init(cx);
        bongos_unattended::init(cx);
        bongos_supervision::init(cx);
        bongos_supervision::init_writer(false, Arc::new(bongos_core::time::FakeClock::new()), cx);
        crate::init(cx);
    });
}

fn set_pools(enabled: bool, cx: &mut App) {
    SettingsStore::update_global(cx, |store, cx| {
        store.update_user_settings(cx, |content| {
            content.pools.get_or_insert_default().enabled = Some(enabled);
        });
    });
}

fn engine() -> EngineId {
    EngineId::new("dispatcher").unwrap()
}

fn holds_request() -> PassHoldsRequest {
    PassHoldsRequest {
        project: "p".to_string(),
        pools_text: String::new(),
    }
}

fn item_give_back_request() -> ItemGiveBackRequest {
    ItemGiveBackRequest {
        project: "p".to_string(),
        engine: engine(),
        state: Arc::new(FakeRemote::default()),
        retry: RetryPolicy::default(),
        self_healing: SelfHealing::default(),
        queues_text: String::new(),
    }
}

fn triggers_request() -> PassTriggersRequest {
    PassTriggersRequest {
        project: "p".to_string(),
        engine: engine(),
        state: Arc::new(FakeRemote::default()),
        retry: RetryPolicy::default(),
        triggers_text: String::new(),
        queues_text: String::new(),
        tasks: Vec::new(),
        repositories: Vec::new(),
        self_healing: SelfHealing::default(),
        unattended_approvals: false,
    }
}

#[test]
fn the_parts_are_named_in_field_order() {
    let names = HostedParts::inert().names();
    assert_eq!(names.len(), 15);
    assert_eq!(names, NAMES);
    assert_eq!(HostedParts::production().names(), NAMES);
}

#[gpui::test]
fn after_the_production_inits_every_part_finds_its_hook(cx: &mut TestAppContext) {
    production_inits(cx);
    cx.update(|cx| {
        let unfound = HostedParts::unfound(cx);
        assert!(
            unfound.is_empty(),
            "these parts find no hook after the production inits: {}",
            unfound.join(", ")
        );
        assert!(cx.has_global::<HostedServices>());
    });
}

#[gpui::test]
fn an_app_with_no_hooks_names_every_hooked_part_as_unfound(cx: &mut TestAppContext) {
    // The trigger, dead-hold and item give-back steps and the healing probe are called directly,
    // so they need no hook.
    let hooked: Vec<&str> = NAMES[3..]
        .iter()
        .copied()
        .filter(|name| *name != "healing.probe")
        .collect();
    cx.update(|cx| assert_eq!(HostedParts::unfound(cx), hooked));
}

#[gpui::test]
fn the_pools_gate_is_read_at_each_call(cx: &mut TestAppContext) {
    production_inits(cx);
    cx.update(|cx| {
        let pass = &HostedServices::get(cx).parts.pass;
        let (triggers, holds, item_give_back) = (
            pass.triggers.clone(),
            pass.holds.clone(),
            pass.item_give_back.clone(),
        );
        assert!(holds(holds_request(), cx).is_on());
        assert!(item_give_back(item_give_back_request(), cx).is_on());

        set_pools(false, cx);
        assert_eq!(
            triggers(triggers_request(), cx).gate(),
            Some(Gate::PoolsOff)
        );
        assert_eq!(holds(holds_request(), cx).gate(), Some(Gate::PoolsOff));
        assert_eq!(
            item_give_back(item_give_back_request(), cx).gate(),
            Some(Gate::PoolsOff)
        );

        set_pools(true, cx);
        assert!(holds(holds_request(), cx).is_on());
        assert!(item_give_back(item_give_back_request(), cx).is_on());
    });
}

/// What each part of `parts` answers in `cx`, for the parts whose answer can be compared.
fn answers(parts: &HostedParts, cx: &mut App) -> Vec<String> {
    let healing = SelfHealing::default();
    vec![
        format!("{:?}", (parts.pass.triggers)(triggers_request(), cx).gate()),
        format!("{:?}", (parts.pass.holds)(holds_request(), cx).gate()),
        format!(
            "{:?}",
            (parts.pass.item_give_back)(item_give_back_request(), cx).gate()
        ),
        format!(
            "{:?}",
            (parts.pass.queues)(&table("schema = 1\n"), &[], &healing, cx)
        ),
        format!(
            "{:?}",
            (parts.pass.watch)(Ok(Default::default()), cx).gate()
        ),
        format!(
            "{:?}",
            (parts.healing.stop_sink)("p", &healing, false, cx).is_some()
        ),
        format!(
            "{:?}",
            (parts.healing.heal_budget)("p", &healing, false, cx).is_some()
        ),
        format!(
            "{:?}",
            (parts.healing.probe)("p", &["run-1".to_string()], cx)
        ),
        format!("{:?}", (parts.healing.changed_records)(cx)),
        format!("{:?}", (parts.job.preflight)("p", cx).gate()),
        format!("{:?}", (parts.job.verify)("p", cx).gate()),
    ]
}

#[gpui::test]
fn inert_parts_give_what_an_app_with_no_hooks_gives(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let inert = answers(&HostedParts::inert(), cx);
        assert_eq!(inert, answers(&HostedParts::production(), cx));
        let no_queues = format!("{:?}", PassQueueNames::default());
        assert_eq!(
            inert,
            [
                "Some(PoolsOff)",
                "Some(PoolsOff)",
                "Some(PoolsOff)",
                no_queues.as_str(),
                "Some(SupervisionOff)",
                "false",
                "false",
                "false",
                "false",
                "Some(NoProfiles)",
                "Some(NoProfiles)",
            ]
        );
        // The observers and the stop triggers of an app with no hooks do nothing.
        (HostedParts::inert().settings.profile)(None, cx);
        (HostedParts::production().settings.fix_queue)(None, cx);
        let _ = (HostedParts::inert().healing.stop_triggers)("p", cx);
    });
}

#[gpui::test]
fn a_second_install_replaces_nothing(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(HostedServices::install(cx));
        assert!(HostedServices::get(cx).watch_once("p"));
        assert!(!HostedServices::install(cx));
        assert!(!HostedServices::get(cx).watch_once("p"));
        assert!(HostedServices::get(cx).watch_once("q"));
    });
}
