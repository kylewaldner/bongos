use crate::diff_list::{DiffListError, parse_diff_list};
use crate::types::FileStatus;

const A: &str = "1111111111111111111111111111111111111111";
const B: &str = "2222222222222222222222222222222222222222";
const ZERO: &str = "0000000000000000000000000000000000000000";

fn raw(old: &str, new: &str, status: &str, paths: &[&str]) -> String {
    let mut text = format!(":100644 100644 {old} {new} {status}\0");
    for path in paths {
        text.push_str(path);
        text.push('\0');
    }
    text
}

fn stat(added: &str, removed: &str, paths: &[&str]) -> String {
    match paths {
        [path] => format!("{added}\t{removed}\t{path}\0"),
        [old, new] => format!("{added}\t{removed}\t\0{old}\0{new}\0"),
        _ => unreachable!(),
    }
}

#[test]
fn an_empty_diff_is_an_empty_list() {
    assert_eq!(parse_diff_list(b""), Ok(vec![]));
}

#[test]
fn reads_added_modified_and_deleted_files() {
    let output = [
        raw(ZERO, A, "A", &["new.rs"]),
        raw(A, B, "M", &["src/lib.rs"]),
        raw(B, ZERO, "D", &["gone.rs"]),
        stat("10", "0", &["new.rs"]),
        stat("3", "2", &["src/lib.rs"]),
        stat("0", "7", &["gone.rs"]),
    ]
    .concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0].path, "new.rs");
    assert_eq!(files[0].status, FileStatus::Added);
    assert_eq!((files[0].added, files[0].removed), (10, 0));
    assert_eq!((&*files[0].old_oid, &*files[0].new_oid), (ZERO, A));
    assert_eq!(files[1].status, FileStatus::Modified);
    assert_eq!((files[1].added, files[1].removed), (3, 2));
    assert_eq!(files[1].old_path, None);
    assert_eq!(files[2].path, "gone.rs");
    assert_eq!(files[2].status, FileStatus::Deleted);
    assert_eq!(files[2].new_oid, ZERO);
}

#[test]
fn a_rename_keeps_both_paths() {
    let output = [
        raw(A, A, "R100", &["old/name.rs", "new/name.rs"]),
        raw(A, B, "R087", &["a.rs", "b.rs"]),
        stat("0", "0", &["old/name.rs", "new/name.rs"]),
        stat("4", "1", &["a.rs", "b.rs"]),
    ]
    .concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert_eq!(files[0].status, FileStatus::Renamed);
    assert_eq!(files[0].path, "new/name.rs");
    assert_eq!(files[0].old_path.as_deref(), Some("old/name.rs"));
    assert_eq!(files[1].path, "b.rs");
    assert_eq!(files[1].old_path.as_deref(), Some("a.rs"));
    assert_eq!((files[1].added, files[1].removed), (4, 1));
}

#[test]
fn a_copy_keeps_both_paths() {
    let output = [
        raw(A, A, "C075", &["src.rs", "copy.rs"]),
        stat("2", "0", &["src.rs", "copy.rs"]),
    ]
    .concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert_eq!(files[0].status, FileStatus::Copied);
    assert_eq!(files[0].old_path.as_deref(), Some("src.rs"));
}

#[test]
fn a_type_change_is_read() {
    let output = [raw(A, B, "T", &["link"]), stat("1", "1", &["link"])].concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert_eq!(files[0].status, FileStatus::TypeChanged);
}

#[test]
fn a_binary_file_is_flagged() {
    let output = [
        raw(A, B, "M", &["logo.png"]),
        raw(ZERO, B, "A", &["a.txt"]),
        stat("-", "-", &["logo.png"]),
        stat("1", "0", &["a.txt"]),
    ]
    .concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert!(files[0].binary);
    assert_eq!((files[0].added, files[0].removed), (0, 0));
    assert!(!files[1].binary);
}

#[test]
fn a_binary_rename_is_flagged() {
    let output = [
        raw(A, A, "R100", &["a.png", "b.png"]),
        stat("-", "-", &["a.png", "b.png"]),
    ]
    .concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert!(files[0].binary);
    assert_eq!(files[0].old_path.as_deref(), Some("a.png"));
}

#[test]
fn paths_with_tabs_and_newlines_are_kept() {
    let odd = "dir/with\ttab\nand newline.txt";
    let renamed = "to\t\nx";
    let output = [
        raw(ZERO, A, "A", &[odd]),
        raw(A, A, "R100", &["from\tx", renamed]),
        stat("1", "0", &[odd]),
        stat("0", "0", &["from\tx", renamed]),
    ]
    .concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert_eq!(files[0].path, odd);
    assert_eq!(files[1].path, renamed);
    assert_eq!(files[1].old_path.as_deref(), Some("from\tx"));
}

#[test]
fn a_path_that_looks_like_a_header_is_still_a_path() {
    let output = [
        raw(ZERO, A, "A", &[":100644 not a header"]),
        stat("1", "0", &[":100644 not a header"]),
    ]
    .concat();
    let files = parse_diff_list(output.as_bytes()).unwrap();
    assert_eq!(files[0].path, ":100644 not a header");
}

#[test]
fn malformed_output_is_an_error_not_a_panic() {
    let truncated = raw(A, B, "M", &["a.rs"]);
    assert_eq!(
        parse_diff_list(truncated.as_bytes()),
        Err(DiffListError::Truncated)
    );
    let unknown = [raw(A, B, "U", &["a.rs"]), stat("1", "1", &["a.rs"])].concat();
    assert_eq!(
        parse_diff_list(unknown.as_bytes()),
        Err(DiffListError::UnknownStatus('U'))
    );
    let mismatch = [raw(A, B, "M", &["a.rs"]), stat("1", "1", &["b.rs"])].concat();
    assert_eq!(
        parse_diff_list(mismatch.as_bytes()),
        Err(DiffListError::Mismatch)
    );
    let bad_counts = [raw(A, B, "M", &["a.rs"]), stat("x", "1", &["a.rs"])].concat();
    assert_eq!(
        parse_diff_list(bad_counts.as_bytes()),
        Err(DiffListError::BadNumstat)
    );
    assert_eq!(
        parse_diff_list(b":100644 zz\0a\0"),
        Err(DiffListError::BadRaw)
    );
    let extra = [
        raw(A, B, "M", &["a.rs"]),
        stat("1", "1", &["a.rs"]),
        "stray\0".to_string(),
    ]
    .concat();
    assert_eq!(
        parse_diff_list(extra.as_bytes()),
        Err(DiffListError::Mismatch)
    );
}
