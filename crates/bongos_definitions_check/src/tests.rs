use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use bongos_definitions_check_model::{Diagnostic, Group, Report, render_json, render_text};
use bongos_project_repo_model::checks::SizeLimits;

use crate::load::{FileReader, FsReader, load_checkout_with};
use crate::{LOAD_RULE, LoadError, load_checkout};

/// Reads through the file system, counting each path it is asked for, and fails the paths in
/// `fail`.
#[derive(Default)]
struct CountingReader {
    reads: Mutex<BTreeMap<PathBuf, usize>>,
    fail: Vec<PathBuf>,
}

impl CountingReader {
    fn reads_of(&self, path: &Path) -> usize {
        self.reads
            .lock()
            .map(|reads| reads.get(path).copied().unwrap_or(0))
            .unwrap_or(0)
    }

    fn all_reads(&self) -> BTreeMap<PathBuf, usize> {
        self.reads
            .lock()
            .map(|reads| reads.clone())
            .unwrap_or_default()
    }
}

impl FileReader for CountingReader {
    fn read(&self, path: &Path, limit: u64) -> io::Result<Vec<u8>> {
        if let Ok(mut reads) = self.reads.lock() {
            *reads.entry(path.to_path_buf()).or_insert(0) += 1;
        }
        if self.fail.iter().any(|fail| fail == path) {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied, "denied"));
        }
        FsReader.read(path, limit)
    }
}

/// A new checkout with the given `definitions/` files; returns the folder and its canonical path.
fn checkout(files: &[(&str, &[u8])]) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    fs::create_dir(root.join("definitions")).expect("definitions");
    for (path, bytes) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
        fs::write(path, bytes).expect("write");
    }
    (dir, root)
}

fn problem(file: &str, message: &str) -> (Group, Diagnostic) {
    (Group::Definitions, crate::load_problem(file, message))
}

#[test]
fn each_file_is_read_once() {
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0xff, 0x00, 0xfe];
    let (_dir, root) = checkout(&[
        ("definitions/project.toml", b"name = \"p\"\n"),
        ("definitions/sub/a.toml", b"a = 1\n"),
        ("definitions/sub/deeper/b.md", b"# b\n"),
        ("definitions/documents/logo.PNG", png),
        ("definitions/bad.toml", &[b'x', 0xff, 0xfe]),
        ("definitions/big.toml", b"0123456789abcdef"),
    ]);
    let limits = SizeLimits {
        text_file_limit_bytes: 12,
        image_limit_bytes: 100,
    };
    let reader = CountingReader::default();
    let (files, problems) = load_checkout_with(&root, &limits, &reader).expect("load");

    assert_eq!(
        files.paths(),
        vec![
            "definitions/documents/logo.PNG",
            "definitions/project.toml",
            "definitions/sub/a.toml",
            "definitions/sub/deeper/b.md",
        ]
    );
    assert_eq!(files.reads(), 0);
    assert_eq!(files.read("definitions/documents/logo.PNG"), Some(png));
    for path in files.paths() {
        assert_eq!(reader.reads_of(&root.join(path)), 1, "{path}");
    }
    // The non-UTF-8 file is read once and refused; the oversize one is never opened.
    assert_eq!(reader.reads_of(&root.join("definitions/bad.toml")), 1);
    assert_eq!(reader.reads_of(&root.join("definitions/big.toml")), 0);
    assert_eq!(reader.all_reads().len(), 5);
    assert_eq!(
        problems,
        vec![
            problem("definitions/bad.toml", "not valid UTF-8 text"),
            problem(
                "definitions/big.toml",
                "16 bytes, over the text file limit of 12 bytes; not read"
            ),
        ]
    );
}

