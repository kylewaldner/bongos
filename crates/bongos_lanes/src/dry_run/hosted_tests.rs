use super::HostedWait;

#[test]
fn the_remote_claim_reason_names_the_engine() {
    let wait = HostedWait::RemoteClaim {
        engine: "github".to_string(),
    };
    assert_eq!(wait.text(), "held by a remote claim of github");
}

#[test]
fn the_halted_reason_says_it_needs_you() {
    assert_eq!(HostedWait::Halted.text(), "halted, needs you");
}

#[test]
fn the_finished_reason_says_it_waits_to_merge() {
    assert_eq!(
        HostedWait::FinishedWaitingToMerge.text(),
        "finished, waiting to merge"
    );
}

#[test]
fn the_cap_reason_names_the_cap() {
    let wait = HostedWait::CapFull {
        name: "build".to_string(),
    };
    assert_eq!(wait.text(), "cap build is full");
}

#[test]
fn the_switch_reason_names_the_switch() {
    let wait = HostedWait::SwitchOff {
        name: "dispatch".to_string(),
    };
    assert_eq!(wait.text(), "switch dispatch is off");
}
