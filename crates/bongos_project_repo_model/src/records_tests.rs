use bongos_work_model::parse_project;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use proptest::prelude::*;
use serde_json::{Value, json};

use crate::declared::declaration_problems;
use crate::records::*;
use crate::test_trees::PROJECT;

fn at(day: u32, hour: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 3, day, hour, 0, 0).unwrap()
}

fn name(text: &str) -> LogName {
    LogName::parse(text).unwrap()
}

fn line(seq: u64, when: DateTime<Utc>) -> RecordLine {
    RecordLine {
        seq,
        at: when,
        id: format!("id{seq}"),
        fields: serde_json::Map::new(),
    }
}

#[test]
fn log_names_follow_the_rule() {
    for good in ["a", "runs", "a-1", &"a".repeat(64)] {
        assert_eq!(LogName::parse(good).unwrap().as_str(), good);
    }
    for bad in ["", "1a", "-a", "A", "a_b", "a.b", "a/b", &"a".repeat(65)] {
        let error = LogName::parse(bad).unwrap_err();
        assert!(error.contains("a-z, 0-9 and -"), "{bad}: {error}");
    }
    assert_eq!(name("runs").to_string(), "runs");
}

#[test]
fn the_size_limit_is_4096_bytes_of_compact_json() {
    let log = name("runs");
    let sized = |size: usize| {
        // {"k":"<x>"} is 8 bytes around the text.
        json!({ "k": "x".repeat(size - 8) })
    };
    assert_eq!(fields_size(&sized(4096)), 4096);
    assert!(check_size(&log, &sized(4096)).is_ok());
    assert_eq!(
        check_size(&log, &sized(4097)).unwrap_err(),
        "record too large for \"runs\": 4097 bytes, limit 4096"
    );
}

#[test]
fn a_project_limit_up_to_1_mib_is_checked_with_its_own_message() {
    let log = name("runs");
    let sized = |size: usize| json!({ "k": "x".repeat(size - 8) });
    assert!(FIELDS_LIMIT_BOUNDS.contains(&1024));
    assert!(!FIELDS_LIMIT_BOUNDS.contains(&1023));
    assert!(FIELDS_LIMIT_BOUNDS.contains(&1_048_576));
    assert!(!FIELDS_LIMIT_BOUNDS.contains(&1_048_577));
    assert!(FIELDS_LIMIT_BOUNDS.contains(&131_072));
    assert_eq!(DEFAULT_FIELDS_LIMIT, 4096);
    assert_eq!(MAX_LINE_LIMIT, 2 * 1_048_576 + 512);
    assert_eq!(line_limit(4096), 8704);
    assert!(check_size_with(&log, &sized(65536), 65536).is_ok());
    assert_eq!(
        check_size_with(&log, &sized(65537), 65536).unwrap_err(),
        "record too large for \"runs\": 65537 bytes, limit 65536 (workflows.record_limit_bytes)"
    );
}

#[test]
fn a_line_of_40_kib_decodes_and_one_over_the_largest_line_does_not() {
    let record = |size: usize| {
        let mut fields = serde_json::Map::new();
        fields.insert("k".into(), json!("x".repeat(size)));
        RecordLine {
            seq: 1,
            at: at(2, 3),
            id: "r1".into(),
            fields,
        }
    };
    let text = record(40 * 1024).encode();
    assert!(text.len() > 40 * 1024);
    assert_eq!(RecordLine::decode(&text).unwrap(), record(40 * 1024));
    let long = record(MAX_LINE_LIMIT).encode();
    assert!(RecordLine::decode(&long).is_err());
}

#[test]
fn fields_that_are_not_an_object_are_refused() {
    for value in [json!([1]), json!("x"), json!(3), Value::Null] {
        assert!(check_size(&name("runs"), &value).is_err());
    }
}

#[test]
fn a_line_round_trips() {
    let mut fields = serde_json::Map::new();
    fields.insert("z".into(), json!(1));
    fields.insert("a".into(), json!({"n": [1, "two\n", null]}));
    let record = RecordLine {
        seq: 7,
        at: at(2, 3),
        id: "r\"7".into(),
        fields,
    };
    let text = record.encode();
    assert!(!text.contains('\n'));
    assert!(text.starts_with("{\"seq\":7,\"at\":\"2026-03-02T03:00:00Z\",\"id\":"));
    assert_eq!(RecordLine::decode(&text).unwrap(), record);
    assert_eq!(RecordLine::decode(&format!("{text}\n")).unwrap(), record);
    assert_eq!(RecordLine::decode(&text).unwrap().encode(), text);
}

#[test]
fn a_malformed_line_is_an_error() {
    for bad in [
        "",
        "{",
        "[]",
        "{\"seq\":1}",
        "{\"seq\":-1,\"at\":\"2026-03-02T03:00:00Z\",\"id\":\"a\",\"fields\":{}}",
        "{\"seq\":1,\"at\":\"yesterday\",\"id\":\"a\",\"fields\":{}}",
        "{\"seq\":1,\"at\":\"2026-03-02T03:00:00Z\",\"id\":\"a\",\"fields\":[]}",
        "{\"seq\":1,\"at\":\"2026-03-02T03:00:00Z\",\"id\":\"a\",\"fields\":{},\"x\":1}",
    ] {
        assert!(RecordLine::decode(bad).is_err(), "{bad}");
    }
    let long = format!(
        "{{\"seq\":1,\"at\":\"2026-03-02T03:00:00Z\",\"id\":\"{}\",\"fields\":{{}}}}",
        "a".repeat(MAX_LINE_LIMIT)
    );
    assert!(RecordLine::decode(&long).is_err());
}

