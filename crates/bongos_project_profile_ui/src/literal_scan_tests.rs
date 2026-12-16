//! No path, drive, tool, count, schedule or threshold of any machine is in the shipped code: the
//! string literals of the two project profile crates (outside their tests), the `project_profile`
//! block of `default.json` and the shipped scheduler adapters hold no absolute home, media, mount
//! or volume path. The D3 example's neutral `/mnt/fast` is allowed. A personal deny-list may be
//! named by `BONGOS_DENYLIST_FILE`, a file outside the repository, one word or path to refuse per
//! line; the repository never holds anyone's names or paths.
//!
//! The word "profile" also never stands alone in a label: every action of the feature is in a
//! namespace that starts with `project_profile`, and no label literal is "profile" alone.

use std::path::{Path, PathBuf};

use gpui::TestAppContext;

const PATHS: &[&str] = &["/home/", "/run/media/", "/mnt/", "/Volumes/", "/Users/"];

/// The neutral drive path of the format's documentation example.
const ALLOWED: &str = "/mnt/fast";

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("the repository root")
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{}: {error}", dir.display()))
        .map(|entry| entry.unwrap().path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// The non-test source files of the two crates.
fn source_files() -> Vec<PathBuf> {
    let crates = repository().join("crates");
    let mut files = Vec::new();
    for name in [
        "bongos_project_profile",
        "bongos_project_profile_model",
        "bongos_project_profile_ui",
    ] {
        rust_files(&crates.join(name).join("src"), &mut files);
    }
    files.retain(|path| {
        let name = path.file_name().unwrap().to_string_lossy();
        !name.ends_with("_tests.rs") && name != "test_support.rs"
    });
    files
}

/// The text of `source` before its inline test module: tests sit at the end of a file, after
/// the first `#[cfg(test)]` line that opens `mod tests {`. A `#[cfg(test)] mod x;` earlier in a
/// file does not end the scan.
fn before_tests(source: &str) -> &str {
    match source.find("\n#[cfg(test)]\nmod tests {") {
        Some(at) => &source[..at],
        None => source,
    }
}

/// The string literals of Rust `source`, comments skipped, as (line, text).
fn string_literals(source: &str) -> Vec<(usize, String)> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut line = 1;
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        match c {
            '\n' => {
                line += 1;
                at += 1;
            }
            '/' if chars.get(at + 1) == Some(&'/') => {
                while at < chars.len() && chars[at] != '\n' {
                    at += 1;
                }
            }
            '/' if chars.get(at + 1) == Some(&'*') => {
                let mut depth = 0;
                while at < chars.len() {
                    if chars[at] == '/' && chars.get(at + 1) == Some(&'*') {
                        depth += 1;
                        at += 2;
                    } else if chars[at] == '*' && chars.get(at + 1) == Some(&'/') {
                        depth -= 1;
                        at += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        if chars[at] == '\n' {
                            line += 1;
                        }
                        at += 1;
                    }
                }
            }
            'r' if matches!(chars.get(at + 1), Some('"' | '#')) && !is_word(&chars, at) => {
                let mut hashes = 0;
                let mut end = at + 1;
                while chars.get(end) == Some(&'#') {
                    hashes += 1;
                    end += 1;
                }
                if chars.get(end) != Some(&'"') {
                    at += 1;
                    continue;
                }
                let start_line = line;
                let mut text = String::new();
                end += 1;
                while end < chars.len() {
                    if chars[end] == '"'
                        && (0..hashes).all(|i| chars.get(end + 1 + i) == Some(&'#'))
                    {
                        break;
                    }
                    if chars[end] == '\n' {
                        line += 1;
                    }
                    text.push(chars[end]);
                    end += 1;
                }
                out.push((start_line, text));
                at = end + 1 + hashes;
            }
            '"' => {
                let start_line = line;
                let mut text = String::new();
                at += 1;
                while at < chars.len() && chars[at] != '"' {
                    if chars[at] == '\\' {
                        at += 1;
                        if let Some(&escaped) = chars.get(at) {
                            if escaped == '\n' {
                                line += 1;
                            }
                            text.push(escaped);
                        }
                    } else {
                        if chars[at] == '\n' {
                            line += 1;
                        }
                        text.push(chars[at]);
                    }
                    at += 1;
                }
                at += 1;
                out.push((start_line, text));
            }
            '\'' => {
                // A character literal ('"', '\n', 'x') or a lifetime; skip a character literal.
                if chars.get(at + 1) == Some(&'\\') {
                    at += 2;
                    while at < chars.len() && chars[at] != '\'' {
                        at += 1;
                    }
                    at += 1;
                } else if chars.get(at + 2) == Some(&'\'') {
                    at += 3;
                } else {
                    at += 1;
                }
            }
            _ => at += 1,
        }
    }
    out
}

fn is_word(chars: &[char], at: usize) -> bool {
    at > 0 && (chars[at - 1].is_alphanumeric() || chars[at - 1] == '_')
}

