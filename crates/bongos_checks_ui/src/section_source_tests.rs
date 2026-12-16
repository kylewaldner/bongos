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
