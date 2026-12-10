use crate::heal::{HealLine, HealLogRow};
use crate::heal_export::{
    is_log_file, lines_text, log_file_name, log_files, month_of, parse_lines, parse_log,
};

fn row(at: i64, run: &str) -> HealLogRow {
    HealLogRow {
        at,
        run: run.to_string(),
        workflow: "build".to_string(),
        key: "k".to_string(),
        action: "would fix".to_string(),
        class: "definition".to_string(),
        cause: "a\tb\nc\\d\r".to_string(),
        cost_usd: 0.1234,
        outcome: "landed".to_string(),
        change_id: Some("ch-1".to_string()),
        commit: Some("abcdef0123".to_string()),
        untested: true,
        fix_rounds: 2,
        review_rounds: 1,
        recurring: true,
        heal_id: None,
    }
}

#[test]
fn months_come_from_the_time() {
    assert_eq!(month_of(0), "1970-01");
    assert_eq!(month_of(1_772_323_200_000), "2026-03");
    assert_eq!(month_of(1_772_323_199_999), "2026-02");
    assert_eq!(month_of(1_798_761_600_000), "2027-01");
    assert_eq!(log_file_name("2026-03"), "heal/log-2026-03.tsv");
    assert!(is_log_file("heal/log-2026-03.tsv"));
    assert!(!is_log_file("heal/lines.tsv"));
}

#[test]
fn log_rows_split_by_month_and_round_trip_with_escapes() {
    let rows = vec![
        ("log/3".to_string(), row(1_772_323_200_000, "run-3")),
        ("log/1".to_string(), row(1_772_323_100_000, "run-1")),
        (
            "log/2".to_string(),
            HealLogRow {
                change_id: None,
                commit: None,
                ..row(1_772_323_150_000, "run-2")
            },
        ),
    ];
    let files = log_files(&rows);
    assert_eq!(files.len(), 2);
    assert_eq!(files[0].0, "heal/log-2026-02.tsv");
    assert_eq!(files[1].0, "heal/log-2026-03.tsv");
    // Tabs and newlines of a field never add lines or columns.
    assert_eq!(files[0].1.lines().count(), 1 + 2);
    assert!(files[0].1.contains("a\\tb\\nc\\\\d\\r"), "{}", files[0].1);
    let mut back = Vec::new();
    for (_, text) in &files {
        back.extend(parse_log(text).unwrap());
    }
    back.sort_by(|a, b| a.0.cmp(&b.0));
    let mut expected = rows;
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(back, expected);
}

#[test]
fn healer_lines_round_trip() {
    let lines = vec![
        (
            "deploy".to_string(),
            HealLine {
                generation: 4,
                assigned_at: 99,
                notes_lines: 7,
                context_peak: 55,
                last_heal: Some(88),
            },
        ),
        ("build".to_string(), HealLine::default()),
    ];
    let text = lines_text(&lines).unwrap();
    let mut back = parse_lines(&text).unwrap();
    back.sort_by(|a, b| a.0.cmp(&b.0));
    let mut expected = lines;
    expected.sort_by(|a, b| a.0.cmp(&b.0));
    assert_eq!(back, expected);
    assert_eq!(lines_text(&[]), None);
}

#[test]
fn malformed_files_are_refused() {
    assert!(parse_log("nope\n").is_err());
    assert!(parse_lines("nope\n").is_err());
    let files = log_files(&[("log/1".to_string(), row(5, "r"))]);
    let broken = files[0].1.replace("landed", "landed\textra");
    assert!(parse_log(&broken).is_err());
}
