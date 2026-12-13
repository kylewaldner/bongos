use crate::heal_run::{FixResult, HealEnding, ReviewResult};
use crate::notes::*;
use crate::triage::{Triage, TriageAction};

fn entry(id: &str, key: &str, date: &str) -> NotesEntry {
    NotesEntry {
        date: date.into(),
        heal_id: id.into(),
        key: key.into(),
        outcome: "healed".into(),
        seen: "the prompt omits the schema".into(),
        evidence: vec!["stream.jsonl:12".into(), "policy.jsonl:3".into()],
        tried: vec![
            TriedRound {
                summary: "named the output field".into(),
                review: vec!["the field name is wrong".into(), "no test".into()],
            },
            TriedRound {
                summary: "fixed the field name".into(),
                review: Vec::new(),
            },
        ],
        worked: Some("the schema is in the prompt".into()),
        suspicions: vec!["the route may drift".into()],
        ..NotesEntry::default()
    }
}

fn two_entries() -> Notes {
    let notes = parse("", "build");
    let notes = append(
        &notes,
        entry("h1", "k1", "2026-01-01"),
        "run-1",
        Some("idle"),
    );
    append(
        &notes,
        entry("h2", "k1", "2026-01-02"),
        "run-2",
        Some("idle"),
    )
}

#[test]
fn append_then_render_then_parse_round_trips() {
    let notes = two_entries();
    let text = render(&notes);
    assert!(text.starts_with("# Healing notes: build\n\n## State of the running instance\nidle\n"));
    assert!(text.contains("- `k1`: 2 times, runs run-1, run-2; last 2026-01-02"));
    assert!(text.contains("### 2026-01-01 heal h1, key `k1`, healed"));
    assert!(text.contains(
        "- Tried: round 1 named the output field (review: the field name is wrong; no test); round 2 fixed the field name"
    ));
    assert!(
        text.contains(
            "- Seen: the prompt omits the schema; evidence stream.jsonl:12, policy.jsonl:3"
        )
    );
    let parsed = parse(&text, "ignored");
    assert_eq!(parsed, notes);
    assert_eq!(render(&parsed), text);
}

#[test]
fn a_heal_that_did_not_work_round_trips() {
    let mut failed = entry("h9", "k2", "2026-02-01");
    failed.outcome = "escalated".into();
    failed.worked = None;
    failed.did_not_work = Some("fix rounds used up".into());
    let notes = append(&parse("", "build"), failed, "run-9", None);
    let text = render(&notes);
    assert!(text.contains("- Did not work: fix rounds used up"));
    assert!(text.contains("Last heal h9 on 2026-02-01: escalated, key `k2`."));
    assert_eq!(parse(&text, "x"), notes);
}

#[test]
fn a_persons_text_is_kept_everywhere() {
    let text = "preface by a person\n\n# Healing notes: build\n\n## State of the running instance\nidle\n\n## Keys\n- `k1`: 1 time, runs run-1; last 2026-01-01\nkeep an eye on k1\n\n## Entries\nintro by a person\n\n### 2026-01-01 heal h1, key `k1`, healed\n- Seen: a cause\n- Worked: it\nPerson: this also broke on Tuesday.\n\n### a person's heading\nfree text\n\n## Lessons\n- an old lesson\nperson lesson text\n\n## Own section\nmine\n";
    let notes = parse(text, "build");
    assert_eq!(notes.head, vec!["preface by a person".to_string()]);
    assert_eq!(notes.keys_extra, vec!["keep an eye on k1".to_string()]);
    assert_eq!(notes.entries_head, vec!["intro by a person".to_string()]);
    assert_eq!(notes.lessons.len(), 2);
    assert_eq!(notes.other.len(), 1);
    let appended = append(
        &notes,
        entry("h2", "k1", "2026-01-03"),
        "run-2",
        Some("busy"),
    );
    let out = render(&appended);
    for kept in [
        "preface by a person",
        "keep an eye on k1",
        "intro by a person",
        "Person: this also broke on Tuesday.",
        "### a person's heading\nfree text",
        "- an old lesson\nperson lesson text",
        "## Own section\nmine",
    ] {
        assert!(out.contains(kept), "{kept}");
    }
    assert_eq!(parse(&out, "build"), appended);
    assert_eq!(render(&parse(&out, "build")), out);
}

