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

#[test]
fn the_wake_mode_and_mute_payloads_are_tagged_and_the_writer_applies_them() {
    use bongos_supervision_model::router::{MuteRow, WakeMode, mute_key, wake_key};

    use crate::heal_command::{MUTE_AUTHOR, apply_with};
    use crate::router_store::SUPERVISION_NAMESPACE;

    let wake = HealCommand::WakeMode {
        mode: WakeMode::Never,
    };
    assert_eq!(
        wake.payload(),
        serde_json::json!({ "verb": "wake_mode", "mode": "never" })
    );
    let mute = HealCommand::Mute { run: "r1".into() };
    assert_eq!(
        mute.payload(),
        serde_json::json!({ "verb": "mute", "run": "r1" })
    );
    assert_eq!(
        HealCommand::HandOff.payload(),
        serde_json::json!({ "verb": "hand_off" })
    );
    for command in [wake.clone(), mute.clone(), HealCommand::HandOff] {
        let back: HealCommand = serde_json::from_value(command.payload()).unwrap();
        assert_eq!(back, command);
    }

    let fixture = Fixture::new();
    assert_eq!(
        apply(&wake, &fixture.coordinator).unwrap(),
        "Wake mode is never"
    );
    let row = fixture
        .store
        .get(SUPERVISION_NAMESPACE, wake_key())
        .expect("the wake row");
    assert_eq!(
        WakeMode::from_json(json_of(&row).unwrap()).unwrap(),
        WakeMode::Never
    );

    apply(&mute, &fixture.coordinator).unwrap();
    let row = fixture
        .store
        .get(SUPERVISION_NAMESPACE, &mute_key("r1"))
        .expect("the mute row");
    assert_eq!(
        MuteRow::from_json(json_of(&row).unwrap()).unwrap().by,
        MUTE_AUTHOR
    );

    // A hand-off needs what writes it.
    assert!(apply(&HealCommand::HandOff, &fixture.coordinator).is_err());
    struct Writes;
    impl crate::hand_off::HandOffRun for Writes {
        fn write(&self, project: &str) -> Result<std::path::PathBuf, String> {
            Ok(std::path::PathBuf::from(format!("{project}/hand-off.md")))
        }
    }
    let said = apply_with(&HealCommand::HandOff, &fixture.coordinator, Some(&Writes)).unwrap();
    assert!(said.starts_with("Hand-off written to "), "{said}");
}
