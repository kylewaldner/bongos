//! Tests of the evidence record of a hosted run's stop, its scrub, its cap, and its writer. The
//! clock is the `now` each call passes; nothing here reads the real time.

use bongos_project_repo_model::authority::RecordKey;

use crate::evidence::{
    Begin, EvidenceInput, EvidenceSink, EvidenceWriter, Outcome, Scrub, build, evidence_name,
};
use crate::progress::WriteResult;

/// Ten minutes, in the seconds `now` counts.
const EVERY_MINUTES: u32 = 10;
const INTERVAL: u64 = 600;

fn input() -> EvidenceInput {
    EvidenceInput {
        run: "run-7".to_string(),
        workflow: "ship".to_string(),
        task: "build the thing".to_string(),
        reason: "task failed".to_string(),
        class: "task".to_string(),
        failed_node: "work".to_string(),
        stop_item: "none".to_string(),
        run_toml: "id = \"run-7\"\nstarted_by = \"lane\"\n".to_string(),
        events: vec![
            r#"{"at":1,"kind":"start"}"#.to_string(),
            r#"{"at":2,"kind":"node","key":"work"}"#.to_string(),
        ],
    }
}

fn none() -> Scrub {
    Scrub::new(Vec::<String>::new(), Vec::<String>::new(), None)
}

fn secrets(values: &[&str]) -> Scrub {
    Scrub::new(values.iter().copied(), Vec::<String>::new(), None)
}

fn parse(record: &str) -> toml::Table {
    record
        .parse::<toml::Table>()
        .unwrap_or_else(|error| panic!("not valid TOML: {error}\n{record}"))
}

fn string(table: &toml::Table, key: &str) -> String {
    table[key].as_str().unwrap().to_string()
}

