//! Message pins: the exact output of the definitions check over a corpus of project trees, kept as
//! files so a change to any message shows up as a readable difference.
//!
//! The corpus is `src/fixtures/pins/<case>/`. A case holds a checkout (`definitions/...`), an
//! optional `facts` file and the expected output:
//!
//! - `expected/pools-on/` and `expected/pools-off/`: the output with `pools.enabled` on and off
//!   (every other gated feature the check knows is on in both).
//! - `text`: `render_text` of the report; `json`: `render_json` of it; `landing`: what landing
//!   check 1 prints, one `to_string()` of each problem per line.
//!
//! In an expected file a line that starts with `# ` is a comment: it is skipped when comparing,
//! and when the files are regenerated it stays above the line that follows it. A comment of
//! `# false problem: removed by the needs change` or `# false problem: removed by the lane keys
//! change` marks a line the check prints today although the declaring feature accepts it (the
//! node `needs` and the lane table keys are validated through process statics that only the
//! app's start fills).
//!
//! The `facts` file is optional: one `name: values` line per fact the machine gave, values
//! separated by commas (`workflow_layers: a, b`, `mcp_servers.claude: github`,
//! `mcp_servers.codex: x`, `mcp_exclude: github`, `open_projects: id=Title`). Without the file no
//! fact is given. Lines starting with `#` are skipped.
//!
//! Run with `BONGOS_UPDATE_PINS=1` to write the expected files instead of comparing; a plain run
//! only compares. All cases run in one test, one after the other.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use bongos_definitions_check_model::{DefinitionFiles, render_json, render_text};
use bongos_project_repo::{
    CheckSettings, OwnedTreeFiles, RuleContext, entry_problems_in_tree, schema_check_files,
};
use bongos_project_repo_model::checks::{
    SizeLimits, approval_policy_problems, landing_declaration_problems,
};
use bongos_workflow_model::definition::AgentKind;

use crate::{MachineFacts, check, load_checkout, rule_set};

const UPDATE_VARIABLE: &str = "BONGOS_UPDATE_PINS";

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src/fixtures/pins")
}

/// The shipped settings with the gated features on, and `pools.enabled` as given.
fn settings(pools: bool) -> CheckSettings {
    CheckSettings::shipped()
        .with("unattended_runs.enabled", true.into())
        .with("graph_edits.enabled", true.into())
        .with("supervision.enabled", true.into())
        .with("pools.enabled", pools.into())
}

fn list(values: &str) -> Vec<String> {
    values
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
        .collect()
}

fn facts_of(case: &Path) -> MachineFacts {
    let mut facts = MachineFacts::none();
    let Ok(text) = fs::read_to_string(case.join("facts")) else {
        return facts;
    };
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, values) = line.split_once(':').expect("a `name: values` line");
        let values = list(values);
        match name.trim() {
            "workflow_layers" => facts.workflow_layers = Some(values.into_iter().collect()),
            "mcp_exclude" => facts.mcp_exclude = Some(values),
            "mcp_servers.claude" | "mcp_servers.codex" => {
                let agent = if name.trim().ends_with("claude") {
                    AgentKind::Claude
                } else {
                    AgentKind::Codex
                };
                facts
                    .mcp_servers
                    .get_or_insert_with(BTreeMap::new)
                    .insert(agent, values.into_iter().collect::<BTreeSet<_>>());
            }
            "open_projects" => {
                facts.open_projects = Some(
                    values
                        .into_iter()
                        .map(|value| {
                            let (id, title) = value.split_once('=').expect("`id=Title`");
                            (id.to_string(), title.to_string())
                        })
                        .collect(),
                );
            }
            other => panic!("unknown fact {other:?} in {}", case.display()),
        }
    }
    facts
}

/// What landing check 1 prints for `files`: the layout and definition problems, the project's
/// declarations and approval policy and `[[landing.checks]]` entries, then what the folder
/// validators find, each problem through its `Display` on its own line.
fn landing_text(files: &DefinitionFiles, settings: &CheckSettings) -> String {
    let owned = OwnedTreeFiles::from_files(files.paths().into_iter().filter_map(|path| {
        let relative = path.strip_prefix("definitions/")?;
        Some((relative.to_string(), files.read(path)?.to_vec()))
    }));
    let view = owned.view();
    let rules = rule_set(&RuleContext::new(settings.clone()));
    let stamps = rules.stamp_paths();
    let mut problems = schema_check_files(
        view.paths.iter().map(String::as_str),
        view.files.to_vec(),
        &[],
        &rules,
        &stamps,
    );
    if let Ok(definitions) = view.parse()
        && let Some(project) = &definitions.project
    {
        let amending: Vec<&str> = rules.amending_names().collect();
        problems.extend(landing_declaration_problems(project, &amending));
        problems.extend(approval_policy_problems(project));
        problems.extend(entry_problems_in_tree(&definitions, &rules));
    }
    for (path, bytes) in view.folder_files {
        problems.extend(rules.folder_file_problems(path, bytes));
    }
    problems
        .iter()
        .map(|problem| format!("{problem}\n"))
        .collect()
}

