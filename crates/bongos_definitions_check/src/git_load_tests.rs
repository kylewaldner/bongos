//! The files of `definitions/` read from a commit through git equal the files the disk loader
//! reads from a checkout of the same commit.

use std::fs;
use std::path::Path;

use bongos_definitions_check_model::DefinitionFiles;
use bongos_project_repo::{Git, Identity, definition_files_at};
use bongos_project_repo_model::checks::SizeLimits;
use futures::executor::block_on;

use crate::load_checkout;

const LANE_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\n\
                          rules = [\"implement\"]\n\n[rules.implement]\nworkflow = \"implement\"\n";

const IMPLEMENT: &str = "schema = 1\nname = \"implement\"\nstart = \"work\"\n\n[nodes.work]\n\
                         kind = \"agent\"\nprompt = \"work.md\"\nroutes = [{ to = \"done\" }]\n\n\
                         [ends.done]\nkind = \"success\"\n";

fn write(root: &Path, path: &str, bytes: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
    fs::write(path, bytes).expect("write");
}

fn git() -> Git {
    Git::locate().expect("git is installed").isolated()
}

/// The paths and the bytes of `files`, in path order.
fn contents(files: &DefinitionFiles) -> Vec<(String, Vec<u8>)> {
    files
        .paths()
        .into_iter()
        .map(|path| (path.to_string(), files.read(path).expect("listed").to_vec()))
        .collect()
}

#[test]
fn the_files_read_through_git_equal_the_files_read_from_disk() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = fs::canonicalize(dir.path()).expect("canonicalize");
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0xff, 0x00, 0xfe];
    write(
        &root,
        "definitions/project.toml",
        b"schema = 1\nid = \"p\"\n",
    );
    write(&root, "definitions/lanes/lanes.toml", LANE_TABLE.as_bytes());
    write(
        &root,
        "definitions/workflows/implement/workflow.toml",
        IMPLEMENT.as_bytes(),
    );
    write(
        &root,
        "definitions/workflows/implement/work.md",
        b"Read the plan.\n",
    );
    write(&root, "definitions/notes.txt", b"an unknown file\n");
    write(&root, "definitions/documents/logo.PNG", png);
    // What the disk loader reports and leaves out is left out through git too.
    write(&root, "definitions/binary.dat", &[0xff, 0xfe, 0x00]);
    write(&root, "definitions/big.md", &[b'x'; 500]);
    #[cfg(unix)]
    std::os::unix::fs::symlink("project.toml", root.join("definitions/link.toml")).expect("link");
    // Outside definitions/ nothing is read.
    write(&root, "README.md", b"outside\n");

    let git = git();
    block_on(git.init_repo(&root, "main")).expect("init");
    let commit = block_on(git.commit_all(&root, "fixture", &Identity::default())).expect("commit");

    let limits = SizeLimits {
        text_file_limit_bytes: 400,
        image_limit_bytes: 400,
    };
    let (from_disk, _) = load_checkout(&root, &limits).expect("loads from disk");
    let from_git = block_on(definition_files_at(&git, &root, &commit, &limits)).expect("git read");

    let disk = contents(&from_disk);
    let paths: Vec<&str> = disk.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "definitions/documents/logo.PNG",
            "definitions/lanes/lanes.toml",
            "definitions/notes.txt",
            "definitions/project.toml",
            "definitions/workflows/implement/work.md",
            "definitions/workflows/implement/workflow.toml",
        ]
    );
    assert_eq!(contents(&from_git), disk);

    // What the disk loader reports as a problem is recorded as skipped through git, so the open
    // check refuses it as the command does.
    let (_, problems) = load_checkout(&root, &limits).expect("loads from disk");
    let mut reported: Vec<String> = problems
        .iter()
        .map(|(_, problem)| bongos_definitions_check_model::shown_file(problem))
        .collect();
    reported.sort();
    let mut skipped: Vec<String> = from_git
        .skipped()
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    skipped.sort();
    assert_eq!(
        skipped,
        [
            "definitions/big.md",
            "definitions/binary.dat",
            "definitions/link.toml"
        ]
    );
    assert_eq!(skipped, reported);
}