#[test]
fn append_rewrites_only_the_generated_blocks() {
    let before = two_entries();
    let after = append(
        &before,
        entry("h3", "k2", "2026-01-03"),
        "run-3",
        Some("new state"),
    );
    assert_eq!(after.state, vec!["new state".to_string()]);
    assert_eq!(after.keys.len(), 2);
    assert_eq!(after.keys[0], before.keys[0]);
    assert_eq!(after.entries[..2], before.entries[..]);
    assert_eq!(after.entries.len(), 3);
    assert_eq!(after.lessons, before.lessons);
    assert_eq!(after.head, before.head);
    assert_eq!(after.other, before.other);
}

#[test]
fn compaction_moves_the_oldest_entries_into_one_line_lessons_until_it_fits() {
    let mut notes = parse("", "build");
    for n in 1..=6 {
        notes = append(
            &notes,
            entry(&format!("h{n}"), &format!("k{n}"), "2026-01-01"),
            &format!("run-{n}"),
            Some("idle"),
        );
    }
    let full = render(&notes).lines().count();
    let limit = full - 12;
    let compacted = compact(&notes, limit);
    let text = render(&compacted);
    assert!(text.lines().count() <= limit);
    let left = compacted
        .entries
        .iter()
        .filter(|stored| matches!(stored, Stored::Entry(_)))
        .count();
    assert!(left < 6 && left > 0);
    assert_eq!(compacted.lessons.len(), 6 - left);
    assert_eq!(
        compacted.lessons[0],
        "- `k1`: the prompt omits the schema; worked: the schema is in the prompt"
    );
    assert!(!text.contains("heal h1,"));
    assert!(text.contains("heal h6,"));
    assert_eq!(compacted.keys, notes.keys);
    assert_eq!(parse(&text, "build"), compacted);
    assert_eq!(compact(&compacted, limit), compacted);
    assert_eq!(compact(&notes, full), notes);
}

#[test]
fn compaction_keeps_a_persons_note_on_the_lesson_line() {
    let mut persons = entry("h1", "k1", "2026-01-01");
    persons.extra = vec!["Person: confirmed on prod".into()];
    let notes = append(&parse("", "build"), persons, "run-1", Some("idle"));
    let compacted = compact(&notes, 0);
    assert!(compacted.lessons[0].ends_with("(note: Person: confirmed on prod)"));
}

#[test]
fn an_entry_comes_from_the_structured_results() {
    let triage = Triage {
        cause: "the prompt omits the schema".into(),
        evidence: vec!["stream.jsonl:12".into()],
        layer: "prompt".into(),
        action: TriageAction::Edit,
        revise_comment: None,
        suspicions: vec!["drift".into()],
    };
    let fixes = [
        FixResult {
            summary: "first".into(),
            ..FixResult::default()
        },
        FixResult {
            summary: "second".into(),
            ..FixResult::default()
        },
    ];
    let reviews = [ReviewResult {
        node: "review".into(),
        verdict: "revise".into(),
        findings: vec!["wrong field".into()],
        session: None,
    }];
    let rounds = rounds_from_results(&fixes, &reviews);
    assert_eq!(rounds[0].review, vec!["wrong field".to_string()]);
    assert!(rounds[1].review.is_empty());
    let record = |ending: &HealEnding| {
        entry_from_heal(HealRecord {
            date: "2026-01-01",
            heal_id: "h1",
            key: "k",
            outcome: "healed",
            triage: &triage,
            rounds: rounds.clone(),
            ending,
        })
    };
    let landed = record(&HealEnding::Landable);
    assert_eq!(landed.worked.as_deref(), Some("second"));
    assert_eq!(landed.seen, triage.cause);
    assert_eq!(landed.suspicions, triage.suspicions);
    let escalated = record(&HealEnding::Escalated {
        why: "escalated: fix rounds used up".into(),
    });
    assert_eq!(escalated.worked, None);
    assert_eq!(
        escalated.did_not_work.as_deref(),
        Some("escalated: fix rounds used up")
    );
}
