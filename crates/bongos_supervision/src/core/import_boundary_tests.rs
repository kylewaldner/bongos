//! Heal and roll meet only in `core`: no file of `roll` or `core` names `heal`, and no file of
//! `heal` or `core` names `roll`, through a `crate::`, `super::` or `use` path.

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

const THIS_FILE: &str = "import_boundary_tests.rs";

fn src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// The `.rs` files of module `module`: its `<module>.rs` and every file under `<module>/`.
fn files_of(module: &str) -> Vec<PathBuf> {
    let mut files = vec![src().join(format!("{module}.rs"))];
    let mut dirs = vec![src().join(module)];
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                dirs.push(path);
            } else if path.extension().is_some_and(|extension| extension == "rs") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

/// The file stems of module `module`'s files under `<module>/`.
fn stems_of(module: &str) -> BTreeSet<String> {
    files_of(module)
        .iter()
        .filter(|path| path.parent() != Some(src().as_path()))
        .filter_map(|path| Some(path.file_stem()?.to_str()?.to_string()))
        .collect()
}

/// The names a path of module `from` may not hold to stay off module `to`: `to` and the stems of
/// its files, less the ones `from` has itself.
fn forbidden_names(from: &str, to: &str) -> BTreeSet<String> {
    let own = stems_of(from);
    let mut names: BTreeSet<String> = stems_of(to).difference(&own).cloned().collect();
    names.insert(to.to_string());
    names
}

/// `text` with its comments blanked out (line, doc and block comments).
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    let mut block = 0usize;
    let mut in_string = false;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        if block > 0 {
            if c == '*' && next == Some('/') {
                block -= 1;
                i += 2;
            } else if c == '/' && next == Some('*') {
                block += 1;
                i += 2;
            } else {
                if c == '\n' {
                    out.push('\n');
                }
                i += 1;
            }
            continue;
        }
        if in_string {
            out.push(c);
            if c == '\\' {
                if let Some(next) = next {
                    out.push(next);
                }
                i += 2;
                continue;
            }
            if c == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }
        // A character literal of a quote or an escape (`'"'`, `'\"'`) opens no string.
        if c == '\'' && next == Some('"') && chars.get(i + 2) == Some(&'\'') {
            out.extend(&chars[i..i + 3]);
            i += 3;
        } else if c == '\'' && next == Some('\\') && chars.get(i + 3) == Some(&'\'') {
            out.extend(&chars[i..i + 4]);
            i += 4;
        } else if c == '"' {
            in_string = true;
            out.push(c);
            i += 1;
        } else if c == '/' && next == Some('/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if c == '/' && next == Some('*') {
            block += 1;
            i += 2;
        } else {
            out.push(c);
            i += 1;
        }
    }
    out
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The path that starts at byte `start` of `text`, with its `{ .. }` groups, as text.
fn path_at(text: &str, start: usize) -> &str {
    let mut depth = 0usize;
    let mut end = start;
    for (offset, c) in text[start..].char_indices() {
        let at = start + offset;
        match c {
            '{' => depth += 1,
            '}' if depth == 0 => break,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = at + 1;
                    break;
                }
            }
            ',' | ' ' | '\n' | '\r' | '\t' | '*' if depth > 0 => {}
            ':' => {}
            c if is_ident(c) => {}
            _ => break,
        }
        end = at + c.len_utf8();
    }
    &text[start..end]
}

/// The paths of `text` that start at `crate::` or `super::`, and the paths of its `use` items
/// that start at `self` or a module name of `local` (not an outside crate's).
fn paths(text: &str, local: &BTreeSet<String>) -> Vec<String> {
    let text = strip_comments(text);
    let mut found = Vec::new();
    let starts_word = |at: usize| {
        text[..at]
            .chars()
            .next_back()
            .is_none_or(|previous| !is_ident(previous) && previous != ':')
    };
    for prefix in ["crate::", "super::"] {
        for (at, _) in text.match_indices(prefix) {
            if starts_word(at) {
                found.push(path_at(&text, at).to_string());
            }
        }
    }
    for (at, _) in text.match_indices("use ") {
        if !starts_word(at) {
            continue;
        }
        let rest = text[at + 4..].trim_start();
        let start = text.len() - rest.len();
        let path = path_at(&text, start);
        let first: String = path.chars().take_while(|c| is_ident(*c)).collect();
        // `crate::` and `super::` paths were found above.
        if first == "self" || local.contains(&first) {
            found.push(path.to_string());
        }
    }
    found
}

/// The paths of `text` that hold one of `names`.
fn crossings(text: &str, names: &BTreeSet<String>) -> Vec<String> {
    paths(text, names)
        .into_iter()
        .filter(|path| {
            path.split(|c: char| !is_ident(c))
                .any(|segment| names.contains(segment))
        })
        .collect()
}

