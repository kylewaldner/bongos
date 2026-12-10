use std::collections::BTreeSet;

use crate::alert::{ALERT_SCHEMA, AlertLine, RepeatState};
use crate::router::*;
use crate::router_delivery::*;
use crate::snapshot::Timestamp;
use crate::watchers::{Severity, Target, To};

const T0: Timestamp = 1_800_000_000_000;
const MIN: i64 = 60_000;

fn line(seq: u64, to: To, target: Target) -> AlertLine {
    AlertLine {
        schema: ALERT_SCHEMA.into(),
        seq,
        at: T0 + seq as i64 * MIN,
        watcher: "stall".into(),
        kind: Severity::Alert,
        key: format!("key:{seq}"),
        target,
        severity: Severity::Alert,
        to,
        text: format!("text {seq}"),
        late: false,
        again: false,
        notified: false,
    }
}

fn run(id: &str) -> Target {
    Target::Run(id.into())
}

fn on(_: &str) -> bool {
    true
}

fn off(_: &str) -> bool {
    false
}

fn route_with(
    lines: Vec<AlertLine>,
    mutes: &[&str],
    wake: WakeMode,
    healing: &dyn Fn(&str) -> bool,
) -> Vec<Routed> {
    let incoming: Vec<Incoming> = lines.into_iter().map(Incoming::file).collect();
    let mutes: BTreeSet<String> = mutes.iter().map(|id| id.to_string()).collect();
    route(&RouteInput {
        lines: &incoming,
        now: T0,
        mutes: &mutes,
        wake,
        healing_on: healing,
    })
}

fn one(line: AlertLine, mutes: &[&str], wake: WakeMode, healing: &dyn Fn(&str) -> bool) -> Routed {
    route_with(vec![line], mutes, wake, healing).remove(0)
}

fn file_bytes(lines: &[AlertLine]) -> Vec<u8> {
    let mut text = String::new();
    for line in lines {
        text.push_str(&line.to_json());
        text.push('\n');
    }
    text.into_bytes()
}

#[test]
fn router_reads_every_line_once_when_replayed_from_the_stored_offset() {
    let lines: Vec<AlertLine> = (1..=5)
        .map(|n| line(n, To::Person, Target::Project))
        .collect();
    let full = file_bytes(&lines);
    let mut offset = 0;
    let mut seen = Vec::new();
    for end in [
        file_bytes(&lines[..2]).len(),
        file_bytes(&lines[..2]).len(),
        full.len(),
    ] {
        let read = read_new_lines(&full[..end], offset);
        offset = read.offset;
        seen.extend(read.lines.iter().map(|line| line.seq));
    }
    assert_eq!(seen, vec![1, 2, 3, 4, 5]);
    assert_eq!(offset, full.len() as u64);
    assert!(read_new_lines(&full, offset).lines.is_empty());
}

#[test]
fn router_leaves_a_partial_last_line_for_the_next_read() {
    let lines = vec![
        line(1, To::Person, Target::Project),
        line(2, To::Person, Target::Project),
    ];
    let full = file_bytes(&lines);
    let first_len = file_bytes(&lines[..1]).len();
    let torn = &full[..full.len() - 1];
    let read = read_new_lines(torn, 0);
    assert_eq!(read.lines.len(), 1);
    assert_eq!(read.offset, first_len as u64);
    let rest = read_new_lines(&full, read.offset);
    assert_eq!(rest.lines.len(), 1);
    assert_eq!(rest.lines[0].seq, 2);
}

#[test]
fn router_skips_and_records_malformed_lines_without_stalling() {
    let good = line(1, To::Person, Target::Project);
    let mut bytes = b"not json\n\n\xff\xfe\n".to_vec();
    bytes.extend(file_bytes(&[good]));
    let read = read_new_lines(&bytes, 0);
    assert_eq!(read.lines.len(), 1);
    assert_eq!(read.malformed.len(), 2);
    assert_eq!(read.malformed[0].at, 0);
    assert_eq!(read.offset, bytes.len() as u64);
}

#[test]
fn router_rejects_an_unknown_schema_as_malformed() {
    let mut other = line(1, To::Person, Target::Project);
    other.schema = "watch-alert 9".into();
    let read = read_new_lines(&file_bytes(&[other]), 0);
    assert!(read.lines.is_empty());
    assert_eq!(read.malformed.len(), 1);
}

