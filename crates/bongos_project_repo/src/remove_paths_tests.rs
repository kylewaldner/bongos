use std::path::{Path, PathBuf};

use crate::PartKind;
use crate::remove_paths::{Guards, Outcome, check_target, remove_tree};

fn guards(root: &Path) -> Guards {
    Guards {
        protected: vec![
            root.join("home"),
            root.join("home/.local/share/bongos"),
            root.join("state"),
        ],
        record_file: root.join("config/project-repositories.toml"),
        kept: Vec::new(),
    }
}

fn refused(path: &Path, others: &[PathBuf], guards: &Guards) -> bool {
    check_target(path, &PartKind::State, others, guards).is_err()
}

#[test]
fn a_relative_or_dotted_path_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let guards = guards(root);
    std::fs::create_dir_all(root.join("projects/notes/state")).unwrap();
    assert!(!refused(&root.join("projects/notes/state"), &[], &guards));
    assert!(refused(
        &root.join("projects/notes/../notes/state"),
        &[],
        &guards
    ));
    assert!(refused(&root.join("projects/notes/./state"), &[], &guards));
    assert!(refused(Path::new("projects/notes/state"), &[], &guards));
    let error = check_target(
        &root.join("projects/../home"),
        &PartKind::Files,
        &[],
        &guards,
    )
    .unwrap_err();
    assert!(error.reason.contains("files folder"), "{}", error.reason);
}

#[cfg(unix)]
#[test]
fn a_symlinked_part_is_refused_and_its_target_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("keep.txt"), b"keep").unwrap();
    std::fs::create_dir_all(root.join("projects/notes")).unwrap();
    let part = root.join("projects/notes/state");
    std::os::unix::fs::symlink(&elsewhere, &part).unwrap();
    let error = check_target(&part, &PartKind::State, &[], &guards(root)).unwrap_err();
    assert!(error.reason.contains("symbolic link"), "{}", error.reason);
    assert_eq!(std::fs::read(elsewhere.join("keep.txt")).unwrap(), b"keep");
    assert!(part.symlink_metadata().unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn a_trailing_separator_does_not_get_past_the_symlink_refusal() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("keep.txt"), b"keep").unwrap();
    std::fs::create_dir_all(root.join("projects/notes")).unwrap();
    let part = root.join("projects/notes/state");
    std::os::unix::fs::symlink(&elsewhere, &part).unwrap();
    let slashed = PathBuf::from(format!("{}/", part.display()));
    assert!(refused(&slashed, &[], &guards(root)));
    assert!(remove_tree(&slashed).is_err());
    assert_eq!(std::fs::read(elsewhere.join("keep.txt")).unwrap(), b"keep");
    assert!(part.symlink_metadata().unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn a_dot_or_dotdot_tail_does_not_empty_a_symlink_target() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let elsewhere = root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("keep.txt"), b"keep").unwrap();
    let link = root.join("link");
    std::os::unix::fs::symlink(&elsewhere, &link).unwrap();
    for tail in [".", ".."] {
        let path = PathBuf::from(format!("{}/{tail}", link.display()));
        assert!(remove_tree(&path).is_err(), "{tail}");
    }
    assert!(remove_tree(Path::new("relative/dir")).is_err());
    assert_eq!(std::fs::read(elsewhere.join("keep.txt")).unwrap(), b"keep");
    assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
}

#[cfg(unix)]
#[test]
fn a_symlink_inside_a_part_is_unlinked_and_its_target_is_untouched() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let outside_dir = root.join("outside");
    std::fs::create_dir_all(outside_dir.join("inner")).unwrap();
    std::fs::write(outside_dir.join("inner/data.txt"), b"data").unwrap();
    let outside_file = root.join("outside.txt");
    std::fs::write(&outside_file, b"file").unwrap();
    let part = root.join("part");
    std::fs::create_dir_all(part.join("sub")).unwrap();
    std::fs::write(part.join("own.txt"), b"12345").unwrap();
    std::os::unix::fs::symlink(&outside_dir, part.join("sub/to-dir")).unwrap();
    std::os::unix::fs::symlink(&outside_file, part.join("to-file")).unwrap();

    let removal = remove_tree(&part).unwrap();
    assert_eq!(removal.outcome, Outcome::Removed);
    assert_eq!(removal.bytes, 5);
    assert!(!part.exists());
    assert_eq!(
        std::fs::read(outside_dir.join("inner/data.txt")).unwrap(),
        b"data"
    );
    assert_eq!(std::fs::read(&outside_file).unwrap(), b"file");
}