#[test]
fn segments_are_named_by_the_utc_day() {
    let late = Utc.with_ymd_and_hms(2026, 3, 9, 23, 59, 59).unwrap();
    assert_eq!(
        segment_path(&name("runs"), late),
        "definitions/records/runs/2026-03-09.jsonl"
    );
}

#[test]
fn select_takes_the_last_n_or_those_since() {
    let lines: Vec<RecordLine> = (1..=10).map(|n| line(n, at(1, n as u32))).collect();
    let now = at(2, 0);
    let last = select(&lines, Query::Last(3), 90, now);
    assert_eq!(last.iter().map(|l| l.seq).collect::<Vec<_>>(), [8, 9, 10]);
    let since = select(&lines, Query::Since(at(1, 8)), 90, now);
    assert_eq!(since.iter().map(|l| l.seq).collect::<Vec<_>>(), [8, 9, 10]);
    assert_eq!(select(&lines, Query::default(), 90, now).len(), 10);
    assert_eq!(Query::default(), Query::Last(20));
}

#[test]
fn last_is_capped_at_200_and_zero_is_refused() {
    assert_eq!(Query::last(500).unwrap(), Query::Last(200));
    assert_eq!(Query::last(5).unwrap(), Query::Last(5));
    assert!(Query::last(0).is_err());
}

#[test]
fn retention_drops_a_record_at_exactly_its_age() {
    let old = line(1, at(1, 0));
    let fresh = line(2, at(2, 0));
    let lines = [old, fresh];
    let kept = |now| select(&lines, Query::Last(10), 10, now).len();
    assert_eq!(kept(at(11, 0) - chrono::Duration::seconds(1)), 2);
    assert_eq!(kept(at(11, 0)), 1);
    assert_eq!(kept(at(12, 0)), 0);
}

#[test]
fn an_empty_log_selects_nothing_and_starts_at_seq_one() {
    assert!(select(&[], Query::default(), 90, at(1, 0)).is_empty());
    assert_eq!(next_position(None, at(1, 5)), Some((1, at(1, 5))));
    assert!(expired_segments(&name("runs"), &[], 1, at(1, 0)).is_empty());
}

#[test]
fn the_last_seq_has_no_successor() {
    assert_eq!(
        next_position(Some((u64::MAX - 1, at(1, 0))), at(2, 0)),
        Some((u64::MAX, at(2, 0)))
    );
    assert_eq!(next_position(Some((u64::MAX, at(1, 0))), at(2, 0)), None);
}

fn day(d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2026, 3, d).unwrap()
}

#[test]
fn expired_segments_keep_the_newest() {
    let log = name("runs");
    let days = [day(3), day(1), day(2)];
    // Day 1 ends at day 2 00:00; with 5 days and one day of slack it is kept through day 8 00:00
    // exactly and pruned one second later.
    assert!(expired_segments(&log, &days, 5, at(8, 0)).is_empty());
    assert_eq!(
        expired_segments(&log, &days, 5, at(8, 0) + chrono::Duration::seconds(1)),
        ["definitions/records/runs/2026-03-01.jsonl"]
    );
    // Far in the future, the newest segment (day 3) still stays.
    let far = Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap();
    assert_eq!(
        expired_segments(&log, &days, 5, far),
        [
            "definitions/records/runs/2026-03-01.jsonl",
            "definitions/records/runs/2026-03-02.jsonl"
        ]
    );
}

fn reasons(body: &str) -> Vec<String> {
    let project = parse_project(&format!("{PROJECT}{body}")).unwrap();
    declaration_problems(&project)
        .into_iter()
        .map(|p| p.reason)
        .collect()
}

#[test]
fn retention_of_zero_or_366_is_refused_naming_the_key() {
    assert!(reasons("[records]\nretention_days = 1\n[records.retention]\nruns = 365\n").is_empty());
    let found = reasons("[records]\nretention_days = 0\n");
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("records.retention_days"), "{found:?}");
    let found = reasons("[records.retention]\nruns = 366\n");
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("records.retention.runs"), "{found:?}");
    let found = reasons("[records.retention]\nBad = 5\n");
    assert_eq!(found.len(), 1);
    assert!(found[0].contains("records.retention.Bad"), "{found:?}");
}

#[test]
fn retention_falls_back_from_the_log_to_the_project_to_the_default() {
    let read = |body: &str| {
        RecordsConfig::from_project(&parse_project(&format!("{PROJECT}{body}")).unwrap())
    };
    let config = read("[records]\nretention_days = 30\n[records.retention]\nruns = 7\n");
    assert_eq!(config.retention_for(&name("runs")), 7);
    assert_eq!(config.retention_for(&name("other")), 30);
    assert_eq!(
        read("").retention_for(&name("runs")),
        DEFAULT_RETENTION_DAYS
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, rng_seed: proptest::test_runner::RngSeed::Fixed(7), failure_persistence: None, ..ProptestConfig::default() })]

    #[test]
    fn at_never_goes_back_and_seq_always_rises(nows in proptest::collection::vec(0i64..4_000_000_000, 1..50)) {
        let mut newest = None;
        let mut previous: Option<(u64, DateTime<Utc>)> = None;
        for secs in nows {
            let now = Utc.timestamp_opt(secs, 0).unwrap();
            let (seq, when) = next_position(newest, now).unwrap();
            if let Some((old_seq, old_at)) = previous {
                prop_assert!(seq > old_seq);
                prop_assert!(when >= old_at);
            } else {
                prop_assert_eq!(seq, 1);
            }
            prop_assert!(when >= now);
            previous = Some((seq, when));
            newest = previous;
        }
    }
}