#[test]
fn router_restarts_at_zero_when_the_log_shrank() {
    let bytes = file_bytes(&[line(7, To::Person, Target::Project)]);
    let read = read_new_lines(&bytes, bytes.len() as u64 + 40);
    assert!(read.reset);
    assert_eq!(read.lines.len(), 1);
}

#[test]
fn router_again_never_wakes() {
    let mut again = line(1, To::Person, Target::Project);
    again.again = true;
    let routed = one(again, &[], WakeMode::Alerts, &on);
    assert_eq!(routed.row.state, AlertState::Again);
    assert!(routed.deliveries.is_empty());
    let mut healer = line(2, To::Healer, run("r1"));
    healer.again = true;
    assert!(
        one(healer, &[], WakeMode::Alerts, &on)
            .deliveries
            .is_empty()
    );
}

#[test]
fn router_mute_silences_the_run() {
    let routed = one(
        line(1, To::Healer, run("r1")),
        &["r1"],
        WakeMode::Alerts,
        &on,
    );
    assert_eq!(routed.row.state, AlertState::Muted { heal_id: None });
    assert!(routed.deliveries.is_empty());
    let other = one(
        line(2, To::Healer, run("r2")),
        &["r1"],
        WakeMode::Alerts,
        &on,
    );
    assert_eq!(other.row.state, AlertState::Woke);
}

#[test]
fn router_sends_a_person_alert_to_the_person() {
    let routed = one(
        line(1, To::Person, Target::Project),
        &[],
        WakeMode::Alerts,
        &off,
    );
    assert_eq!(routed.key, "supervision/alert/1");
    assert_eq!(routed.row.state, AlertState::Woke);
    assert_eq!(routed.row.routed_to, RoutedTo::Person);
    assert_eq!(routed.row.at, T0);
    assert_eq!(routed.deliveries, vec![Delivery::Person]);
}

#[test]
fn router_sends_a_healer_alert_to_the_healer_when_healing_is_on() {
    let routed = one(line(1, To::Healer, run("r1")), &[], WakeMode::Alerts, &on);
    assert_eq!(routed.row.routed_to, RoutedTo::Healer);
    assert_eq!(routed.deliveries, vec![Delivery::Healer]);
}

#[test]
fn router_only_shows_a_healer_alert_when_healing_is_off() {
    let routed = one(line(1, To::Healer, run("r1")), &[], WakeMode::Alerts, &off);
    assert_eq!(routed.row.state, AlertState::Shown);
    assert!(routed.deliveries.is_empty());
}

#[test]
fn router_asks_the_healing_predicate_about_the_runs_id() {
    let only_r1 = |id: &str| id == "r1";
    let routed = route_with(
        vec![
            line(1, To::Healer, run("r1")),
            line(2, To::Healer, run("r2")),
        ],
        &[],
        WakeMode::Alerts,
        &only_r1,
    );
    assert_eq!(routed[0].deliveries, vec![Delivery::Healer]);
    assert!(routed[1].deliveries.is_empty());
}

#[test]
fn router_never_sends_an_environment_alert_to_the_healer() {
    for healing in [&on as &dyn Fn(&str) -> bool, &off] {
        let routed = one(
            line(1, To::Environment, run("r1")),
            &[],
            WakeMode::Alerts,
            healing,
        );
        assert_eq!(routed.deliveries, vec![Delivery::Environment]);
        assert_eq!(routed.row.routed_to, RoutedTo::Environment);
    }
}

#[test]
fn router_sends_a_healer_alert_with_no_run_to_the_person() {
    let routed = one(
        line(1, To::Healer, Target::Lane("l1".into())),
        &[],
        WakeMode::Alerts,
        &on,
    );
    assert_eq!(routed.deliveries, vec![Delivery::Person]);
}

#[test]
fn router_shows_a_report_without_delivering_it() {
    let mut report = line(1, To::Person, Target::Project);
    report.kind = Severity::Report;
    let routed = one(report, &[], WakeMode::Alerts, &on);
    assert_eq!(routed.row.state, AlertState::Shown);
    assert!(routed.deliveries.is_empty());
}