#[cfg(unix)]
#[test]
fn symlink_to_outside_is_a_problem_and_not_read() {
    use std::os::unix::fs::symlink;

    let (_dir, root) = checkout(&[("definitions/real.toml", b"a = 1\n")]);
    let outside_dir = tempfile::tempdir().expect("outside");
    let outside = fs::canonicalize(outside_dir.path()).expect("canonicalize");
    fs::write(outside.join("secret.toml"), b"secret = 1\n").expect("write");
    fs::create_dir(outside.join("folder")).expect("folder");
    fs::write(outside.join("folder/inner.toml"), b"inner = 1\n").expect("write");
    let definitions = root.join("definitions");
    symlink(outside.join("secret.toml"), definitions.join("link.toml")).expect("link");
    symlink(outside.join("folder"), definitions.join("linked")).expect("dir link");
    symlink(root.join("nowhere.toml"), definitions.join("dangling.toml")).expect("dangling");
    symlink(
        definitions.join("real.toml"),
        definitions.join("inside.toml"),
    )
    .expect("inside");

    let reader = CountingReader::default();
    let (files, problems) =
        load_checkout_with(&root, &SizeLimits::default(), &reader).expect("load");

    assert_eq!(files.paths(), vec!["definitions/real.toml"]);
    let reads = reader.all_reads();
    assert_eq!(
        reads.keys().cloned().collect::<Vec<_>>(),
        vec![definitions.join("real.toml")]
    );
    assert_eq!(reader.reads_of(&outside.join("secret.toml")), 0);
    assert_eq!(
        problems,
        vec![
            problem(
                "definitions/dangling.toml",
                "a symbolic link whose target does not exist; not followed"
            ),
            problem(
                "definitions/inside.toml",
                "a symbolic link; links are not followed"
            ),
            problem(
                "definitions/link.toml",
                "a symbolic link to outside the checkout; not followed"
            ),
            problem(
                "definitions/linked",
                "a symbolic link to outside the checkout; not followed"
            ),
        ]
    );
}

#[test]
fn unreadable_file_is_reported_while_others_load() {
    let (_dir, root) = checkout(&[
        ("definitions/a.toml", b"a = 1\n"),
        ("definitions/b.toml", b"b = 1\n"),
        ("definitions/c.toml", b"c = 1\n"),
    ]);
    let reader = CountingReader {
        fail: vec![root.join("definitions/b.toml")],
        ..CountingReader::default()
    };
    let (files, problems) =
        load_checkout_with(&root, &SizeLimits::default(), &reader).expect("load");

    assert_eq!(
        files.paths(),
        vec!["definitions/a.toml", "definitions/c.toml"]
    );
    assert_eq!(
        problems,
        vec![problem("definitions/b.toml", "cannot read: denied")]
    );
    assert_eq!(reader.reads_of(&root.join("definitions/b.toml")), 1);
    assert_eq!(problems[0].1.rule, LOAD_RULE);
    assert_eq!(problems[0].1.file, "b.toml");
    let report = Report::new("/repo", problems, Vec::new(), Vec::new(), Vec::new());
    assert!(
        render_text(&report)
            .starts_with("Definitions\ndefinitions/b.toml: load: cannot read: denied\n")
    );
    assert!(render_json(&report).contains(
        "\"file\": \"definitions/b.toml\",\n      \"line\": null,\n      \"rule\": \"load\",\n      \"message\": \"cannot read: denied\",\n      \"group\": \"definitions\""
    ));
}

/// Every entry under `root` (the root too): its bytes when it is a file, its length and its
/// modification time.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (Option<Vec<u8>>, u64, SystemTime)> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        let metadata = fs::symlink_metadata(&path).expect("metadata");
        let bytes = if metadata.is_file() {
            Some(fs::read(&path).expect("read"))
        } else {
            None
        };
        if metadata.is_dir() {
            for entry in fs::read_dir(&path).expect("read_dir") {
                stack.push(entry.expect("entry").path());
            }
        }
        out.insert(
            path,
            (bytes, metadata.len(), metadata.modified().expect("mtime")),
        );
    }
    out
}

#[test]
fn checkout_bytes_and_mtimes_are_unchanged() {
    let (_dir, root) = checkout(&[
        ("README.md", b"outside definitions\n"),
        ("definitions/project.toml", b"name = \"p\"\n"),
        ("definitions/sub/a.toml", b"a = 1\n"),
        ("definitions/bad.toml", &[0xff]),
    ]);
    fs::create_dir(root.join("definitions/empty")).expect("empty");
    let before = snapshot(&root);
    let (files, problems) = load_checkout(&root, &SizeLimits::default()).expect("load");
    let after = snapshot(&root);

    assert_eq!(before, after);
    assert_eq!(files.len(), 2);
    assert_eq!(problems.len(), 1);
}

