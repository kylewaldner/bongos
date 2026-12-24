use crate::bundle::{BUNDLE_SCHEMA, BundleOutput, EvidenceBundle, Fit, HistoryEntry};
use crate::evidence::{EvidenceRecord, Origin, Scope};
use crate::evidence_tests::{flaky_fail, known, record};
use crate::verdict::Verdict;

fn records() -> Vec<EvidenceRecord> {
    let mut failed = flaky_fail("r1", &["t::a"], vec![known("t::a", &["r9"])]);
    failed.origin = Some(Origin {
        request: "req-1".to_string(),
        index: 0,
        round: 1,
    });
    let mut passed = record("tests", "r2", Scope::Unscoped);
    passed.verdict = Verdict::Pass;
    vec![failed, passed]
}

fn history() -> Vec<HistoryEntry> {
    vec![
        HistoryEntry {
            signature: "sig-a".to_string(),
            flaked: true,
        },
        HistoryEntry {
            signature: "sig-b".to_string(),
            flaked: false,
        },
    ]
}

/// A bundle whose outputs are listed newest first, so oldest-first cutting is not list order.
fn bundle(newer_tail: &str, older_tail: &str) -> EvidenceBundle {
    EvidenceBundle {
        schema: BUNDLE_SCHEMA,
        result: None,
        records: records(),
        outputs: vec![
            BundleOutput {
                record: "r2".to_string(),
                tail: newer_tail.to_string(),
                truncated_bytes: 0,
            },
            BundleOutput {
                record: "r1".to_string(),
                tail: older_tail.to_string(),
                truncated_bytes: 0,
            },
        ],
        history: history(),
    }
}

const FIXTURE: &str = r#"schema = 1

[[records]]
id = "r1"
task_id = "t1"
check = "tests"
digest = "d1"
tree_key = "tree1"
tree = "tip"
key_inputs = "k1"
pin_commit = "c"
master_path = "/m"
command = ["t"]
started = "s"
ended = "e"
duration_ms = 1500
verdict = "Fail"
failing = ["t::a"]
started_by = "Person"
parts = []
cut = 0

[records.variant]
scope = "Unscoped"
parts = 1

[records.flaky]
pin_commit = "c"

[[records.flaky.tests]]
check = "tests"
key = "t::a"
signature = "sig"

[records.flaky.tests.verdict.Known]
reruns = ["r9"]

[records.origin]
request = "req-1"
index = 0
round = 1

[records.output]
Path = "/o"

[[records]]
id = "r2"
task_id = "t1"
check = "tests"
digest = "d1"
tree_key = "tree1"
tree = "tip"
key_inputs = "k1"
pin_commit = "c"
master_path = "/m"
command = ["t"]
started = "s"
ended = "e"
duration_ms = 1500
verdict = "Pass"
failing = []
started_by = "Person"
parts = []
cut = 0

[records.variant]
scope = "Unscoped"
parts = 1

[records.output]
Path = "/o"

[[outputs]]
record = "r2"
tail = """
newer
end"""
truncated_bytes = 0

[[outputs]]
record = "r1"
tail = 'older "quoted"'
truncated_bytes = 0

[[history]]
signature = "sig-a"
flaked = true

[[history]]
signature = "sig-b"
flaked = false
"#;

#[test]
fn remote_evidence_bundle_round_trips_byte_for_byte() {
    let built = bundle("newer\nend", "older \"quoted\"");
    assert_eq!(built.to_toml().unwrap(), FIXTURE);
    let parsed = EvidenceBundle::parse(FIXTURE).unwrap();
    assert_eq!(parsed, built);
    assert_eq!(parsed.to_toml().unwrap(), FIXTURE);
}

#[test]
fn a_bundle_carries_its_steps_result_and_fit_never_cuts_it() {
    let result = "{\"verdict\":\"fail\",\"summary\":\"0 of 1 checks passed\"}".to_string();
    let mut built = EvidenceBundle {
        result: Some(result.clone()),
        ..bundle("newer\nend", "older")
    };
    let text = built.to_toml().unwrap();
    assert!(text.starts_with("schema = 1\nresult = "), "{text}");
    assert_eq!(EvidenceBundle::parse(&text).unwrap(), built);

    let _ = built.fit(1).unwrap();
    assert_eq!(built.result, Some(result));
    // A bundle written before results were carried reads as one with none.
    assert_eq!(EvidenceBundle::parse(FIXTURE).unwrap().result, None);
}