#[test]
fn router_records_an_already_notified_line_as_delivered() {
    let mut notified = line(1, To::Person, Target::Project);
    notified.notified = true;
    let routed = one(notified, &[], WakeMode::Alerts, &on);
    assert_eq!(routed.row.state, AlertState::Shown);
    assert_eq!(routed.row.routed_to, RoutedTo::Notified);
    assert!(routed.deliveries.is_empty());
}

#[test]
fn router_never_mode_records_person_alerts_and_delivers_nothing_to_them() {
    let person = one(
        line(1, To::Person, Target::Project),
        &[],
        WakeMode::Never,
        &on,
    );
    assert_eq!(person.row.state, AlertState::Shown);
    assert!(person.deliveries.is_empty());
    let healer = one(line(2, To::Healer, run("r1")), &[], WakeMode::Never, &on);
    assert_eq!(healer.deliveries, vec![Delivery::Healer]);
}

#[test]
fn router_notices_list_only_rows_for_the_person() {
    let mut rows = vec![row(1, 0, 0), row(2, MIN, 0), row(3, 2 * MIN, 0)];
    rows[1].state = AlertState::Shown;
    rows[1].routed_to = RoutedTo::Shown;
    rows[2].state = AlertState::Again;
    rows[2].routed_to = RoutedTo::Shown;
    let mut notified = row(4, 3 * MIN, 0);
    notified.state = AlertState::Shown;
    notified.routed_to = RoutedTo::Notified;
    rows.push(notified);
    let mut muted = row(5, 4 * MIN, 0);
    muted.state = AlertState::Muted { heal_id: None };
    muted.routed_to = RoutedTo::Shown;
    rows.push(muted);
    let text = render_notices(&rows);
    let body: Vec<&str> = text.lines().filter(|line| line.starts_with("- ")).collect();
    assert_eq!(body.len(), 2);
    assert!(body[0].contains("(key:4)"));
    assert!(body[1].contains("(key:1)"));
}

#[test]
fn router_jobs_mode_records_person_alerts_but_still_routes_the_healer() {
    let person = one(
        line(1, To::Person, Target::Project),
        &[],
        WakeMode::Jobs,
        &on,
    );
    assert_eq!(person.row.state, AlertState::Shown);
    assert!(person.deliveries.is_empty());
    let healer = one(line(2, To::Healer, run("r1")), &[], WakeMode::Jobs, &on);
    assert_eq!(healer.deliveries, vec![Delivery::Healer]);
}

#[test]
fn router_notified_flag_is_optional_and_left_out_when_false() {
    let plain = line(1, To::Person, Target::Project);
    assert!(!plain.to_json().contains("notified"));
    let parsed = AlertLine::from_json(&plain.to_json()).expect("parses");
    assert!(!parsed.notified);
    let mut flagged = plain;
    flagged.notified = true;
    assert!(
        AlertLine::from_json(&flagged.to_json())
            .expect("parses")
            .notified
    );
}

#[test]
fn router_rows_and_keys_round_trip() {
    let row = one(
        line(3, To::Person, Target::Project),
        &[],
        WakeMode::Alerts,
        &on,
    )
    .row;
    assert_eq!(AlertRow::from_json(&row.to_json()), Ok(row));
    let muted = AlertState::Muted {
        heal_id: Some("h1".into()),
    };
    let text = serde_json::to_string(&muted).unwrap();
    assert_eq!(serde_json::from_str::<AlertState>(&text).unwrap(), muted);
    assert_eq!(
        serde_json::to_string(&AlertState::Woke).unwrap(),
        "\"woke\""
    );
    let mute = MuteRow {
        by: "kyle".into(),
        at: T0,
    };
    assert_eq!(MuteRow::from_json(&mute.to_json()), Ok(mute));
    assert_eq!(
        WakeMode::from_json(&WakeMode::Jobs.to_json()),
        Ok(WakeMode::Jobs)
    );
    assert_eq!(
        WakeMode::from_json(&WakeMode::Never.to_json()),
        Ok(WakeMode::Never)
    );
    assert_eq!(alert_key(12), "supervision/alert/12");
    assert_eq!(synthetic_alert_key(4), "supervision/alert/router-4");
    assert_eq!(mute_key("r1"), "supervision/mute/r1");
    assert_eq!(parse_mute_key("supervision/mute/r1"), Some("r1"));
    assert_eq!(parse_mute_key("supervision/mute/"), None);
    assert_eq!(
        parse_alert_key("supervision/alert/12"),
        Some(AlertKey::File(12))
    );
    assert_eq!(
        parse_alert_key("supervision/alert/router-4"),
        Some(AlertKey::Synthetic(4))
    );
    assert_eq!(parse_alert_key("supervision/alert/x"), None);
    assert_eq!(router_offset_key(), "supervision/router/offset");
    assert_eq!(wake_key(), "supervision/wake");
}