#[test]
fn machine_folders_and_their_ancestors_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let guards = guards(root);
    std::fs::create_dir_all(root.join("home/.local/share/bongos")).unwrap();
    std::fs::create_dir_all(root.join("state")).unwrap();
    assert!(refused(&root.join("home"), &[], &guards));
    assert!(refused(
        &root.join("home/.local/share/bongos"),
        &[],
        &guards
    ));
    assert!(refused(&root.join("state"), &[], &guards));
    assert!(refused(&root.join("home/.local"), &[], &guards));
    assert!(refused(root, &[], &guards));
    assert!(refused(Path::new("/"), &[], &guards));
    // Inside them is fine.
    assert!(!refused(
        &root.join("home/.local/share/bongos/projects/notes"),
        &[],
        &guards
    ));
    assert!(!refused(&root.join("state/notes"), &[], &guards));
}

#[test]
fn another_projects_part_its_ancestor_and_descendant_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let guards = guards(root);
    let other = root.join("projects/other/repository");
    std::fs::create_dir_all(&other).unwrap();
    let others = vec![other.clone()];
    assert!(refused(&other, &others, &guards));
    assert!(refused(&root.join("projects/other"), &others, &guards));
    assert!(refused(&other.join("objects/pack"), &others, &guards));
    assert!(!refused(
        &root.join("projects/notes/repository"),
        &others,
        &guards
    ));
}

#[test]
fn a_part_holding_a_kept_part_or_the_record_file_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let mut guards = guards(root);
    let folder = root.join("projects/notes");
    guards.kept = vec![folder.join("files")];
    std::fs::create_dir_all(folder.join("files")).unwrap();
    assert!(refused(&folder, &[], &guards));
    assert!(refused(&folder.join("files"), &[], &guards));
    assert!(!refused(&folder.join("state"), &[], &guards));
    assert!(refused(&root.join("config"), &[], &guards));
    assert!(refused(
        &root.join("config/project-repositories.toml"),
        &[],
        &guards
    ));
}

#[cfg(unix)]
#[test]
fn read_only_files_and_folders_are_deleted_and_a_sibling_keeps_its_mode() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let sibling = root.join("sibling");
    std::fs::create_dir_all(&sibling).unwrap();
    std::fs::set_permissions(&sibling, std::fs::Permissions::from_mode(0o750)).unwrap();
    let parent_mode = std::fs::metadata(root).unwrap().permissions().mode();

    let part = root.join("part");
    let mut written = 0u64;
    for (name, size) in [
        ("a.txt", 10usize),
        ("deep/b.bin", 300),
        ("deep/deeper/c", 7),
    ] {
        let file = part.join(name);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, vec![b'x'; size]).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o444)).unwrap();
        written += size as u64;
    }
    for folder in ["deep/deeper", "deep", ""] {
        std::fs::set_permissions(part.join(folder), std::fs::Permissions::from_mode(0o555))
            .unwrap();
    }
    // A folder that cannot even be read.
    std::fs::set_permissions(
        part.join("deep/deeper"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();

    let removal = remove_tree(&part).unwrap();
    assert_eq!(removal.outcome, Outcome::Removed);
    assert_eq!(removal.bytes, written);
    assert_eq!(removal.removed_entries, 6);
    assert!(!part.exists());
    assert_eq!(
        std::fs::metadata(&sibling).unwrap().permissions().mode() & 0o777,
        0o750
    );
    assert_eq!(
        std::fs::metadata(root).unwrap().permissions().mode(),
        parent_mode
    );
    assert_eq!(remove_tree(&part).unwrap().outcome, Outcome::Missing);
}

#[test]
fn two_concurrent_removals_of_one_tree_both_succeed() {
    let dir = tempfile::tempdir().unwrap();
    for round in 0..20 {
        let tree = dir.path().join(format!("tree-{round}"));
        for branch in 0..8 {
            let folder = tree.join(format!("b{branch}/inner"));
            std::fs::create_dir_all(&folder).unwrap();
            for leaf in 0..8 {
                std::fs::write(folder.join(format!("f{leaf}")), b"abc").unwrap();
            }
        }
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let handles: Vec<_> = (0..2)
                .map(|_| {
                    scope.spawn(|| {
                        barrier.wait();
                        remove_tree(&tree)
                    })
                })
                .collect();
            let mut bytes = 0;
            for handle in handles {
                let removal = handle.join().unwrap().unwrap();
                bytes += removal.bytes;
            }
            assert_eq!(bytes, 8 * 8 * 3);
        });
        assert!(!tree.exists(), "round {round}");
    }
}
