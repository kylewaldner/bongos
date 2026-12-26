use std::fs;
use std::path::Path;

use bongos_workflow_model::branch_files::FileDecl;
use sha2::{Digest, Sha256};

use crate::branch_files::collect;

fn decl(name: &str, path: &str) -> FileDecl {
    FileDecl {
        name: name.into(),
        path: path.into(),
        ..FileDecl::default()
    }
}

fn limited(name: &str, path: &str, max: u64) -> FileDecl {
    FileDecl {
        max_bytes: Some(max),
        ..decl(name, path)
    }
}

fn optional(name: &str, path: &str) -> FileDecl {
    FileDecl {
        optional: true,
        ..decl(name, path)
    }
}

fn write(root: &Path, path: &str, content: &[u8]) {
    let full = root.join(path);
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    fs::write(full, content).unwrap();
}

#[test]
fn branch_files_reads_a_present_file() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "out/a.txt", b"hello");
    let got = collect(dir.path(), &[decl("a", "out/a.txt")]).unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].name, "a");
    assert_eq!(got[0].path, "out/a.txt");
    assert_eq!(got[0].bytes, 5);
    assert!(!got[0].missing);
    assert_eq!(
        got[0].sha256,
        "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
    );
    assert_eq!(got[0].text.as_deref(), Some("hello"));
    let expected: String = Sha256::digest(b"hello")
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_eq!(got[0].sha256, expected);
}

#[test]
fn branch_files_reports_a_missing_optional_file() {
    let dir = tempfile::tempdir().unwrap();
    let got = collect(dir.path(), &[optional("a", "nope/a.txt")]).unwrap();
    assert_eq!(got.len(), 1);
    assert!(got[0].missing);
    assert_eq!(got[0].bytes, 0);
    assert_eq!(got[0].sha256, "");
    assert_eq!(got[0].text, None);
}

#[test]
fn branch_files_fails_a_missing_required_file() {
    let dir = tempfile::tempdir().unwrap();
    let error = collect(dir.path(), &[decl("a", "a.txt")]).unwrap_err();
    assert!(error.starts_with("a: a.txt is missing"), "{error}");
}

#[test]
fn branch_files_fails_a_file_over_the_limit_with_its_real_size() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.txt", &[b'x'; 100]);
    let error = collect(dir.path(), &[limited("a", "a.txt", 10)]).unwrap_err();
    assert_eq!(error, "a: a.txt is 100 bytes, above max_bytes 10 bytes");
}

#[test]
fn branch_files_names_the_real_size_of_a_large_file() {
    let dir = tempfile::tempdir().unwrap();
    let size = 1_048_576 + 262_144 + 100_000;
    write(dir.path(), "target/perf/timings.json", &vec![b'x'; size]);
    let error = collect(
        dir.path(),
        &[limited("timings", "target/perf/timings.json", 1_048_576)],
    )
    .unwrap_err();
    assert_eq!(
        error,
        "timings: target/perf/timings.json is 1.3 MiB, above max_bytes 1.0 MiB"
    );
}

#[test]
fn branch_files_accepts_a_file_exactly_at_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.txt", &[b'x'; 10]);
    let got = collect(dir.path(), &[limited("a", "a.txt", 10)]).unwrap();
    assert_eq!(got[0].bytes, 10);
    assert_eq!(got[0].text.as_deref(), Some("xxxxxxxxxx"));
}

#[test]
fn branch_files_fails_text_that_is_not_utf8() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.bin", &[0xff, 0xfe, 0x00]);
    let error = collect(dir.path(), &[optional("a", "a.bin")]).unwrap_err();
    assert_eq!(error, "a: a.bin is not UTF-8 text");
}

#[test]
fn branch_files_fails_a_directory() {
    let dir = tempfile::tempdir().unwrap();
    fs::create_dir_all(dir.path().join("out")).unwrap();
    let error = collect(dir.path(), &[optional("a", "out")]).unwrap_err();
    assert_eq!(error, "a: out is not a regular file");
}

#[test]
fn branch_files_fails_a_dot_dot_path_that_leaves_the_worktree() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("work");
    fs::create_dir_all(&root).unwrap();
    fs::write(outer.path().join("secret.txt"), "s").unwrap();
    let error = collect(&root, &[decl("a", "../secret.txt")]).unwrap_err();
    assert_eq!(error, "a: ../secret.txt leaves the worktree");
    let error = collect(&root, &[optional("b", "../nothing.txt")]).unwrap_err();
    assert_eq!(error, "b: ../nothing.txt leaves the worktree");
}

#[test]
fn branch_files_accepts_a_dot_dot_path_that_stays_inside() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.txt", b"in");
    fs::create_dir_all(dir.path().join("sub")).unwrap();
    let got = collect(dir.path(), &[decl("a", "sub/../a.txt")]).unwrap();
    assert_eq!(got[0].text.as_deref(), Some("in"));
}

