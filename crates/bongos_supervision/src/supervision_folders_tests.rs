use std::path::Path;

use crate::supervision_folders::{validate_healing, validate_supervision};

#[test]
fn a_markdown_notes_file_is_sound_and_another_kind_is_not() {
    assert!(validate_healing(Path::new("healing/build.md"), "# Healing notes: build\n").is_empty());
    let problems = validate_healing(Path::new("healing/build.txt"), "notes");
    assert_eq!(problems.len(), 1);
    assert_eq!(problems[0].path, "healing/build.txt");
}

#[test]
fn the_supervision_declarations_are_judged_by_their_parsers() {
    assert!(
        validate_supervision(
            Path::new("supervision/compatibility.toml"),
            "live = [\"workflows/*/prompts/**\"]\nstop_first = []\nshared = []\n"
        )
        .is_empty()
    );
    let bad = validate_supervision(Path::new("supervision/compatibility.toml"), "lanes = []\n");
    assert_eq!(bad.len(), 1);
    assert!(bad[0].reason.contains("unknown key `lanes`"), "{bad:?}");

    assert!(
        validate_supervision(
            Path::new("supervision/protected.toml"),
            "[[paths]]\nid = \"billing\"\nglobs = [\"billing/**\"]\nwhy = \"money\"\n"
        )
        .is_empty()
    );
    let bad = validate_supervision(
        Path::new("supervision/protected.toml"),
        "[[paths]]\nid = \"healer\"\nglobs = [\"x/**\"]\nwhy = \"again\"\n",
    );
    assert_eq!(bad.len(), 1, "a project rule cannot reuse a built-in id");
    assert_eq!(bad[0].path, "supervision/protected.toml");

    assert!(validate_supervision(Path::new("supervision/README.md"), "anything").is_empty());
}
