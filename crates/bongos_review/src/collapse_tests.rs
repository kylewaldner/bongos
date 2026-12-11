//! Tests of which files of the all-files diff start collapsed.

use bongos_review_model::{FileStatus, PrFile};

use crate::collapse::{CollapsePolicy, CollapseReason, collapse_decision, group_digits};

fn file(path: &str, added: u64, removed: u64) -> PrFile {
    PrFile {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Modified,
        added,
        removed,
        old_oid: "1".repeat(40),
        new_oid: "2".repeat(40),
        binary: false,
    }
}

fn policy() -> CollapsePolicy {
    CollapsePolicy::new(
        40,
        1500,
        1_048_576,
        &[
            "*.lock".to_string(),
            "package-lock.json".to_string(),
            "*.min.js".to_string(),
            "vendor/**".to_string(),
        ],
    )
}

#[test]
fn a_file_collapses_above_the_changed_lines_limit_only() {
    let policy = policy();
    assert_eq!(
        collapse_decision(&file("a.rs", 750, 750), None, false, &policy),
        None
    );
    assert_eq!(
        collapse_decision(&file("a.rs", 1000, 501), None, false, &policy),
        Some(CollapseReason::Lines(1501))
    );
}

#[test]
fn a_file_collapses_above_the_blob_size_limit_only() {
    let policy = policy();
    let small = file("a.rs", 1, 1);
    assert_eq!(
        collapse_decision(&small, Some(1_048_576), false, &policy),
        None
    );
    assert_eq!(
        collapse_decision(&small, Some(1_048_577), false, &policy),
        Some(CollapseReason::Bytes(1_048_577))
    );
    // Before the blobs are read the size is unknown and does not collapse.
    assert_eq!(collapse_decision(&small, None, false, &policy), None);
}

#[test]
fn generated_files_collapse_by_pattern_or_by_attribute() {
    let policy = policy();
    for path in [
        "Cargo.lock",
        "deep/dir/yarn.lock",
        "package-lock.json",
        "web/package-lock.json",
        "static/app.min.js",
        "vendor/lib/a.rs",
    ] {
        assert_eq!(
            collapse_decision(&file(path, 1, 1), None, false, &policy),
            Some(CollapseReason::Generated),
            "{path}"
        );
    }
    assert_eq!(
        collapse_decision(&file("src/lock.rs", 1, 1), None, false, &policy),
        None
    );
    assert_eq!(
        collapse_decision(&file("src/a.txt", 1, 1), None, true, &policy),
        Some(CollapseReason::Generated)
    );
}

#[test]
fn a_binary_file_is_never_collapsed() {
    let mut binary = file("logo.lock", 0, 0);
    binary.binary = true;
    assert_eq!(
        collapse_decision(&binary, Some(u64::MAX), true, &policy()),
        None
    );
}

#[test]
fn the_placeholder_says_why_and_how_to_load() {
    assert_eq!(
        CollapseReason::Lines(1920).text(),
        "1,920 lines changed, RET loads it"
    );
    assert_eq!(
        CollapseReason::Generated.text(),
        "generated file, RET loads it"
    );
    assert_eq!(group_digits(0), "0");
    assert_eq!(group_digits(999), "999");
    assert_eq!(group_digits(1_000), "1,000");
    assert_eq!(group_digits(1_234_567), "1,234,567");
}