#[cfg(unix)]
#[test]
fn branch_files_fails_a_link_to_a_file_outside() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("work");
    fs::create_dir_all(&root).unwrap();
    fs::write(outer.path().join("secret.txt"), "s").unwrap();
    std::os::unix::fs::symlink(outer.path().join("secret.txt"), root.join("link.txt")).unwrap();
    let error = collect(&root, &[decl("a", "link.txt")]).unwrap_err();
    assert_eq!(error, "a: link.txt leaves the worktree");
}

#[cfg(unix)]
#[test]
fn branch_files_fails_a_link_in_a_parent_folder_to_outside() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("work");
    let elsewhere = outer.path().join("elsewhere");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("a.txt"), "s").unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("dir")).unwrap();
    let error = collect(&root, &[decl("a", "dir/a.txt")]).unwrap_err();
    assert_eq!(error, "a: dir/a.txt leaves the worktree");
    let error = collect(&root, &[optional("b", "dir/none.txt")]).unwrap_err();
    assert_eq!(error, "b: dir/none.txt leaves the worktree");
}

#[cfg(unix)]
#[test]
fn branch_files_accepts_a_link_to_a_file_inside() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "real/a.txt", b"inside");
    std::os::unix::fs::symlink(dir.path().join("real/a.txt"), dir.path().join("link.txt")).unwrap();
    let got = collect(dir.path(), &[decl("a", "link.txt")]).unwrap();
    assert_eq!(got[0].text.as_deref(), Some("inside"));
    assert_eq!(got[0].bytes, 6);
}

#[cfg(unix)]
#[test]
fn branch_files_treats_a_dangling_link_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink(dir.path().join("gone.txt"), dir.path().join("link.txt")).unwrap();
    let got = collect(dir.path(), &[optional("a", "link.txt")]).unwrap();
    assert!(got[0].missing);
}

#[cfg(unix)]
#[test]
fn branch_files_fails_a_named_pipe_without_blocking() {
    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join("pipe");
    let c_path = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes()).unwrap();
    // SAFETY: `c_path` is a valid NUL-terminated path that outlives the call.
    assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
    let error = collect(dir.path(), &[decl("a", "pipe")]).unwrap_err();
    assert_eq!(error, "a: pipe is not a regular file");
}

#[cfg(unix)]
#[test]
fn branch_files_fails_a_missing_path_through_a_link_and_dot_dot_to_outside() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("work");
    let elsewhere = outer.path().join("elsewhere");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("link")).unwrap();
    let error = collect(&root, &[optional("a", "link/../x")]).unwrap_err();
    assert_eq!(error, "a: link/../x leaves the worktree");
}

#[cfg(unix)]
#[test]
fn branch_files_fails_a_dangling_link_to_outside() {
    let outer = tempfile::tempdir().unwrap();
    let root = outer.path().join("work");
    fs::create_dir_all(&root).unwrap();
    std::os::unix::fs::symlink(outer.path().join("gone.txt"), root.join("link.txt")).unwrap();
    let error = collect(&root, &[optional("a", "link.txt")]).unwrap_err();
    assert_eq!(error, "a: link.txt leaves the worktree");
}

#[test]
fn branch_files_treats_a_path_under_a_file_as_missing() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "a.txt", b"a");
    let got = collect(dir.path(), &[optional("a", "a.txt/b")]).unwrap();
    assert!(got[0].missing);
    let error = collect(dir.path(), &[decl("a", "a.txt/b")]).unwrap_err();
    assert_eq!(error, "a: a.txt/b is missing and not marked optional");
}

#[test]
fn branch_files_returns_one_report_per_declaration_in_order() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "b.txt", b"bb");
    write(dir.path(), "a.txt", b"a");
    let got = collect(
        dir.path(),
        &[
            decl("second", "b.txt"),
            optional("gone", "c.txt"),
            decl("first", "a.txt"),
        ],
    )
    .unwrap();
    let names: Vec<&str> = got.iter().map(|file| file.name.as_str()).collect();
    assert_eq!(names, ["second", "gone", "first"]);
    assert_eq!(got[0].bytes, 2);
    assert!(got[1].missing);
    assert_eq!(got[2].bytes, 1);
}

#[test]
fn branch_files_fails_the_whole_call_at_the_first_bad_file() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "ok.txt", b"ok");
    write(dir.path(), "bad.bin", &[0xff]);
    let error = collect(
        dir.path(),
        &[
            decl("ok", "ok.txt"),
            decl("bad", "bad.bin"),
            decl("absent", "absent.txt"),
        ],
    )
    .unwrap_err();
    assert_eq!(error, "bad: bad.bin is not UTF-8 text");
}

#[test]
fn branch_files_accepts_no_declarations() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(collect(dir.path(), &[]).unwrap(), vec![]);
}
