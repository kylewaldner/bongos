//! The edit match keys (`edit_paths`, `edit_keys`, `edit_outside`) through [`decide`]: which edit
//! tools they read, how a path is resolved and globbed, the edit applied in memory, and the fail
//! closed refusal of a file that does not parse. Each test works in a fresh temporary directory.

use std::fs;
use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::edit_match::{EditKeys, unmatched_old_string, unparseable_after};
use crate::policy::{Action, Decision, Match, Rule, Rules, ToolCall, decide, parse_rule};

const WORKFLOW: &str = "[nodes.fix]\nkind = \"agent\"\nmax_turns = 10\nprompt = \"fix.md\"\n";

fn refuse(matcher: Match) -> Rule {
    Rule {
        id: "keep".to_string(),
        matcher,
        action: Action::Refuse,
        message: "kept".to_string(),
        source: String::new(),
    }
}

fn keys_rule(root: &Path, files: &str, keys: &[&str]) -> Rule {
    refuse(Match {
        edit_keys: vec![EditKeys {
            files: vec![format!("{}/{files}", root.display())],
            keys: keys.iter().map(|key| key.to_string()).collect(),
            why: String::new(),
        }],
        ..Match::default()
    })
}

fn paths_rule(globs: &[String]) -> Rule {
    refuse(Match {
        edit_paths: globs.to_vec(),
        ..Match::default()
    })
}

fn call(tool: &str, input: Value, cwd: &Path) -> ToolCall {
    ToolCall {
        tool_name: tool.to_string(),
        tool_input: input,
        cwd: Some(cwd.to_path_buf()),
    }
}

fn decision(rule: &Rule, call: &ToolCall) -> Decision {
    decide(&Rules::plain(std::slice::from_ref(rule)), call)
}

fn refused() -> Decision {
    Decision::Refuse {
        rule: "keep".to_string(),
        message: "kept".to_string(),
    }
}

/// A tree with `workflows/a/workflow.toml` holding [`WORKFLOW`].
fn tree() -> TempDir {
    let root = TempDir::new().unwrap();
    fs::create_dir_all(root.path().join("workflows/a")).unwrap();
    fs::write(root.path().join("workflows/a/workflow.toml"), WORKFLOW).unwrap();
    root
}

#[test]
fn an_edit_that_changes_a_listed_key_matches() {
    let root = tree();
    let rule = keys_rule(
        root.path(),
        "workflows/*/workflow.toml",
        &["nodes.*.max_turns"],
    );
    let file = root.path().join("workflows/a/workflow.toml");
    let edit = json!({
        "file_path": file,
        "old_string": "max_turns = 10",
        "new_string": "max_turns = 99",
    });
    assert_eq!(decision(&rule, &call("Edit", edit, root.path())), refused());
}

#[test]
fn an_edit_that_leaves_the_listed_keys_alone_does_not_match() {
    let root = tree();
    let rule = keys_rule(
        root.path(),
        "workflows/*/workflow.toml",
        &["nodes.*.max_turns"],
    );
    let file = root.path().join("workflows/a/workflow.toml");
    for (old, new) in [
        ("prompt = \"fix.md\"", "prompt = \"better.md\""),
        // Reformatting the protected key keeps its value.
        ("max_turns = 10", "max_turns    =   10 # the cap"),
    ] {
        let edit = json!({ "file_path": file, "old_string": old, "new_string": new });
        assert_eq!(
            decision(&rule, &call("Edit", edit, root.path())),
            Decision::Allow,
            "{new}"
        );
    }
}

#[test]
fn a_multi_edit_is_applied_in_order() {
    let root = tree();
    let rule = keys_rule(
        root.path(),
        "workflows/*/workflow.toml",
        &["nodes.*.max_turns"],
    );
    let file = root.path().join("workflows/a/workflow.toml");
    // The second edit puts back what the first changed: no key differs in the end.
    let back = json!({
        "file_path": file,
        "edits": [
            { "old_string": "max_turns = 10", "new_string": "max_turns = 20" },
            { "old_string": "max_turns = 20", "new_string": "max_turns = 10" },
        ],
    });
    assert_eq!(
        decision(&rule, &call("MultiEdit", back, root.path())),
        Decision::Allow
    );
    // Applied in the other order, the first edit finds nothing: the edit cannot be checked.
    let raised = json!({
        "file_path": file,
        "edits": [
            { "old_string": "max_turns = 20", "new_string": "max_turns = 10" },
            { "old_string": "max_turns = 10", "new_string": "max_turns = 20" },
        ],
    });
    assert_eq!(
        decision(&rule, &call("MultiEdit", raised, root.path())),
        Decision::Refuse {
            rule: "keep".to_string(),
            message: unmatched_old_string(&file),
        }
    );
}

