use bongos_hosted::set_up::{Choices, FileChange, PlannedFile};
use bongos_hosted_model::generate::{FileTarget, GeneratedFile};

use crate::regenerate::{diff_text, line_diff, question, record};

fn planned(change: FileChange, current: Option<&str>, generated: Option<&str>) -> PlannedFile {
    PlannedFile {
        path: ".github/workflows/bongos-x.yml".into(),
        target: FileTarget::WorkflowHost,
        change,
        current: current.map(str::to_string),
        generated: generated.map(|content| GeneratedFile {
            path: ".github/workflows/bongos-x.yml".into(),
            content: content.into(),
            target: FileTarget::WorkflowHost,
        }),
    }
}

#[test]
fn the_line_diff_marks_removed_and_added_lines() {
    assert_eq!(line_diff("a\nb\nc\n", "a\nx\nc\n"), "  a\n- b\n+ x\n  c\n");
    assert_eq!(line_diff("", "a\n"), "+ a\n");
    assert_eq!(line_diff("a\n", ""), "- a\n");
    assert_eq!(line_diff("a\n", "a\n"), "  a\n");
}

#[test]
fn an_edited_file_is_asked_about_and_kept_on_no() {
    let file = planned(FileChange::KeepEdited, Some("a\n# hand\n"), Some("a\n"));
    assert_eq!(question(&file).unwrap().1, "Replace");
    assert!(diff_text(&file).contains("kept unless you replace it"));
    let mut choices = Choices::default();
    record(&mut choices, &file, false);
    assert_eq!(choices, Choices::default());
    record(&mut choices, &file, true);
    assert!(choices.replace_edited.contains(&file.path));
}

#[test]
fn a_file_no_longer_generated_is_offered_and_deleted_only_on_yes() {
    let file = planned(FileChange::OfferDelete, Some("old\n"), None);
    assert_eq!(question(&file).unwrap().1, "Delete");
    assert!(diff_text(&file).contains("- old"));
    let mut choices = Choices::default();
    record(&mut choices, &file, false);
    assert!(choices.delete.is_empty());
    record(&mut choices, &file, true);
    assert!(choices.delete.contains(&file.path));
}

#[test]
fn a_stale_or_unchanged_file_is_not_asked_about() {
    assert!(question(&planned(FileChange::Replace, Some("a\n"), Some("b\n"))).is_none());
    assert!(question(&planned(FileChange::Unchanged, Some("a\n"), Some("a\n"))).is_none());
}