/// `text` with the allowed example removed where it is a whole path component (`/mnt/fast` is
/// followed by a `/` or by nothing that continues a name), never inside `/mnt/fastest`.
fn without_allowed(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find(ALLOWED) {
        let end = at + ALLOWED.len();
        out.push_str(&rest[..at]);
        let continues = rest[end..]
            .chars()
            .next()
            .is_some_and(|next| next.is_alphanumeric() || matches!(next, '_' | '-' | '.'));
        if continues {
            out.push_str(ALLOWED);
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The absolute-path patterns `text` holds, with the allowed neutral example removed first.
fn machine_paths(text: &str) -> Vec<&'static str> {
    let text = without_allowed(text);
    PATHS
        .iter()
        .copied()
        .filter(|pattern| text.contains(pattern))
        .collect()
}

/// The lines of the deny-list file named by the environment, when one is.
fn denylist() -> Vec<String> {
    let Some(path) = std::env::var_os("BONGOS_DENYLIST_FILE") else {
        return Vec::new();
    };
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("BONGOS_DENYLIST_FILE {path:?}: {error}"))
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

fn scan(what: &str, text: &str, found: &mut Vec<String>) {
    for pattern in machine_paths(text) {
        found.push(format!("{what}: {pattern}"));
    }
    for word in denylist() {
        if text.contains(&word) {
            found.push(format!("{what}: a word of the deny-list"));
        }
    }
}

/// The `project_profile` block of `assets/settings/default.json`.
fn settings_block() -> String {
    let text = std::fs::read_to_string(repository().join("assets/settings/default.json")).unwrap();
    let start = text
        .find("\"project_profile\": {")
        .expect("default.json has a project_profile block");
    let rest = &text[start..];
    let end = rest.find("\n  },").expect("the block ends");
    rest[..end].to_string()
}

#[test]
fn the_scanner_reads_literals_and_skips_comments() {
    let source = "// \"/home/a\"\nlet a = \"x/home/y\"; let b = r#\"/Users/z\"#; /* \"/mnt/q\" */ let c = '\"'; let d = \"e\";\n";
    let found: Vec<String> = string_literals(source)
        .into_iter()
        .map(|(_, text)| text)
        .collect();
    assert_eq!(found, ["x/home/y", "/Users/z", "e"]);
    assert_eq!(machine_paths("{drive}/mnt/fast/x"), Vec::<&str>::new());
    assert_eq!(machine_paths("/mnt/slow"), ["/mnt/"]);
    assert_eq!(machine_paths("/mnt/fastest"), ["/mnt/"]);
    assert_eq!(machine_paths("/run/media/u/D"), ["/run/media/"]);
}

#[test]
fn no_literal_names_an_absolute_home_media_mount_or_volume_path() {
    let mut found = Vec::new();
    let mut literals = 0;
    for path in source_files() {
        let source = std::fs::read_to_string(&path).unwrap();
        for (line, text) in string_literals(before_tests(&source)) {
            literals += 1;
            let what = format!(
                "{}:{line}",
                path.strip_prefix(repository()).unwrap().display()
            );
            scan(&what, &text, &mut found);
        }
    }
    assert!(literals > 500, "the scan read {literals} literals");

    scan(
        "default.json project_profile",
        &settings_block(),
        &mut found,
    );

    let mut adapters = 0;
    let dir = repository().join("assets/project_profile");
    let mut stack = vec![dir];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                adapters += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                scan(&path.display().to_string(), &text, &mut found);
            }
        }
    }
    assert!(adapters >= 2, "the scan read {adapters} adapters");
    assert!(found.is_empty(), "{found:#?}");
}

/// Whether `text` is a label that says "profile" and nothing else of what it is about.
fn lone_profile(text: &str) -> bool {
    let word = text.trim().trim_end_matches(':').trim();
    word.eq_ignore_ascii_case("profile") || word.eq_ignore_ascii_case("profiles")
}

/// The files that draw a label or a message to a person: the views, the commands and the switch.
/// Literals elsewhere (a read mode's name, a token, a TOML key) are not labels.
const LABEL_FILES: &[&str] = &[
    "actions.rs",
    "install_review.rs",
    "install_view.rs",
    "installed_view.rs",
    "problems_view.rs",
    "switch.rs",
    "switch_command.rs",
    "view.rs",
];

#[test]
fn the_word_profile_never_stands_alone_in_a_label() {
    assert!(lone_profile("Profile") && lone_profile(" profile: "));
    assert!(!lone_profile("Project profile") && !lone_profile("profile.toml"));
    let mut found = Vec::new();
    let mut read = 0;
    for path in source_files() {
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if !LABEL_FILES.contains(&name.as_str()) {
            continue;
        }
        let source = std::fs::read_to_string(&path).unwrap();
        for (line, text) in string_literals(before_tests(&source)) {
            read += 1;
            if lone_profile(&text) {
                found.push(format!("{name}:{line}: {text:?}"));
            }
        }
    }
    assert!(read > 100, "the scan read {read} literals");
    assert!(found.is_empty(), "{found:#?}");
}

#[gpui::test]
fn every_command_of_the_feature_is_named_project_profile(cx: &mut TestAppContext) {
    let names: Vec<&'static str> = cx.update(|cx| {
        cx.all_action_names()
            .iter()
            .copied()
            .filter(|name| name.starts_with("project_profile"))
            .collect()
    });
    assert!(
        names.contains(&"project_profile::Install") && names.contains(&"project_profile::Verify"),
        "{names:?}"
    );
    // The palette says "project profile: <verb>": the namespace is the words "project profile"
    // and a command of the feature is in no namespace that only starts with those words.
    for name in &names {
        let (namespace, _) = name.split_once("::").unwrap();
        assert!(
            namespace == "project_profile" || namespace.starts_with("project_profile_"),
            "{name}"
        );
    }
}