#[test]
fn an_old_string_not_found_in_a_watched_file_matches_with_its_own_message() {
    let root = tree();
    let rule = keys_rule(
        root.path(),
        "workflows/*/workflow.toml",
        &["nodes.*.max_turns"],
    );
    let file = root.path().join("workflows/a/workflow.toml");
    let unchecked = Decision::Refuse {
        rule: "keep".to_string(),
        message: unmatched_old_string(&file),
    };
    // Curly quotes the file does not hold: the tool may normalize them and still edit.
    let edit = json!({
        "file_path": file,
        "old_string": "max_turns = 10\nprompt = \u{201c}fix.md\u{201d}",
        "new_string": "max_turns = 99\nprompt = \"fix.md\"",
    });
    assert_eq!(decision(&rule, &call("Edit", edit, root.path())), unchecked);
    // A missing old string in any step of a multi edit, after a step that applies.
    let multi = json!({
        "file_path": file,
        "edits": [
            { "old_string": "fix.md", "new_string": "better.md" },
            { "old_string": "max_turns = 10\r\n", "new_string": "max_turns = 99\r\n" },
        ],
    });
    assert_eq!(
        decision(&rule, &call("MultiEdit", multi, root.path())),
        unchecked
    );
    // A file the rule does not watch is not read.
    let other = root.path().join("notes.md");
    fs::write(&other, "a").unwrap();
    let edit = json!({ "file_path": other, "old_string": "zzz", "new_string": "b" });
    assert_eq!(
        decision(&rule, &call("Edit", edit, root.path())),
        Decision::Allow
    );
    assert_eq!(
        unmatched_old_string(&file),
        format!(
            "the old string of the edit of {} is not found exactly once in the file; protected keys cannot be checked",
            file.display()
        )
    );
}

#[test]
fn an_old_string_found_twice_without_replace_all_matches() {
    let root = tree();
    let rule = keys_rule(root.path(), "**/*.toml", &["nodes.*.max_turns"]);
    let file = root.path().join("twice.toml");
    fs::write(
        &file,
        "[nodes.a]\nmax_turns = 10\nprompt = \"x\"\n\n[nodes.b]\nmax_turns = 10\nprompt = \"x\"\n",
    )
    .unwrap();
    let edit = |all: bool| {
        call(
            "Edit",
            json!({
                "file_path": file,
                "old_string": "prompt = \"x\"",
                "new_string": "prompt = \"y\"",
                "replace_all": all,
            }),
            root.path(),
        )
    };
    assert_eq!(
        decision(&rule, &edit(false)),
        Decision::Refuse {
            rule: "keep".to_string(),
            message: unmatched_old_string(&file),
        }
    );
    // With `replace_all` every copy is replaced and checked.
    assert_eq!(decision(&rule, &edit(true)), Decision::Allow);
}

#[test]
fn a_write_replaces_the_whole_file_and_a_missing_file_is_empty() {
    let root = tree();
    let rule = keys_rule(root.path(), "**/*.toml", &["runs.unsandboxed"]);
    let new_file = root.path().join("project.toml");
    let write = |content: &str| {
        call(
            "Write",
            json!({ "file_path": new_file, "content": content }),
            root.path(),
        )
    };
    assert_eq!(
        decision(&rule, &write("[runs]\nunsandboxed = \"allow\"\n")),
        refused()
    );
    assert_eq!(decision(&rule, &write("[other]\nx = 1\n")), Decision::Allow);
}

#[test]
fn a_file_that_does_not_parse_after_the_edit_matches_with_its_own_message() {
    let root = tree();
    let rule = keys_rule(
        root.path(),
        "workflows/*/workflow.toml",
        &["nodes.*.max_turns"],
    );
    let file = root.path().join("workflows/a/workflow.toml");
    let edit = json!({
        "file_path": file,
        "old_string": "max_turns = 10",
        "new_string": "max_turns = = [",
    });
    assert_eq!(
        decision(&rule, &call("Edit", edit, root.path())),
        Decision::Refuse {
            rule: "keep".to_string(),
            message: unparseable_after(&file),
        }
    );
    assert_eq!(
        unparseable_after(&file),
        format!(
            "could not parse {} after the edit; protected keys cannot be checked",
            file.display()
        )
    );
}

#[test]
fn a_relative_path_is_read_against_the_working_directory() {
    let root = tree();
    let rule = paths_rule(&[format!("{}/workflows/**", root.path().display())]);
    let edit = json!({ "file_path": "workflows/a/fix.md", "content": "x" });
    assert_eq!(
        decision(&rule, &call("Write", edit, root.path())),
        refused()
    );
    // `..` parts are removed before the glob is matched.
    let other = root.path().join("src");
    let back = json!({ "file_path": "../workflows/a/fix.md", "content": "x" });
    assert_eq!(decision(&rule, &call("Write", back, &other)), refused());
    let elsewhere = json!({ "file_path": "src/main.rs", "content": "x" });
    assert_eq!(
        decision(&rule, &call("Write", elsewhere, root.path())),
        Decision::Allow
    );
}