#[test]
fn missing_directory_is_no_checkout() {
    let dir = tempfile::tempdir().expect("tempdir");
    let missing = dir.path().join("missing");
    assert_eq!(
        load_checkout(&missing, &SizeLimits::default()).err(),
        Some(LoadError::NoCheckout)
    );
    let file = dir.path().join("file");
    fs::write(&file, b"not a folder").expect("write");
    assert_eq!(
        load_checkout(&file, &SizeLimits::default()).err(),
        Some(LoadError::NoCheckout)
    );
}

#[test]
fn missing_definitions_is_no_definitions() {
    let dir = tempfile::tempdir().expect("tempdir");
    assert_eq!(
        load_checkout(dir.path(), &SizeLimits::default()).err(),
        Some(LoadError::NoDefinitions)
    );
    fs::write(dir.path().join("definitions"), b"a file").expect("write");
    assert_eq!(
        load_checkout(dir.path(), &SizeLimits::default()).err(),
        Some(LoadError::NoDefinitions)
    );
}

#[test]
fn empty_definitions_is_empty() {
    let (_dir, root) = checkout(&[]);
    let reader = CountingReader::default();
    let (files, problems) =
        load_checkout_with(&root, &SizeLimits::default(), &reader).expect("load");
    assert!(files.is_empty());
    assert!(problems.is_empty());
    assert!(reader.all_reads().is_empty());
}

/// The sources of this crate and of the model crate name no way to start a process or reach the
/// network, and the command's own source (which exits with `ExitCode`, so only the network needles
/// apply to it) names no way to reach the network. The needles are built with `concat!` so this file
/// does not match itself.
#[test]
fn guard_finds_no_process_use() {
    let needles = [
        concat!("std::", "process"),
        concat!("Command", "::new"),
        concat!("smol::", "process"),
    ];
    let network_needles = [
        concat!("Tcp", "Stream"),
        concat!("Udp", "Socket"),
        concat!("req", "west"),
        concat!("http_", "client"),
    ];
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let roots = [
        manifest.join("src"),
        manifest.join("../bongos_definitions_check_model/src"),
    ];
    let mut sources = Vec::new();
    for root in &roots {
        let mut stack = vec![root.clone()];
        while let Some(path) = stack.pop() {
            if path.is_dir() {
                for entry in fs::read_dir(&path).expect("read_dir") {
                    stack.push(entry.expect("entry").path());
                }
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                sources.push(path);
            }
        }
    }
    assert!(sources.len() >= 4, "found too few sources: {sources:?}");
    let command = manifest.join("../bongos_headless/src/project_check.rs");
    assert!(command.is_file(), "missing {}", command.display());
    let mut found = Vec::new();
    for source in &sources {
        let text = fs::read_to_string(source).expect("read source");
        for needle in needles.iter().chain(&network_needles) {
            if text.contains(needle) {
                found.push(format!("{}: {needle}", source.display()));
            }
        }
    }
    let text = fs::read_to_string(&command).expect("read command source");
    for needle in network_needles {
        if text.contains(needle) {
            found.push(format!("{}: {needle}", command.display()));
        }
    }
    assert!(found.is_empty(), "process or network use found: {found:?}");
}

#[cfg(unix)]
#[test]
fn fs_reader_refuses_a_link_and_a_folder_handed_to_it_directly() {
    let (_dir, root) = checkout(&[("definitions/a.toml", b"x = 1\n")]);
    let link = root.join("definitions/link.toml");
    std::os::unix::fs::symlink(root.join("definitions/a.toml"), &link).expect("symlink");
    assert!(FsReader.read(&link, 100).is_err());
    assert!(FsReader.read(&root.join("definitions"), 100).is_err());
    assert_eq!(
        FsReader
            .read(&root.join("definitions/a.toml"), 100)
            .expect("read"),
        b"x = 1\n"
    );
    assert!(FsReader.read(&root.join("definitions/a.toml"), 3).is_err());
}
