use bongos_supervision_model::heal::{PAUSED_KEY, RunSwitch, run_key};

use crate::heal_command::{HealCommand, action_types, apply};
use crate::heal_coordinator_tests::{Fixture, facts};
use crate::heal_store::{HEAL_NAMESPACE, json_of};

#[test]
fn the_payloads_are_tagged_by_their_verb() {
    let toggle = HealCommand::HealToggle { run: "r1".into() };
    assert_eq!(
        toggle.payload(),
        serde_json::json!({ "verb": "heal_toggle", "run": "r1" })
    );
    assert_eq!(
        HealCommand::HealPause.payload(),
        serde_json::json!({ "verb": "heal_pause" })
    );
    for command in [toggle, HealCommand::HealPause, HealCommand::HealResume] {
        let back: HealCommand = serde_json::from_value(command.payload()).unwrap();
        assert_eq!(back, command);
    }
}

#[test]
fn toggle_writes_the_run_override_and_pause_and_resume_write_the_pause_row() {
    let fixture = Fixture::new();
    // The fixture's workflows are enabled, so the first toggle turns the run off.
    let run = "r1";
    fixture.add_run(run, facts("build", "job1"));

    let said = apply(
        &HealCommand::HealToggle { run: run.into() },
        &fixture.coordinator,
    )
    .unwrap();
    assert_eq!(said, "Healing is off for run r1");
    let row = fixture.store.get(HEAL_NAMESPACE, &run_key(run)).unwrap();
    let switch = RunSwitch::from_json(json_of(&row).unwrap()).unwrap();
    assert!(!switch.on);

    apply(&HealCommand::HealPause, &fixture.coordinator).unwrap();
    assert!(fixture.store.get(HEAL_NAMESPACE, PAUSED_KEY).is_some());
    apply(&HealCommand::HealResume, &fixture.coordinator).unwrap();
    assert!(fixture.store.get(HEAL_NAMESPACE, PAUSED_KEY).is_none());
}

#[test]
fn there_are_three_actions_to_hide_from_the_palette() {
    assert_eq!(action_types().len(), 3);
}
