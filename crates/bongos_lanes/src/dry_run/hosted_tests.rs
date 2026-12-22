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
fn an_ending_reads_in_its_own_words() {
    use bongos_hosted_model::healing::Ending;

    let texts: Vec<String> = [
        Ending::Retried { attempt: 2 },
        Ending::Healing,
        Ending::FixQueued {
            item: "fixes#3".to_string(),
        },
    ]
    .into_iter()
    .map(|ending| HostedWait::Ended(ending).text())
    .collect();
    assert_eq!(texts, ["retried", "healing", "fix queued: fixes#3"]);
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
fn the_fan_cap_reason_says_the_fan_out_waits() {
    let wait = HostedWait::FanCapFull {
        name: "fan-out".to_string(),
    };
    assert_eq!(wait.text(), "fan-out waits: cap fan-out is full");
}

#[test]
fn the_switch_reason_names_the_switch() {
    let wait = HostedWait::SwitchOff {
        name: "dispatch".to_string(),
    };
    assert_eq!(wait.text(), "switch dispatch is off");
}

#[test]
fn a_hosted_dry_run_shows_the_wait_before_the_summary() {
    use bongos_lanes_model::{LaneTable, LanesState, PickGraph, PickOptions, parse};

    use super::{DryRunInputs, dry_run_buffer_with, no_arrivals};
    use crate::wait_text::WaitTextFormatters;

    let graph = PickGraph::new(Vec::new(), []);
    let state = LanesState::default();
    let table: LaneTable = parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n").unwrap();
    let options = PickOptions::default();
    let text = dry_run_buffer_with(
        &DryRunInputs {
            project: "p",
            graph: &graph,
            state: &state,
            table: &table,
            options: &options,
        },
        &[],
        &WaitTextFormatters::default(),
        &no_arrivals,
        &[HostedWait::CapFull {
            name: "build".to_string(),
        }],
    );
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[lines.len() - 2], "hosted: cap build is full");
    assert!(lines[lines.len() - 1].starts_with("ready set:"));
}