/// The three outputs of one case under one setting: file name and content.
fn outputs(case: &Path, pools: bool) -> Vec<(&'static str, String)> {
    let (files, load_problems) =
        load_checkout(case, &SizeLimits::default()).expect("the case holds definitions/");
    assert!(
        load_problems.is_empty(),
        "{}: {load_problems:?}",
        case.display()
    );
    let settings = settings(pools);
    let report = check(&files, &facts_of(case), &settings);
    vec![
        ("text", render_text(&report)),
        ("json", render_json(&report)),
        ("landing", landing_text(&files, &settings)),
    ]
}

fn is_comment(line: &str) -> bool {
    line.starts_with("# ")
}

fn without_comments(text: &str) -> Vec<&str> {
    text.lines().filter(|line| !is_comment(line)).collect()
}

/// `actual` with each comment run of `old` put back above the line it preceded.
fn with_comments(old: &str, actual: &str) -> String {
    let mut comments: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    let mut pending = Vec::new();
    for line in old.lines() {
        if is_comment(line) {
            pending.push(line);
        } else {
            if !pending.is_empty() {
                comments.insert(line, std::mem::take(&mut pending));
            }
        }
    }
    let mut out = String::new();
    for line in actual.lines() {
        for comment in comments.get(line).into_iter().flatten() {
            out.push_str(comment);
            out.push('\n');
        }
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// A readable difference: the first lines that differ, each side as it stands.
fn difference(expected: &[&str], actual: &[&str]) -> String {
    let mut out = format!(
        "  expected {} lines, got {}\n",
        expected.len(),
        actual.len()
    );
    let mut shown = 0;
    for index in 0..expected.len().max(actual.len()) {
        let want = expected.get(index).copied();
        let got = actual.get(index).copied();
        if want != got {
            out.push_str(&format!(
                "  line {}:\n    - {}\n    + {}\n",
                index + 1,
                want.unwrap_or("<missing>"),
                got.unwrap_or("<missing>")
            ));
            shown += 1;
            if shown == 5 {
                out.push_str("  ...\n");
                break;
            }
        }
    }
    out
}

fn cases() -> Vec<PathBuf> {
    let mut cases: Vec<PathBuf> = fs::read_dir(corpus())
        .expect("the pins corpus")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_dir())
        .collect();
    cases.sort();
    cases
}

#[test]
fn the_check_prints_what_the_pins_record() {
    let update = std::env::var_os(UPDATE_VARIABLE).is_some();
    let cases = cases();
    assert!(cases.len() >= 20, "found only {} cases", cases.len());
    let mut failures = String::new();
    for case in &cases {
        let name = case.file_name().expect("name").to_string_lossy();
        for (setting, pools) in [("pools-on", true), ("pools-off", false)] {
            for (file, actual) in outputs(case, pools) {
                assert!(
                    !actual.lines().any(is_comment),
                    "{name}/{setting}/{file} prints a line the pins would read as a comment"
                );
                let path = case.join("expected").join(setting).join(file);
                if update {
                    let old = fs::read_to_string(&path).unwrap_or_default();
                    fs::create_dir_all(path.parent().expect("parent")).expect("create expected");
                    fs::write(&path, with_comments(&old, &actual)).expect("write pin");
                    continue;
                }
                let Ok(expected) = fs::read_to_string(&path) else {
                    failures.push_str(&format!(
                        "{name}/{setting}/{file}: no pin; run with {UPDATE_VARIABLE}=1\n"
                    ));
                    continue;
                };
                let expected = without_comments(&expected);
                let actual: Vec<&str> = actual.lines().collect();
                if expected != actual {
                    failures.push_str(&format!(
                        "{name}/{setting}/{file} differs:\n{}",
                        difference(&expected, &actual)
                    ));
                }
            }
        }
    }
    assert!(failures.is_empty(), "pins differ:\n{failures}");
}