#[test]
fn heal_and_roll_meet_only_in_core() {
    let rules = [
        ("heal", vec!["roll"]),
        ("roll", vec!["heal"]),
        ("core", vec!["heal", "roll"]),
    ];
    let mut problems = Vec::new();
    for (from, tos) in rules {
        let files = files_of(from);
        assert!(files.len() > 1, "the files of {from} were not found");
        for to in tos {
            let names = forbidden_names(from, to);
            assert!(names.len() > 1, "the files of {to} were not found");
            for file in &files {
                if file.file_name().is_some_and(|name| name == THIS_FILE) {
                    continue;
                }
                let text = fs::read_to_string(file).unwrap();
                for path in crossings(&text, &names) {
                    problems.push(format!(
                        "{} names {to}: {path}",
                        file.strip_prefix(src()).unwrap_or(file).display()
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// The names the crate root re-exports from module `module`: the items of its `pub use
/// <module>::..;` lines.
fn root_names_of(module: &str) -> BTreeSet<String> {
    let root = strip_comments(&fs::read_to_string(src().join("bongos_supervision.rs")).unwrap());
    let prefix = format!("pub use {module}::");
    let mut names = BTreeSet::new();
    for statement in root.split(';') {
        let statement = statement.trim();
        let Some(path) = statement.strip_prefix(&prefix) else {
            continue;
        };
        let items = match path.split_once('{') {
            Some((_, group)) => group.trim_end_matches('}').to_string(),
            None => path.rsplit("::").next().unwrap_or_default().to_string(),
        };
        for item in items.split(',') {
            let item = item.trim();
            let item = item.rsplit(" as ").next().unwrap_or(item).trim();
            if !item.is_empty() && item != "self" {
                names.insert(item.to_string());
            }
        }
    }
    names
}

/// The first segment of every `crate::` path of `text`, and of each member of a `crate::{..}`
/// group.
fn crate_root_items(text: &str) -> Vec<String> {
    let text = strip_comments(text);
    let first = |part: &str| -> String {
        part.trim()
            .chars()
            .take_while(|c| is_ident(*c))
            .collect::<String>()
    };
    let mut found = Vec::new();
    for (at, _) in text.match_indices("crate::") {
        let before = text[..at].chars().next_back();
        if before.is_some_and(|c| is_ident(c) || c == ':') {
            continue;
        }
        let rest = &text[at + "crate::".len()..];
        if let Some(group) = rest.strip_prefix('{') {
            let mut depth = 0usize;
            let mut member = String::new();
            for c in group.chars() {
                match c {
                    '{' => depth += 1,
                    '}' if depth == 0 => break,
                    '}' => depth -= 1,
                    _ => {}
                }
                if c == ',' && depth == 0 {
                    found.push(first(&member));
                    member.clear();
                } else if depth == 0 {
                    member.push(c);
                }
            }
            found.push(first(&member));
        } else {
            found.push(first(rest));
        }
    }
    found.retain(|item| !item.is_empty());
    found
}

#[test]
fn heal_and_roll_do_not_use_each_others_root_names() {
    let rules = [
        ("heal", "roll"),
        ("core", "roll"),
        ("roll", "heal"),
        ("core", "heal"),
    ];
    let mut problems = Vec::new();
    for (from, to) in rules {
        let names = root_names_of(to);
        assert!(!names.is_empty(), "the root names of {to} were not found");
        for file in files_of(from) {
            if file.file_name().is_some_and(|name| name == THIS_FILE) {
                continue;
            }
            let text = fs::read_to_string(&file).unwrap();
            for item in crate_root_items(&text) {
                if names.contains(&item) {
                    problems.push(format!(
                        "{} names {to}'s root re-export: crate::{item}",
                        file.strip_prefix(src()).unwrap_or(&file).display()
                    ));
                }
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn every_form_of_a_crossing_is_found() {
    let names: BTreeSet<String> = ["heal", "heal_wiring"].map(String::from).into();
    let found = |text: &str| crossings(text, &names);
    assert_eq!(found("use crate::heal::heal_wiring::HealContext;").len(), 1);
    assert_eq!(found("use crate::{core::rerun, heal::hand_off};").len(), 1);
    assert_eq!(
        found("use crate::{\n    core::rerun,\n    heal::{hand_off, heal_rows},\n};").len(),
        1
    );
    assert_eq!(found("let x = crate::heal_wiring::install(cx);").len(), 1);
    assert_eq!(found("use super::super::heal::x;").len(), 1);
    assert_eq!(found("fn f() { super::heal_wiring::f() }").len(), 1);
    assert_eq!(found("use heal::x;").len(), 1);
    assert_eq!(found("use self::heal::x;").len(), 1);
    assert!(found("use bongos_supervision_model::heal::LOG_PREFIX;").is_empty());
    assert!(found("let a = bongos_supervision_model::heal::LOG_PREFIX;").is_empty());
    assert!(found("use crate::core::heal_store::HEAL_NAMESPACE;").is_empty());
    assert!(found("// use crate::heal::x;\n/* crate::heal::y */").is_empty());
    assert!(found("/// [`crate::heal::x`]").is_empty());
    assert!(found("let s = \"// \"; let t = crate::core::x;").is_empty());
}
