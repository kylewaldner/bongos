//! Tests of the conversion of the engine's section to the details tab's types.

use bongos_work::SectionTone;

use crate::section_source::{convert, summary_line};

#[test]
fn the_section_converts_with_its_tones_and_the_summary_names_the_header() {
    use bongos_checks_model::{SectionRow, TaskSection, Tone};
    let row = |id: &str, tone, detail: &[&str]| SectionRow {
        id: id.to_string(),
        text: format!("{id} text"),
        tone,
        detail: detail.iter().map(|line| line.to_string()).collect(),
    };
    let section = TaskSection {
        title: "Checks".into(),
        header: "not done: 2 checks missing".into(),
        rows: vec![
            row("a", Tone::Success, &[]),
            row("b", Tone::Error, &["one", "two"]),
            row("c", Tone::Warning, &[]),
            row("d", Tone::Muted, &[]),
            row("e", Tone::Normal, &[]),
        ],
    };
    let converted = convert(section, vec![row("source/rows/a", Tone::Muted, &[])]);
    assert_eq!(converted.title, "Checks");
    let tones: Vec<SectionTone> = converted.rows.iter().map(|row| row.tone).collect();
    assert_eq!(
        tones,
        [
            SectionTone::Success,
            SectionTone::Error,
            SectionTone::Warning,
            SectionTone::Muted,
            SectionTone::Neutral,
            SectionTone::Muted,
        ]
    );
    assert_eq!(converted.rows[0].detail, None);
    assert_eq!(converted.rows[1].detail.as_deref(), Some("one\ntwo"));
    assert_eq!(
        summary_line(&converted.header),
        "Checks: not done: 2 checks missing"
    );
}

#[test]
fn a_flaky_note_and_its_lines_reach_the_details_tab() {
    use bongos_checks_model::{SectionRow, TaskSection, Tone};
    let section = TaskSection {
        title: "Checks".into(),
        header: "all required checks pass".into(),
        rows: vec![
            SectionRow {
                id: "tests".into(),
                text: "tests | own | required | pass, 2 flaky (rerun and passed)".into(),
                tone: Tone::Success,
                detail: vec![
                    "flaky: t::a, rerun and passed: r1, r2".into(),
                    "flaky: t::b, first time: tip r3, base r4".into(),
                ],
            },
            SectionRow {
                id: "lint".into(),
                text: "lint | own | required | fail (1 item)".into(),
                tone: Tone::Error,
                detail: vec!["regression: t::c, rerun r5 failed".into()],
            },
        ],
    };
    let converted = convert(section, Vec::new());
    assert!(
        converted.rows[0]
            .text
            .contains("pass, 2 flaky (rerun and passed)")
    );
    assert_eq!(
        converted.rows[0].detail.as_deref(),
        Some("flaky: t::a, rerun and passed: r1, r2\nflaky: t::b, first time: tip r3, base r4")
    );
    assert_eq!(
        converted.rows[1].detail.as_deref(),
        Some("regression: t::c, rerun r5 failed")
    );
}
