use crate::parts::*;

#[test]
fn gate_display_texts_are_pinned() {
    let table = [
        (Gate::PoolsOff, "pools are off"),
        (Gate::SupervisionOff, "supervision is off"),
        (Gate::NoExecutable, "no executable"),
        (Gate::NoSweepDir, "no sweep directory"),
        (Gate::NoProfiles, "no profiles"),
        (Gate::QueuesUnreachable, "queues are unreachable"),
    ];
    for (gate, text) in table {
        assert_eq!(gate.to_string(), text);
    }
}

#[test]
fn off_reports_its_gate_and_is_not_on() {
    let part: Gated<u32> = Gated::Off(Gate::NoProfiles);
    assert!(!part.is_on());
    assert_eq!(part.gate(), Some(Gate::NoProfiles));
    assert_eq!(part.on(), None);
}

#[test]
fn on_yields_its_value() {
    let part = Gated::On(7u32);
    assert!(part.is_on());
    assert_eq!(part.gate(), None);
    assert_eq!(part.on(), Some(7));
}