#[test]
fn router_halt_alert_goes_to_the_healer_about_the_run_with_a_separate_key() {
    let halt = halt_alert("run-9", "tests failed in /tmp/x/42", "tests failed", T0, 3);
    assert_eq!(halt.line.watcher, "halt");
    assert_eq!(halt.line.to, To::Healer);
    assert_eq!(halt.line.target, run("run-9"));
    assert_eq!(halt.line.key, "tests failed in <path>");
    assert_eq!(halt.row_key(), "supervision/alert/router-3");
    let routed = route(&RouteInput {
        lines: &[halt],
        now: T0,
        mutes: &BTreeSet::new(),
        wake: WakeMode::Alerts,
        healing_on: &on,
    });
    assert_eq!(routed[0].key, "supervision/alert/router-3");
    assert_eq!(routed[0].deliveries, vec![Delivery::Healer]);
}

const HEARTBEAT: u64 = 10;
const DEBOUNCE: u64 = 60;
const LIMIT: i64 = 10 * MIN + 60_000;

fn silence(
    now_offset: i64,
    beat: Option<i64>,
    pass: Option<i64>,
    live: bool,
) -> Option<AlertDraft> {
    silence_alert(
        T0 + now_offset,
        beat.map(|at| T0 + at),
        pass.map(|at| T0 + at),
        HEARTBEAT,
        DEBOUNCE,
        live,
    )
}

#[test]
fn router_silence_fires_just_past_heartbeat_plus_debounce() {
    assert!(silence(LIMIT, Some(0), Some(0), true).is_none());
    let draft = silence(LIMIT + 1, Some(0), Some(0), true).expect("silent");
    assert_eq!(draft.key, "silence:watcher-host");
    assert_eq!(draft.to, To::Person);
    assert_eq!(draft.target, Target::Project);
    assert!(
        draft
            .text
            .starts_with("the watcher host has been silent since ")
    );
}

#[test]
fn router_silence_needs_live_work_and_a_stale_time() {
    assert!(silence(LIMIT * 5, Some(0), Some(0), false).is_none());
    assert!(silence(LIMIT * 5, None, None, true).is_none());
    // Either time being stale is enough, and the older one is named.
    let fresh = LIMIT * 5;
    assert!(silence(LIMIT * 5, Some(fresh), Some(0), true).is_some());
    assert!(silence(LIMIT * 5, Some(0), Some(fresh), true).is_some());
    let draft = silence(LIMIT * 5, Some(MIN), Some(0), true).expect("silent");
    assert!(draft.text.ends_with(&format_time(T0)));
}

#[test]
fn router_silence_wakes_once_per_repeat_window() {
    let mut repeat = RepeatState::default();
    let draft = |at: i64| silence(at, Some(0), Some(0), true).expect("silent");
    let first = draft(LIMIT + 1).finalize(&mut repeat, 30, T0 + LIMIT + 1, 1);
    assert!(!first.again);
    let soon = draft(LIMIT + 2).finalize(&mut repeat, 30, T0 + LIMIT + 1 + 29 * MIN, 2);
    assert!(soon.again);
    let later = draft(LIMIT + 3).finalize(&mut repeat, 30, T0 + LIMIT + 1 + 30 * MIN, 3);
    assert!(!later.again);
    let routed = route(&RouteInput {
        lines: &[Incoming::synthetic(2, soon)],
        now: T0,
        mutes: &BTreeSet::new(),
        wake: WakeMode::Alerts,
        healing_on: &on,
    });
    assert!(routed[0].deliveries.is_empty());
}

fn job(id: &str) -> FinishedJob {
    FinishedJob {
        id: id.into(),
        text: format!("job {id} finished"),
        at: T0,
    }
}