#[test]
fn remote_evidence_bundle_an_empty_bundle_round_trips() {
    let empty = EvidenceBundle::default();
    let text = empty.to_toml().unwrap();
    assert_eq!(EvidenceBundle::parse(&text).unwrap(), empty);
    assert_eq!(EvidenceBundle::parse("schema = 1\n").unwrap(), empty);
}

fn size(bundle: &EvidenceBundle) -> usize {
    bundle.to_toml().unwrap().len()
}

/// Everything `fit` must never cut.
fn kept(bundle: &EvidenceBundle) -> (Vec<EvidenceRecord>, Vec<HistoryEntry>, Vec<String>) {
    (
        bundle.records.clone(),
        bundle.history.clone(),
        bundle.outputs.iter().map(|o| o.record.clone()).collect(),
    )
}

#[test]
fn remote_evidence_bundle_fit_leaves_a_bundle_that_fits_alone() {
    let mut fitted = bundle(&"b".repeat(100), &"a".repeat(100));
    let before = fitted.clone();
    assert_eq!(fitted.fit(size(&before)).unwrap(), Fit::Fits);
    assert_eq!(fitted, before);
}

#[test]
fn remote_evidence_bundle_fit_cuts_the_oldest_tail_first() {
    let older = "a".repeat(100) + "END";
    let mut fitted = bundle(&"b".repeat(100), &older);
    let before = fitted.clone();
    let limit = size(&before) - 30;
    assert_eq!(fitted.fit(limit).unwrap(), Fit::Fits);
    assert!(size(&fitted) <= limit);
    assert_eq!(kept(&fitted), kept(&before));
    // The newer output is untouched; the older one lost bytes from its start only.
    assert_eq!(fitted.outputs[0], before.outputs[0]);
    let cut = &fitted.outputs[1];
    assert!(older.ends_with(&cut.tail));
    assert_eq!(cut.truncated_bytes as usize, older.len() - cut.tail.len());
    assert!((30..=35).contains(&cut.truncated_bytes), "{cut:?}");
    let failed = &fitted.records[0];
    assert_eq!(failed.failing, ["t::a"]);
    assert_eq!(failed.verdict, Verdict::Fail);
    assert!(failed.flaky.is_some());
}

#[test]
fn remote_evidence_bundle_fit_moves_to_the_next_tail_once_the_oldest_is_empty() {
    let mut fitted = bundle(&"b".repeat(100), &"a".repeat(100));
    let before = fitted.clone();
    let limit = size(&before) - 150;
    assert_eq!(fitted.fit(limit).unwrap(), Fit::Fits);
    assert!(size(&fitted) <= limit);
    assert_eq!(kept(&fitted), kept(&before));
    assert_eq!(fitted.outputs[1].tail, "");
    assert_eq!(fitted.outputs[1].truncated_bytes, 100);
    let newer = &fitted.outputs[0];
    assert!(!newer.tail.is_empty());
    assert_eq!(newer.truncated_bytes as usize, 100 - newer.tail.len());
}

#[test]
fn remote_evidence_bundle_fit_cuts_on_char_boundaries() {
    let mut fitted = bundle("", &"é".repeat(50));
    let before = fitted.clone();
    // An odd cut would split a two-byte character.
    let limit = size(&before) - 7;
    assert_eq!(fitted.fit(limit).unwrap(), Fit::Fits);
    let cut = &fitted.outputs[1];
    assert_eq!(cut.truncated_bytes % 2, 0);
    assert!(cut.tail.chars().all(|c| c == 'é'));
    assert_eq!(cut.tail.len() + cut.truncated_bytes as usize, 100);
}

#[test]
fn remote_evidence_bundle_fit_that_cannot_fit_cuts_every_tail_and_says_so() {
    let mut fitted = bundle(&"b".repeat(100), &"a".repeat(100));
    let before = fitted.clone();
    let result = fitted.fit(10).unwrap();
    assert_eq!(
        result,
        Fit::TooLarge {
            bytes: size(&fitted)
        }
    );
    assert_eq!(kept(&fitted), kept(&before));
    for output in &fitted.outputs {
        assert_eq!(output.tail, "");
        assert_eq!(output.truncated_bytes, 100);
    }
}