fn events(table: &toml::Table) -> Vec<String> {
    table["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|event| event.as_str().unwrap().to_string())
        .collect()
}

fn dropped(table: &toml::Table) -> usize {
    table["events_dropped"].as_integer().unwrap() as usize
}

/// Every string value of the record, decoded.
fn strings(table: &toml::Table) -> Vec<String> {
    fn walk(value: &toml::Value, out: &mut Vec<String>) {
        match value {
            toml::Value::String(text) => out.push(text.clone()),
            toml::Value::Array(items) => items.iter().for_each(|item| walk(item, out)),
            toml::Value::Table(table) => table.values().for_each(|item| walk(item, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    table.values().for_each(|value| walk(value, &mut out));
    out
}

#[test]
fn record_carries_the_facts_and_events() {
    let record = build(&input(), &none(), 256);
    let table = parse(&record);
    assert_eq!(string(&table, "run"), "run-7");
    assert_eq!(string(&table, "workflow"), "ship");
    assert_eq!(string(&table, "task"), "build the thing");
    assert_eq!(string(&table, "reason"), "task failed");
    assert_eq!(string(&table, "class"), "task");
    assert_eq!(string(&table, "failed_node"), "work");
    assert_eq!(string(&table, "stop_item"), "none");
    assert_eq!(string(&table, "run_toml"), input().run_toml);
    assert_eq!(events(&table), input().events);
    assert_eq!(dropped(&table), 0);
    assert!(table["truncated"].as_array().unwrap().is_empty());
    assert!(!record.contains("earlier events dropped"));
}

#[test]
fn run_with_no_events_gives_the_facts_only() {
    let mut run = input();
    run.events = vec![String::new(), "  ".to_string()];
    let table = parse(&build(&run, &none(), 256));
    assert!(events(&table).is_empty());
    assert_eq!(dropped(&table), 0);
    assert_eq!(string(&table, "run"), "run-7");
    assert_eq!(string(&table, "reason"), "task failed");
}

#[test]
fn secret_reads_secret_in_every_field_and_event() {
    let mut run = input();
    run.task = "use hunter2 to log in".to_string();
    run.reason = "hunter2".to_string();
    run.failed_node = "node-hunter2".to_string();
    run.run_toml = "token = \"hunter2\"\nother = 'hunter2'\n".to_string();
    run.events
        .push(serde_json::json!({"kind": "log", "text": "saw hunter2"}).to_string());
    let record = build(&run, &secrets(&["hunter2", "other-secret"]), 256);
    assert!(!record.contains("hunter2"), "{record}");
    let table = parse(&record);
    assert_eq!(string(&table, "task"), "use <secret> to log in");
    assert_eq!(string(&table, "reason"), "<secret>");
    assert_eq!(string(&table, "failed_node"), "node-<secret>");
    assert_eq!(
        string(&table, "run_toml"),
        "token = \"<secret>\"\nother = '<secret>'\n"
    );
    assert_eq!(
        events(&table).last().unwrap(),
        r#"{"kind":"log","text":"saw <secret>"}"#
    );
}

#[test]
fn secret_split_across_an_escape_is_scrubbed() {
    // A quote, a backslash, a newline and a tab: every one is escaped in TOML and JSON.
    let secret = "K9q\"Zx\\Vb\nWm\tJr";
    let toml_form = "K9q\\\"Zx\\\\Vb\\nWm\\tJr";
    let mut run = input();
    run.reason = format!("before {secret} after");
    run.run_toml = format!("token = \"{toml_form}\"\n");
    run.events
        .push(serde_json::json!({"kind": "log", "text": secret}).to_string());
    let record = build(&run, &secrets(&[secret]), 256);
    for part in ["K9q", "Zx", "Vb", "Wm", "Jr"] {
        assert!(!record.contains(part), "{part} left in {record}");
    }
    let table = parse(&record);
    let quoted = serde_json::to_string(secret).unwrap();
    let json_form = &quoted[1..quoted.len() - 1];
    for value in strings(&table) {
        for form in [secret, toml_form, json_form] {
            assert!(!value.contains(form), "{form:?} left in {value:?}");
        }
    }
    assert_eq!(string(&table, "reason"), "before <secret> after");
    assert_eq!(string(&table, "run_toml"), "token = \"<secret>\"\n");
    assert_eq!(
        events(&table).last().unwrap(),
        r#"{"kind":"log","text":"<secret>"}"#
    );
}

#[test]
fn longer_secrets_win_and_replacements_are_not_matched_again() {
    let mut run = input();
    run.reason = "abcdef abc secret".to_string();
    let record = build(&run, &secrets(&["abc", "abcdef", "secret"]), 256);
    let table = parse(&record);
    assert_eq!(string(&table, "reason"), "<secret> <secret> <secret>");
}

#[test]
fn overlapping_secrets_are_both_hidden() {
    assert_eq!(secrets(&["ab", "bcdef"]).text("abcdef"), "<secret>");
    assert_eq!(secrets(&["ab", "bcdef"]).text("xabcdefx"), "x<secret>x");
    assert_eq!(
        secrets(&["bcdef", "ab"]).text("ab bcdef"),
        "<secret> <secret>"
    );
}

#[test]
fn a_repository_name_never_hides_a_secret() {
    let scrub = Scrub::new(["hatoken"], ["host", "alpha"], Some("host"));
    assert_eq!(scrub.text("alphatoken"), "alp<secret>");
    assert!(!scrub.text("alphatoken").contains("token"));
}

#[test]
fn the_workflow_host_name_never_shields_a_secret() {
    let scrub = Scrub::new(["workflows-tok"], ["app-workflows"], Some("app-workflows"));
    assert_eq!(scrub.text("app-workflows-tok"), "app-<secret>");
    assert_eq!(scrub.text("app-workflows runs"), "app-workflows runs");
}

#[test]
fn a_cut_never_splits_an_overlapping_secret() {
    let scrub = secrets(&["ab", "bcdef"]);
    for at in 1..6 {
        assert_eq!(scrub.safe_cut("abcdef", at), 0, "{at}");
    }
    assert_eq!(scrub.safe_cut("abcdef", 6), 6);
    let scrub = Scrub::new(["workflows-tok"], ["app-workflows"], Some("app-workflows"));
    assert_eq!(scrub.safe_cut("app-workflows-tok", 10), 4);
}

#[test]
fn truncated_names_are_not_scrubbed() {
    let mut run = input();
    run.task = "x".repeat(3_000);
    let record = build(&run, &secrets(&["task"]), 1);
    let table = parse(&record);
    let truncated: Vec<&str> = table["truncated"]
        .as_array()
        .unwrap()
        .iter()
        .map(|key| key.as_str().unwrap())
        .collect();
    assert!(truncated.contains(&"task"), "{truncated:?}");
    assert_eq!(string(&table, "class"), "<secret>");
}

#[test]
fn empty_secret_is_ignored() {
    let record = build(&input(), &secrets(&[""]), 256);
    assert_eq!(record, build(&input(), &none(), 256));
}

#[test]
fn with_a_workflow_host_other_repositories_are_numbered() {
    let scrub = Scrub::new(
        Vec::<String>::new(),
        ["workflows", "alpha", "beta", "alpha", ""],
        Some("workflows"),
    );
    let mut run = input();
    run.task = "port alpha to beta from workflows".to_string();
    run.run_toml = "repos = [\"beta\", \"alpha\"]\n".to_string();
    run.events
        .push(serde_json::json!({"repo": "beta"}).to_string());
    let table = parse(&build(&run, &scrub, 256));
    assert_eq!(
        string(&table, "task"),
        "port <repository 1> to <repository 2> from workflows"
    );
    assert_eq!(
        string(&table, "run_toml"),
        "repos = [\"<repository 2>\", \"<repository 1>\"]\n"
    );
    assert_eq!(
        events(&table).last().unwrap(),
        r#"{"repo":"<repository 2>"}"#
    );
}

#[test]
fn the_workflow_host_name_is_kept_whole() {
    let scrub = Scrub::new(
        Vec::<String>::new(),
        ["app", "app-workflows"],
        Some("app-workflows"),
    );
    assert_eq!(
        scrub.text("app-workflows runs app"),
        "app-workflows runs <repository 1>"
    );
}

#[test]
fn without_a_workflow_host_no_repository_is_replaced() {
    let scrub = Scrub::new(["hunter2"], ["alpha", "beta"], None);
    let mut run = input();
    run.task = "port alpha to beta with hunter2".to_string();
    let table = parse(&build(&run, &scrub, 256));
    assert_eq!(string(&table, "task"), "port alpha to beta with <secret>");
}

fn many_events(count: usize, text: &str) -> Vec<String> {
    (0..count)
        .map(|at| serde_json::json!({"at": at, "text": text}).to_string())
        .collect()
}

#[test]
fn record_never_passes_the_cap_and_says_what_it_dropped() {
    for max_kib in [1u32, 2, 3, 8] {
        for size in [1usize, 40, 300] {
            let mut run = input();
            let text = "e".repeat(size);
            run.events = many_events(200, &text);
            let record = build(&run, &none(), max_kib);
            assert!(
                record.len() <= max_kib as usize * 1024,
                "{max_kib} KiB: {}",
                record.len()
            );
            let table = parse(&record);
            let kept = events(&table);
            let gone = dropped(&table);
            assert_eq!(kept.len() + gone, 200);
            // The newest events are kept, the oldest dropped.
            assert_eq!(kept, run.events[gone..].to_vec());
            if gone > 0 {
                assert!(record.contains(&format!("# {gone} earlier events dropped")));
            }
        }
    }
}

#[test]
fn cap_holds_after_the_scrub_lengthens_the_text() {
    let scrub = Scrub::new(["s"], ["a", "b"], Some("h"));
    for max_kib in [1u32, 2, 4] {
        let mut run = input();
        run.events = many_events(300, &"ab".repeat(50));
        run.reason = "ab".repeat(100);
        let record = build(&run, &scrub, max_kib);
        assert!(record.len() <= max_kib as usize * 1024, "{}", record.len());
        let table = parse(&record);
        assert!(dropped(&table) > 0);
        assert!(!string(&table, "reason").contains('a'));
    }
}

#[test]
fn facts_too_big_are_cut_and_the_cap_still_holds() {
    let mut run = input();
    run.run_toml = "x = \"日本é\"\n".repeat(400);
    run.reason = "é".repeat(2_000);
    run.events = many_events(10, "event");
    for max_kib in [1u32, 2, 3] {
        let record = build(&run, &none(), max_kib);
        assert!(record.len() <= max_kib as usize * 1024, "{}", record.len());
        assert_eq!(record, build(&run, &none(), max_kib), "not deterministic");
        let table = parse(&record);
        assert_eq!(string(&table, "run"), "run-7");
        assert_eq!(dropped(&table), 10);
        assert!(events(&table).is_empty());
        let truncated: Vec<&str> = table["truncated"]
            .as_array()
            .unwrap()
            .iter()
            .map(|key| key.as_str().unwrap())
            .collect();
        assert!(truncated.contains(&"run_toml"), "{truncated:?}");
        assert!(run.run_toml.starts_with(&string(&table, "run_toml")));
    }
}

#[test]
fn a_cut_never_leaves_part_of_a_secret() {
    let secret = "QWERTYUIOPASDFGHJKL";
    for repeat in [90usize, 91, 97, 130, 200] {
        for max_kib in [1u32, 2, 3] {
            let mut run = input();
            run.run_toml = format!("{secret} ").repeat(repeat);
            let record = build(&run, &secrets(&[secret]), max_kib);
            assert!(record.len() <= max_kib as usize * 1024);
            assert!(!record.contains("QW"), "{record}");
            parse(&record);
        }
    }
}

#[test]
fn evidence_name_is_the_hosted_record_of_the_run() {
    assert_eq!(evidence_name("run-7"), "evidence-run-7");
    assert_eq!(
        evidence_name("0193f2a4-7c1e-7b10-9f00-0123456789ab"),
        "evidence-0193f2a4-7c1e-7b10-9f00-0123456789ab"
    );
    assert_eq!(evidence_name("a/b c..d\n"), "evidence-a_b_c._d_");
    for run in ["run-7", "a/b c..d\n", "", "..", "x\t/y"] {
        let name = evidence_name(run);
        assert!(
            RecordKey::Hosted(name.clone()).validated().is_ok(),
            "{name:?} is not a record name"
        );
        assert_eq!(name, evidence_name(run));
    }
}

/// A sink that answers from a script (written when the script is empty) and keeps what it was
/// asked to write.
#[derive(Default)]
struct Sink {
    script: Vec<WriteResult>,
    asked: Vec<String>,
}

impl EvidenceSink for Sink {
    fn write(&mut self, record: &str) -> WriteResult {
        self.asked.push(record.to_string());
        if self.script.is_empty() {
            WriteResult::Written
        } else {
            self.script.remove(0)
        }
    }
}

#[test]
fn writer_writes_only_when_due_and_changed() {
    let mut writer = EvidenceWriter::new(EVERY_MINUTES);
    let mut sink = Sink::default();
    assert_eq!(writer.tick(0, None, false, &mut sink), Outcome::NoRun);
    assert_eq!(
        writer.tick(0, Some("one"), false, &mut sink),
        Outcome::Written
    );
    assert_eq!(
        writer.tick(INTERVAL * 5, Some("one"), false, &mut sink),
        Outcome::Unchanged
    );
    let mut writer = EvidenceWriter::new(EVERY_MINUTES);
    writer.tick(100, Some("one"), false, &mut sink);
    assert_eq!(
        writer.tick(100 + INTERVAL - 1, Some("two"), false, &mut sink),
        Outcome::NotDue
    );
    assert_eq!(
        writer.tick(100 + INTERVAL, Some("two"), false, &mut sink),
        Outcome::Written
    );
    assert_eq!(sink.asked, vec!["one", "one", "two"]);
}

#[test]
fn writer_never_has_two_writes_in_flight() {
    let mut writer = EvidenceWriter::new(EVERY_MINUTES);
    let Begin::Write(first) = writer.begin(0, Some("one"), false) else {
        panic!("the first write is due");
    };
    assert!(writer.in_flight());
    assert_eq!(
        writer.begin(INTERVAL * 2, Some("two"), false),
        Begin::Skip(Outcome::InFlight)
    );
    assert_eq!(
        writer.begin(INTERVAL * 2, Some("two"), true),
        Begin::Skip(Outcome::InFlight)
    );
    writer.finish(first, &WriteResult::Written);
    assert!(!writer.in_flight());
    assert_eq!(
        writer.begin(INTERVAL * 2, Some("two"), false),
        Begin::Write("two".to_string())
    );
}

#[test]
fn in_flight_clears_on_success_and_on_failure() {
    let results = [
        WriteResult::Written,
        WriteResult::Failed("lost".to_string()),
        WriteResult::BudgetSpent,
        WriteResult::NoClaim,
    ];
    for result in results {
        let mut writer = EvidenceWriter::new(EVERY_MINUTES);
        let Begin::Write(record) = writer.begin(0, Some("one"), false) else {
            panic!("the first write is due");
        };
        assert!(writer.in_flight());
        writer.finish(record, &result);
        assert!(!writer.in_flight(), "{result:?} left the write in flight");
    }
}

#[test]
fn failed_write_retries_after_the_interval_from_its_attempt() {
    let mut writer = EvidenceWriter::new(EVERY_MINUTES);
    let mut sink = Sink {
        script: vec![WriteResult::Failed("lost".to_string())],
        ..Sink::default()
    };
    assert_eq!(
        writer.tick(50, Some("one"), false, &mut sink),
        Outcome::Failed("lost".to_string())
    );
    // Not remembered as written, but the interval runs from the attempt.
    assert_eq!(
        writer.tick(50 + INTERVAL - 1, Some("one"), false, &mut sink),
        Outcome::NotDue
    );
    assert_eq!(
        writer.tick(50 + INTERVAL, Some("one"), false, &mut sink),
        Outcome::Written
    );
    assert_eq!(sink.asked, vec!["one", "one"]);
}

#[test]
fn forced_write_skips_the_interval_only() {
    let mut writer = EvidenceWriter::new(EVERY_MINUTES);
    let mut sink = Sink::default();
    writer.tick(0, Some("one"), false, &mut sink);
    assert_eq!(
        writer.tick(1, Some("one"), true, &mut sink),
        Outcome::Unchanged
    );
    assert_eq!(
        writer.tick(1, Some("two"), false, &mut sink),
        Outcome::NotDue
    );
    assert_eq!(
        writer.tick(1, Some("two"), true, &mut sink),
        Outcome::Written
    );
    assert_eq!(sink.asked, vec!["one", "two"]);
}

#[test]
fn no_run_resets_the_writer() {
    let mut writer = EvidenceWriter::new(EVERY_MINUTES);
    let mut sink = Sink::default();
    writer.tick(0, Some("one"), false, &mut sink);
    assert_eq!(writer.tick(1, None, false, &mut sink), Outcome::NoRun);
    assert_eq!(
        writer.tick(2, Some("one"), false, &mut sink),
        Outcome::Written
    );
}

#[test]
fn interval_follows_the_settings() {
    let mut writer = EvidenceWriter::new(0);
    let mut sink = Sink::default();
    writer.tick(0, Some("one"), false, &mut sink);
    // Zero minutes reads as one.
    assert_eq!(
        writer.tick(59, Some("two"), false, &mut sink),
        Outcome::NotDue
    );
    assert_eq!(
        writer.tick(60, Some("two"), false, &mut sink),
        Outcome::Written
    );
    writer.set_interval(2);
    assert_eq!(
        writer.tick(150, Some("three"), false, &mut sink),
        Outcome::NotDue
    );
    assert_eq!(
        writer.tick(180, Some("three"), false, &mut sink),
        Outcome::Written
    );
}