#[test]
fn router_jobs_mode_notifies_once_per_finished_job() {
    let batch = [job("a"), job("b"), job("a")];
    let first = job_notices(&batch, &BTreeSet::new(), T0, 10);
    assert_eq!(first.len(), 2);
    assert_eq!(first[0].key, "supervision/alert/router-10");
    assert_eq!(first[1].key, "supervision/alert/router-11");
    assert_eq!(first[0].deliveries, vec![Delivery::Person]);
    assert_eq!(first[0].row.line.kind, Severity::Report);
    assert_eq!(first[0].row.state, AlertState::Woke);
    assert_eq!(first[0].row.routed_to, RoutedTo::Person);
    let rows: Vec<AlertRow> = first.into_iter().map(|routed| routed.row).collect();
    let delivered = delivered_job_ids(&rows);
    assert_eq!(
        delivered,
        BTreeSet::from(["a".to_string(), "b".to_string()])
    );
    let replay = job_notices(&batch, &delivered, T0, 12);
    assert!(replay.is_empty());
    let more = job_notices(&[job("a"), job("c")], &delivered, T0, 12);
    assert_eq!(more.len(), 1);
    assert_eq!(more[0].row.line.key, "job:c");
}

fn row(seq: u64, at_offset: i64, routed_offset: i64) -> AlertRow {
    let mut row = one(
        line(seq, To::Person, Target::Project),
        &[],
        WakeMode::Alerts,
        &on,
    )
    .row;
    row.line.at = T0 + at_offset;
    row.at = T0 + routed_offset;
    row
}

#[test]
fn router_notices_are_newest_first_and_readable() {
    let rows = vec![row(1, 0, 0), row(2, 2 * MIN, 0), row(3, MIN, 0)];
    let text = render_notices(&rows);
    let body: Vec<&str> = text.lines().filter(|line| line.starts_with("- ")).collect();
    assert_eq!(body.len(), 3);
    assert!(body[0].contains("text 2") && body[0].contains("(key:2)"));
    assert!(body[1].contains("text 3"));
    assert!(body[2].contains("text 1") && body[2].contains("alert"));
    assert!(body[0].starts_with("- 2027-01-15 08:02 alert: "));
}

#[test]
fn router_notices_keep_only_the_newest_200() {
    let rows: Vec<AlertRow> = (0..250).map(|n| row(n, n as i64 * MIN, 0)).collect();
    let text = render_notices(&rows);
    let body: Vec<&str> = text.lines().filter(|line| line.starts_with("- ")).collect();
    assert_eq!(body.len(), NOTICES_CAP);
    assert!(body[0].contains("(key:249)"));
    assert!(body[199].contains("(key:50)"));
}

#[test]
fn router_formats_times_in_utc() {
    assert_eq!(format_time(0), "1970-01-01 00:00");
    assert_eq!(format_time(951_782_400_000 + 59 * MIN), "2000-02-29 00:59");
    assert_eq!(format_time(-MIN), "1969-12-31 23:59");
}

#[test]
fn router_expires_rows_older_than_the_retention() {
    let day = 86_400_000;
    let rows = vec![
        (alert_key(1), row(1, 0, 0)),
        (synthetic_alert_key(1), row(2, 0, 3 * day)),
        (alert_key(3), row(3, 0, 10 * day)),
        (wake_key().to_string(), row(4, 0, 0)),
    ];
    let now = T0 + 10 * day + 1;
    let expired = expired_alert_rows(&rows, now, 7);
    assert_eq!(expired, vec![alert_key(1), synthetic_alert_key(1)]);
    assert!(expired_alert_rows(&rows, T0 + 10 * day, 10).is_empty());
}

#[test]
fn router_snapshot_carries_the_offset() {
    let snapshot =
        crate::snapshot::Snapshot::from_json(r#"{"schema":"watch-snapshot 1"}"#).expect("parses");
    assert_eq!(snapshot.alerts_offset, 0);
    let mut snapshot = snapshot;
    assert_eq!(snapshot.alerts_seq, 0);
    snapshot.alerts_offset = 42;
    snapshot.alerts_seq = 7;
    let back = crate::snapshot::Snapshot::from_json(&snapshot.to_json()).expect("parses");
    assert_eq!(back.alerts_offset, 42);
    assert_eq!(back.alerts_seq, 7);
}
