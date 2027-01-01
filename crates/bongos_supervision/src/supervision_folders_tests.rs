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

/// What the `healing` and `supervision` folder validators print, byte for byte.
#[test]
fn the_healing_and_supervision_validators_print_the_text_they_always_did() {
    let check = |validate: fn(&Path, &str) -> Vec<bongos_project_repo_model::Problem>,
                 path: &str,
                 text: &str| {
        validate(Path::new(path), text)
            .iter()
            .map(|problem| format!("{}|{}", problem.path, problem.reason))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        check(validate_healing, "healing/build.txt", "notes"),
        ["healing/build.txt|healing/ holds only healing notes, which are markdown files (.md)"]
    );
    assert_eq!(
        check(
            validate_supervision,
            "supervision/compatibility.toml",
            "lanes = []\n"
        ),
        ["supervision/compatibility.toml|supervision/compatibility.toml: unknown key `lanes`"]
    );
    assert_eq!(
        check(
            validate_supervision,
            "supervision/protected.toml",
            "[[paths]]\nid = \"healer\"\nglobs = [\"x/**\"]\nwhy = \"again\"\n"
        ),
        [
            "supervision/protected.toml|supervision/protected.toml: rule \"healer\": the id is \
          already protected; a project rule can only add"
        ]
    );
}

/// What the `watchers` folder validator prints, byte for byte: the line is the span.
#[test]
fn the_watchers_validator_prints_the_text_it_always_did() {
    use crate::watch::watcher_folder::{folder_diagnostics, validate_folder};
    let check = |text: &str| {
        validate_folder(Path::new("watchers/mine.toml"), text)
            .iter()
            .map(|problem| format!("{}|{}", problem.path, problem.reason))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        check("use = \"stall\"\nbogus = 1\n"),
        ["watchers/mine.toml|line 2: unknown key `bogus`"]
    );
    assert_eq!(
        check("use = \"stall\"\nprogram = \"watchers/x.py\"\nbogus = 1\nenabled = 3\n"),
        [
            "watchers/mine.toml|line 3: unknown key `bogus`",
            "watchers/mine.toml|line 4: `enabled` must be of the right type",
        ]
    );
    assert_eq!(
        check("x = [\n"),
        ["watchers/mine.toml|line 2: not valid TOML: invalid array\nexpected `]`"]
    );
    let found = folder_diagnostics(
        Path::new("watchers/mine.toml"),
        "use = \"stall\"\nbogus = 1\n",
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].span.map(|span| span.line), Some(2));
    assert_eq!(found[0].message, "unknown key `bogus`");
}