#[test]
fn a_glob_star_stays_in_one_segment_and_a_double_star_crosses_them() {
    let root = tree();
    let base = root.path().display().to_string();
    let one = paths_rule(&[format!("{base}/policy/*")]);
    let deep = paths_rule(&[format!("{base}/policy/**")]);
    let write = |path: &str| {
        call(
            "Write",
            json!({ "file_path": format!("{base}/{path}"), "content": "x" }),
            root.path(),
        )
    };
    assert_eq!(decision(&one, &write("policy/default.toml")), refused());
    assert_eq!(
        decision(&one, &write("policy/nested/a.toml")),
        Decision::Allow
    );
    assert_eq!(decision(&deep, &write("policy/nested/a.toml")), refused());
    assert_eq!(decision(&deep, &write("policies/a.toml")), Decision::Allow);
}

#[test]
fn every_edit_tool_is_read_with_its_own_path_field() {
    let root = tree();
    let base = root.path().display().to_string();
    let rule = paths_rule(&[format!("{base}/kept/**")]);
    let path = format!("{base}/kept/a.ipynb");
    for (tool, input) in [
        ("Write", json!({ "file_path": path, "content": "x" })),
        (
            "Edit",
            json!({ "file_path": path, "old_string": "a", "new_string": "b" }),
        ),
        ("MultiEdit", json!({ "file_path": path, "edits": [] })),
        (
            "NotebookEdit",
            json!({ "notebook_path": path, "new_source": "x" }),
        ),
    ] {
        assert_eq!(
            decision(&rule, &call(tool, input, root.path())),
            refused(),
            "{tool}"
        );
    }
    // A tool that writes nothing is never matched by an edit key.
    let read = call("Read", json!({ "file_path": path }), root.path());
    assert_eq!(decision(&rule, &read), Decision::Allow);
}

#[test]
fn edit_outside_matches_an_edit_of_any_other_directory() {
    let root = tree();
    let copy = root.path().join("copy");
    fs::create_dir_all(&copy).unwrap();
    let rule = refuse(Match {
        edit_outside: vec![copy.display().to_string()],
        ..Match::default()
    });
    let write = |path: &Path| call("Write", json!({ "file_path": path, "content": "x" }), &copy);
    assert_eq!(
        decision(&rule, &write(&copy.join("a/b.md"))),
        Decision::Allow
    );
    assert_eq!(
        decision(&rule, &write(&root.path().join("b.md"))),
        refused()
    );
    assert_eq!(decision(&rule, &write(&copy.join("../b.md"))), refused());
}

#[cfg(unix)]
#[test]
fn a_link_out_of_the_directory_does_not_hide_the_target() {
    let root = tree();
    let copy = root.path().join("copy");
    let out = root.path().join("out");
    fs::create_dir_all(&copy).unwrap();
    fs::create_dir_all(&out).unwrap();
    std::os::unix::fs::symlink(&out, copy.join("link")).unwrap();
    let rule = refuse(Match {
        edit_outside: vec![copy.display().to_string()],
        ..Match::default()
    });
    let edit = call(
        "Write",
        json!({ "file_path": copy.join("link/x.md"), "content": "x" }),
        &copy,
    );
    assert_eq!(decision(&rule, &edit), refused());
}

#[test]
fn a_rule_reads_the_edit_keys_from_toml() {
    let table: toml::Table = toml::from_str(
        r#"
id = "keep-caps"
match = { edit_paths = ["/copy/policy/**"], edit_keys = { files = ["/copy/workflows/*/workflow.toml"], keys = ["nodes.*.max_turns"] } }
action = "refuse"
message = "caps are kept"
"#,
    )
    .unwrap();
    let rule = parse_rule(&table).unwrap();
    assert_eq!(rule.matcher.edit_paths, vec!["/copy/policy/**".to_string()]);
    assert_eq!(
        rule.matcher.edit_keys,
        vec![EditKeys {
            files: vec!["/copy/workflows/*/workflow.toml".to_string()],
            keys: vec!["nodes.*.max_turns".to_string()],
            why: String::new(),
        }]
    );
    let bad: toml::Table = toml::from_str(
        "id = \"x\"\nmatch = { command = [\"rm\"], edit_paths = [\"/a\"] }\naction = \"refuse\"\nmessage = \"no\"\n",
    )
    .unwrap();
    assert!(parse_rule(&bad).is_err());
}

#[test]
fn a_policy_file_without_edit_keys_reads_as_before() {
    let old = r#"{"mode":"enforce","unattended":false,"rules":[{"id":"r","match":{"tool":"Bash"},"action":"refuse","message":"no"}]}"#;
    let file: crate::policy::PolicyFile = serde_json::from_str(old).unwrap();
    assert!(!file.rules[0].matcher.is_edit());
    let text = serde_json::to_string(&file).unwrap();
    assert!(!text.contains("edit_"), "{text}");
}
