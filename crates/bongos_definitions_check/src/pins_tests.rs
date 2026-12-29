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
//! and when the files are regenerated it stays above the line that follows it. A comment of the
//! form `# false problem: removed by <change>` marks a line the check prints although the
//! declaring feature accepts it; no pin carries one now.
//!
//! The `facts` file is optional: one `name: values` line per fact the machine gave, values
//! separated by commas (`workflow_layers: a, b`, `mcp_servers.claude: github`,
//! `mcp_servers.codex: x`, `mcp_exclude: github`, `open_projects: id=Title`). Without the file no
//! fact is given. Lines starting with `#` are skipped.
//!
//! Run with `BONGOS_UPDATE_PINS=1` to write the expected files instead of comparing; a plain run
//! only compares. All cases run in one test, one after the other.

use gpui::BorrowAppContext as _;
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

/// The rules an app holds after every crate's `init` ran and the pools switch went through
/// `switches` in order (the live-settings path the app takes when the setting changes).
fn app_rules(
    cx: &mut gpui::TestAppContext,
    switches: &[bool],
) -> std::sync::Arc<bongos_project_repo::DefinitionRuleSet> {
    cx.update(|cx| {
        let store = settings::SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        bongos_project_repo::init(cx);
        bongos_checks::init(cx);
        bongos_lanes::init(cx);
        bongos_pools::init(cx);
        bongos_unattended::init(cx);
        bongos_project_profile::init(cx);
        bongos_supervision::init(cx);
        bongos_graph::init(cx);
        bongos_workflow::init(cx);
        for pools in switches {
            cx.update_global::<bongos_project_repo::InstalledRules, _>(|rules, _| {
                rules.rebuild_with(Ok(settings(*pools)));
            });
        }
        bongos_project_repo::installed_rules(cx)
    })
}

/// A workflow source over the files of `definitions/`.
struct MapSource(BTreeMap<String, Vec<u8>>);

impl bongos_workflow_model::DefinitionSource for MapSource {
    fn read(&self, path: &str) -> std::io::Result<Vec<u8>> {
        self.0
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::Error::from(std::io::ErrorKind::NotFound))
    }

    fn list(&self, dir: &str) -> std::io::Result<Vec<String>> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{}/", dir.trim_end_matches('/'))
        };
        Ok(self
            .0
            .keys()
            .filter_map(|path| path.strip_prefix(prefix.as_str()))
            .map(str::to_string)
            .collect())
    }
}

/// What `rules` find in the case's tree: folder-file diagnostics, tree-check diagnostics and
/// every hook's diagnostics on each workflow, rendered, plus the hook names.
fn rule_findings(case: &Path, rules: &bongos_project_repo::DefinitionRuleSet) -> String {
    let (files, _) = load_checkout(case, &SizeLimits::default()).expect("definitions/");
    let tree: BTreeMap<String, Vec<u8>> = files
        .paths()
        .into_iter()
        .filter_map(|path| {
            let relative = path.strip_prefix("definitions/")?;
            Some((relative.to_string(), files.read(path)?.to_vec()))
        })
        .collect();
    let owned = OwnedTreeFiles::from_files(tree.iter().map(|(p, b)| (p.clone(), b.clone())));
    let view = owned.view();
    let mut out = String::new();
    for (path, bytes) in view.folder_files {
        for diagnostic in rules.folder_file_diagnostics(path, bytes) {
            out.push_str(&format!("folder {path}: {diagnostic:?}\n"));
        }
    }
    for diagnostic in rules.tree_diagnostics(&view) {
        out.push_str(&format!("tree: {diagnostic:?}\n"));
    }
    let hooks: Vec<&str> = rules.hooks().iter().map(|hook| hook.name).collect();
    out.push_str(&format!("hooks: {hooks:?}\n"));
    let source = MapSource(tree.clone());
    let suffix = format!("/{}", bongos_workflow_model::layers::DEFINITION_FILE);
    for (path, bytes) in &tree {
        if !path.starts_with("workflows/") || !path.ends_with(&suffix) {
            continue;
        }
        let Ok(definition) = bongos_workflow_model::parse(&String::from_utf8_lossy(bytes)) else {
            continue;
        };
        for diagnostic in rules.hook_diagnostics(&definition, &source) {
            out.push_str(&format!("hook {path}: {diagnostic:?}\n"));
        }
    }
    out
}

/// An app that ran every `init` and then switched pools through `switches` finds, over every
/// case of the corpus, what the rule set built from `CONTRIBUTORS` finds with the same context.
fn assert_inits_match_rule_set(cx: &mut gpui::TestAppContext, switches: &[bool]) {
    let pools = *switches.last().expect("at least one switch");
    let app = app_rules(cx, switches);
    // The context the app's rules were built with: the pools switch and the facts the inits
    // gave (a workflow resolver, the open projects); the rule set gets the same one.
    assert_eq!(app.context().settings(), &settings(pools));
    let built = rule_set(app.context());
    assert_eq!(app.snapshot(), built.snapshot());
    for case in cases() {
        assert_eq!(
            rule_findings(&case, &app),
            rule_findings(&case, &built),
            "{}",
            case.display()
        );
    }
}

#[gpui::test]
fn the_inits_find_what_the_rule_set_finds_with_pools_on(cx: &mut gpui::TestAppContext) {
    assert_inits_match_rule_set(cx, &[true]);
}

#[gpui::test]
fn the_inits_find_what_the_rule_set_finds_with_pools_off(cx: &mut gpui::TestAppContext) {
    assert_inits_match_rule_set(cx, &[false]);
}

#[gpui::test]
fn the_inits_find_what_the_rule_set_finds_with_pools_switched_on_then_off(
    cx: &mut gpui::TestAppContext,
) {
    assert_inits_match_rule_set(cx, &[true, false]);
}
