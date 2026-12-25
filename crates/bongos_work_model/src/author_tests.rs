use std::path::{Path, PathBuf};

use crate::{AgentInput, Author, AuthorKind, PersonAtKeyboard};

#[test]
fn a_person_read_back_is_only_claimed() {
    let mut person = Author::person("Sam");
    person.run = Some("run-1".to_string());
    person.proposal = Some(("task-1".to_string(), 3));
    assert_eq!(person.kind(), AuthorKind::Person);

    let json = serde_json::to_string(&person).unwrap();
    assert!(json.contains(r#""kind":"person""#), "{json}");
    let back: Author = serde_json::from_str(&json).unwrap();
    assert_eq!(back.kind(), AuthorKind::PersonClaimed);
    assert_eq!(back.name, "Sam");
    assert_eq!(back.run.as_deref(), Some("run-1"));
    assert_eq!(back.proposal, Some(("task-1".to_string(), 3)));

    // A claimed person writes the same kind and stays claimed.
    let again: Author = serde_json::from_str(&serde_json::to_string(&back).unwrap()).unwrap();
    assert_eq!(again, back);
}

#[test]
fn hand_written_person_json_is_claimed() {
    let author: Author = serde_json::from_str(r#"{"kind":"person"}"#).unwrap();
    assert_eq!(author.kind(), AuthorKind::PersonClaimed);
    assert_eq!(author.name, "");
}

#[test]
fn other_kinds_round_trip() {
    for author in [
        Author::agent("planner"),
        Author::workflow("linear sync"),
        Author::healer("healer"),
        Author::unattributed("state store"),
    ] {
        let back: Author = serde_json::from_str(&serde_json::to_string(&author).unwrap()).unwrap();
        assert_eq!(back, author);
    }
}

#[test]
fn an_unknown_kind_is_refused() {
    assert!(serde_json::from_str::<Author>(r#"{"kind":"person-claimed"}"#).is_err());
}

#[test]
fn a_marker_built_inside_agent_input_is_refused_and_outside_is_not() {
    assert!(!AgentInput::active());
    assert!(!PersonAtKeyboard::on_this_thread().is_refused());
    {
        let _guard = AgentInput::scope();
        assert!(AgentInput::active());
        assert!(PersonAtKeyboard::on_this_thread().is_refused());
    }
    assert!(!AgentInput::active());
    assert!(!PersonAtKeyboard::on_this_thread().is_refused());
}

#[test]
fn the_test_markers_say_whether_they_are_refused() {
    let _guard = AgentInput::scope();
    assert!(!PersonAtKeyboard::for_test().is_refused());
    assert!(PersonAtKeyboard::for_test_refused().is_refused());
}

#[test]
fn agent_input_scopes_nest() {
    let outer = AgentInput::scope();
    let inner = AgentInput::scope();
    assert!(AgentInput::active());
    drop(inner);
    assert!(AgentInput::active());
    assert!(PersonAtKeyboard::on_this_thread().is_refused());
    drop(outer);
    assert!(!AgentInput::active());
}

#[test]
fn a_panic_inside_agent_input_ends_the_scope() {
    let result = std::panic::catch_unwind(|| {
        let _guard = AgentInput::scope();
        assert!(AgentInput::active());
        panic!("agent input failed");
    });
    assert!(result.is_err());
    assert!(!AgentInput::active());
    assert!(!PersonAtKeyboard::on_this_thread().is_refused());
}

#[test]
fn another_thread_does_not_see_the_agent_input_scope() {
    let _guard = AgentInput::scope();
    assert!(AgentInput::active());
    let (active, refused) = std::thread::spawn(|| {
        (
            AgentInput::active(),
            PersonAtKeyboard::on_this_thread().is_refused(),
        )
    })
    .join()
    .expect("the thread ran");
    assert!(!active);
    assert!(!refused);
    assert!(AgentInput::active());
}

/// Every file outside test code that takes a `PersonAtKeyboard` parameter (by value, `&` or
/// `&mut`), with how many such parameters it has, relative to the workspace's `crates/`
/// directory. A marker built while agent input runs is refused; `Context::at_keyboard` and
/// `Context::proven` author it as the attached agent, and the other direct consumers listed here
/// refuse a refused marker in later work. The list makes a new consumer visible so it is checked
/// too.
const MARKER_PARAMETERS: &[(&str, usize)] = &[
    ("bongos_approvals/src/grants.rs", 2),
    ("bongos_approvals/src/window.rs", 8),
    ("bongos_authority/src/flip.rs", 1),
    ("bongos_authority/src/view.rs", 3),
    ("bongos_project_profile/src/confirmation.rs", 1),
    ("bongos_project_profile_ui/src/install_view.rs", 1),
    ("bongos_project_repo/src/master.rs", 2),
    ("bongos_project_repo/src/quick_edit.rs", 1),
    ("bongos_unattended/src/deferred_approvals.rs", 1),
    // `Context::at_keyboard`, which authors a refused marker as the attached agent.
    ("bongos_work_model/src/commands.rs", 1),
    ("bongos_workflow/src/deferred_approval.rs", 1),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "tests" && name != "test" {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

fn is_test_file(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    name.contains("_tests") || name == "tests.rs" || name == "test_support.rs"
}

/// The source without line comments and without inline `#[cfg(test)] mod ... { ... }` blocks.
fn non_test_code(text: &str) -> String {
    let without_comments: String = text
        .lines()
        .map(|line| match line.find("//") {
            Some(index) => &line[..index],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut code = String::new();
    let mut rest = without_comments.as_str();
    while let Some(start) = rest.find("#[cfg(test)]") {
        code.push_str(&rest[..start]);
        let after = &rest[start + "#[cfg(test)]".len()..];
        let trimmed = after.trim_start();
        if !trimmed.starts_with("mod ") {
            code.push_str("#[cfg(test)]");
            rest = after;
            continue;
        }
        let Some(open) = trimmed.find(['{', ';']) else {
            rest = "";
            break;
        };
        if trimmed.as_bytes()[open] == b';' {
            rest = &trimmed[open + 1..];
            continue;
        }
        let mut depth = 0usize;
        let mut end = trimmed.len();
        for (index, character) in trimmed[open..].char_indices() {
            match character {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + index + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &trimmed[end..];
    }
    code.push_str(rest);
    code
}

/// The index just past the bracket that closes the one at `open`.
fn closing(code: &str, open: usize, opening: u8, closing: u8) -> Option<usize> {
    let mut depth = 0usize;
    for (index, &byte) in code.as_bytes().iter().enumerate().skip(open) {
        let arrow = closing == b'>' && index > 0 && code.as_bytes()[index - 1] == b'-';
        if byte == opening {
            depth += 1;
        } else if byte == closing && !arrow {
            depth -= 1;
            if depth == 0 {
                return Some(index + 1);
            }
        }
    }
    None
}

/// Whether a parameter list's entry is typed `PersonAtKeyboard`, `&PersonAtKeyboard` or
/// `&mut PersonAtKeyboard`, under any path.
fn is_marker_parameter(parameter: &str) -> bool {
    let Some((_, ty)) = parameter.split_once(':') else {
        return false;
    };
    let ty = ty.trim();
    let ty = ty.strip_prefix('&').map_or(ty, |ty| {
        let ty = ty.trim_start();
        ty.strip_prefix("mut ").unwrap_or(ty).trim_start()
    });
    ty.rsplit("::").next() == Some("PersonAtKeyboard")
}

/// How many function parameters in `code` are typed as a marker.
fn marker_parameters(code: &str) -> usize {
    let mut count = 0;
    let mut search = 0;
    while let Some(found) = code[search..].find("fn ") {
        let start = search + found;
        search = start + 3;
        let word_start = start == 0
            || !(code.as_bytes()[start - 1].is_ascii_alphanumeric()
                || code.as_bytes()[start - 1] == b'_');
        if !word_start {
            continue;
        }
        let mut cursor = search;
        let bytes = code.as_bytes();
        while cursor < bytes.len()
            && (bytes[cursor].is_ascii_alphanumeric() || bytes[cursor] == b'_')
        {
            cursor += 1;
        }
        if cursor == search {
            continue;
        }
        if bytes.get(cursor) == Some(&b'<') {
            let Some(after) = closing(code, cursor, b'<', b'>') else {
                continue;
            };
            cursor = after;
        }
        if bytes.get(cursor) != Some(&b'(') {
            continue;
        }
        let Some(end) = closing(code, cursor, b'(', b')') else {
            continue;
        };
        let parameters = &code[cursor + 1..end - 1];
        let mut depth = 0i32;
        let mut piece = String::new();
        let mut previous = ' ';
        for character in parameters.chars().chain([',']) {
            match character {
                '(' | '<' | '[' => depth += 1,
                '>' if previous == '-' => {}
                ')' | '>' | ']' => depth -= 1,
                _ => {}
            }
            previous = character;
            if character == ',' && depth == 0 {
                if is_marker_parameter(&piece) {
                    count += 1;
                }
                piece.clear();
            } else {
                piece.push(character);
            }
        }
        search = end;
    }
    count
}

#[test]
fn the_marker_parameter_census_counts_the_parameter_shapes() {
    let code = non_test_code(
        "fn a(marker: PersonAtKeyboard) {}\n\
         pub fn b<T: Clone>(x: T, marker: &bongos_work_model::PersonAtKeyboard) {}\n\
         fn c(&self, marker: &mut PersonAtKeyboard, other: Option<PersonAtKeyboard>) {}\n\
         // fn d(marker: PersonAtKeyboard) {}\n\
         struct S { marker: PersonAtKeyboard }\n\
         #[cfg(test)]\nmod tests { fn e(marker: PersonAtKeyboard) { if true {} } }\n\
         fn f(marker: PersonAtKeyboard) {}\n\
         fn g<F: Fn() -> u8>(f: F, marker: PersonAtKeyboard) {}\n\
         fn h(f: impl Fn() -> u8, marker: &PersonAtKeyboard) {}",
    );
    assert_eq!(marker_parameters(&code), 6);
}

#[test]
fn every_marker_parameter_is_in_the_census() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory")
        .to_path_buf();
    let mut files = Vec::new();
    for crate_dir in std::fs::read_dir(&crates).expect("read crates").flatten() {
        rust_files(&crate_dir.path().join("src"), &mut files);
    }
    let mut found = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&crates)
            .expect("under crates")
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&relative) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        if !text.contains("PersonAtKeyboard") {
            continue;
        }
        let count = marker_parameters(&non_test_code(&text));
        if count > 0 {
            found.push((relative, count));
        }
    }
    found.sort();
    let mut listed: Vec<(String, usize)> = MARKER_PARAMETERS
        .iter()
        .map(|(file, count)| (file.to_string(), *count))
        .collect();
    listed.sort();
    let mut table = String::new();
    for (file, count) in &found {
        table.push_str(&format!("    (\"{file}\", {count}),\n"));
    }
    assert!(
        found == listed,
        "the files that take a PersonAtKeyboard parameter changed. Check that each new consumer \
         refuses a refused marker (see `PersonAtKeyboard::is_refused`), then set \
         MARKER_PARAMETERS in crates/bongos_work_model/src/author_tests.rs to:\n{table}"
    );
}
