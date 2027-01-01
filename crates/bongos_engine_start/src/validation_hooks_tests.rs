//! The workflow validation hooks the crates contribute to a rule set, read through a source: a
//! memory source and a directory give the same reports, and a hook is in the set only while its
//! crate contributes it.

use std::collections::BTreeMap;
use std::io;
use std::path::Path;

use bongos_project_repo::{CheckSettings, DefinitionRuleSet, RuleContext};
use bongos_workflow_model::{
    Definition, DefinitionSource, Diagnostic, FsSource, LayerDirs, ValidationContext,
};
use tempfile::TempDir;

/// An in-memory set of files, rooted at a project's definitions.
struct Memory(BTreeMap<String, String>);

impl DefinitionSource for Memory {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        self.0
            .get(path)
            .map(|text| text.clone().into_bytes())
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        Ok(self
            .0
            .keys()
            .filter_map(|path| path.strip_prefix(prefix.as_str()))
            .map(str::to_string)
            .collect())
    }
}

const LANE_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\nrules = [\"implement\"]\n\n[rules.implement]\nworkflow = \"implement\"\n";

const IMPLEMENT: &str = "schema = 1\nname = \"implement\"\nstart = \"work\"\n\n[nodes.work]\nkind = \"agent\"\nprompt = \"work.md\"\nneeds = [\"jobs\"]\nroutes = [{ to = \"done\" }]\n\n[ends.done]\nkind = \"success\"\n";

const POLICY: &str = "schema = 1\nname = \"guarded\"\nstart = \"work\"\n\n[policy]\nuse = [\"nowhere\"]\n\n[nodes.work]\nkind = \"agent\"\nprompt = \"work.md\"\nroutes = [{ to = \"done\" }]\n\n[ends.done]\nkind = \"success\"\n";

const REBALANCE: &str = "schema = 1\nname = \"rebalance\"\nstart = \"work\"\n\n[nodes.work]\nkind = \"agent\"\nprompt = \"work.md\"\nroutes = [{ to = \"done\" }]\n\n[ends.done]\nkind = \"success\"\n";

/// A project's definitions: the lane table, a project file, and three workflows.
fn files() -> BTreeMap<String, String> {
    [
        ("project.toml", ""),
        ("lanes/lanes.toml", LANE_TABLE),
        ("workflows/implement/workflow.toml", IMPLEMENT),
        (
            "workflows/implement/work.md",
            "Read the plan.\nAsk build-2 for help.\n",
        ),
        ("workflows/guarded/workflow.toml", POLICY),
        ("workflows/guarded/work.md", "Do it.\n"),
        ("workflows/rebalance/workflow.toml", REBALANCE),
        ("workflows/rebalance/work.md", "Do it.\n"),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_string(), text.to_string()))
    .collect()
}

fn write(root: &Path, files: &BTreeMap<String, String>) {
    for (path, text) in files {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }
}

/// The rule set the crates contribute with `settings`.
fn contributed(settings: &CheckSettings) -> DefinitionRuleSet {
    let mut set = DefinitionRuleSet::default();
    let context = RuleContext::new(settings.clone());
    bongos_lanes::contribute(&mut set, &context);
    bongos_unattended::policy::contribute(&mut set, &context);
    bongos_pools::contribute(&mut set, &context);
    bongos_graph::contribute(&mut set, &context);
    set
}

fn everything_on() -> CheckSettings {
    CheckSettings::empty()
        .with("pools.enabled", true.into())
        .with("unattended_runs.enabled", true.into())
        .with("graph_edits.enabled", true.into())
}

fn definition(files: &BTreeMap<String, String>, name: &str) -> Definition {
    bongos_workflow_model::parse(&files[&format!("workflows/{name}/workflow.toml")]).unwrap()
}

fn messages(found: &[Diagnostic]) -> Vec<String> {
    found.iter().map(|found| found.message.clone()).collect()
}

fn reports(set: &DefinitionRuleSet, source: &dyn DefinitionSource) -> Vec<(String, Vec<String>)> {
    let files = files();
    ["implement", "guarded", "rebalance"]
        .into_iter()
        .map(|name| {
            let found = set.hook_diagnostics(&definition(&files, name), source);
            (name.to_string(), messages(&found))
        })
        .collect()
}

#[test]
fn every_hook_reports_from_a_memory_source_with_no_file_on_disk() {
    let set = contributed(&everything_on());
    let memory = Memory(files());
    let reported = reports(&set, &memory);
    let of = |name: &str| {
        reported
            .iter()
            .find(|(found, _)| found == name)
            .map(|(_, messages)| messages.clone())
            .unwrap()
    };
    let implement = of("implement");
    assert!(
        implement
            .iter()
            .any(|message| message.contains("prompt work.md line 2 names lane build-2")),
        "{implement:?}"
    );
    assert!(
        implement
            .iter()
            .any(|message| message.contains("pool `jobs` is not declared")),
        "{implement:?}"
    );
    assert_eq!(
        of("guarded"),
        ["policy `nowhere` is not a file under `policy/`"]
    );
    assert_eq!(
        of("rebalance"),
        [bongos_graph::rebalance_check::NO_VERIFY_NODE]
    );
}

#[test]
fn a_directory_and_a_memory_source_give_equal_hook_reports() {
    let set = contributed(&everything_on());
    let root = TempDir::new().unwrap();
    write(root.path(), &files());
    let from_disk = reports(&set, &FsSource::new(root.path()));
    let from_memory = reports(&set, &Memory(files()));
    assert_eq!(from_disk, from_memory);
    assert!(from_disk.iter().all(|(_, found)| !found.is_empty()));
    // Through the directory entry point, with the definition's own folder, as `workflow: validate`
    // reads it.
    let own = root.path().join("workflows/implement");
    let files = files();
    let on_disk =
        bongos_workflow::run_hooks_on_disk(set.hooks(), &definition(&files, "implement"), &own);
    assert_eq!(
        messages(&on_disk),
        from_memory
            .iter()
            .find(|(name, _)| name == "implement")
            .unwrap()
            .1
    );
}

#[test]
fn first_use_hook_refusals_are_unchanged() {
    let set = contributed(&everything_on());
    let root = TempDir::new().unwrap();
    write(root.path(), &files());
    let workflows = root.path().join("workflows");
    // A landing's check 5 refuses the lane instance on the prompt's line.
    let refusals = bongos_workflow::landing::problems(
        &workflows,
        &["implement".to_string()],
        set.hooks(),
        set.node_key_rule("needs"),
    );
    assert!(
        refusals.contains(
            &"workflow implement: node work, line 7: prompt work.md line 2 names lane build-2; name the kind"
                .to_string()
        ),
        "{refusals:?}"
    );
    // `workflow: validate` shows the same text.
    let layers = LayerDirs {
        project: Some(workflows),
        ..LayerDirs::default()
    };
    let report = bongos_workflow::definitions::validate_definitions_in(
        &layers,
        Some("guarded"),
        &ValidationContext::default(),
        &set,
    )
    .unwrap();
    assert_eq!(
        report.definitions[0].first_error().as_deref(),
        Some("policy `nowhere` is not a file under `policy/`")
    );
}

#[test]
fn a_rule_set_without_a_crates_hook_omits_its_diagnostics() {
    let memory = Memory(files());
    let full = reports(&contributed(&everything_on()), &memory);
    assert!(full.iter().all(|(_, found)| !found.is_empty()));

    let mut lanes_only = DefinitionRuleSet::default();
    bongos_lanes::contribute(&mut lanes_only, &RuleContext::new(CheckSettings::empty()));
    let lanes = reports(&lanes_only, &memory);
    let found = |reports: &[(String, Vec<String>)], name: &str| {
        reports
            .iter()
            .find(|(found, _)| found == name)
            .unwrap()
            .1
            .clone()
    };
    assert_eq!(found(&lanes, "guarded"), Vec::<String>::new());
    assert_eq!(found(&lanes, "rebalance"), Vec::<String>::new());
    assert_eq!(found(&lanes, "implement").len(), 1);

    // The settings leave a hook out too: no unattended policy hook, no pools hook.
    let off = reports(&contributed(&CheckSettings::empty()), &memory);
    assert_eq!(found(&off, "guarded"), Vec::<String>::new());
    assert_eq!(found(&off, "implement").len(), 1, "only the lane hook");
}

#[test]
fn the_pools_hook_runs_with_the_enabled_flag_off_when_the_settings_turn_pools_on() {
    // What this test asserts: the rule set holds the pools hook only when the `CheckSettings` turn
    // pools on, and the hook runs with the `ENABLED` atomic still off. It touches no shared global:
    // nothing in this process turns pools on in the app, so that flag stays off.
    let on = CheckSettings::empty().with("pools.enabled", true.into());
    let mut set = DefinitionRuleSet::default();
    bongos_pools::contribute(&mut set, &RuleContext::new(on));
    let files = files();
    let found = set.hook_diagnostics(&definition(&files, "implement"), &Memory(files.clone()));
    assert_eq!(
        messages(&found),
        ["pool `jobs` is not declared in pools/pools.toml"]
    );
    let mut off = DefinitionRuleSet::default();
    bongos_pools::contribute(&mut off, &RuleContext::new(CheckSettings::empty()));
    assert!(off.hooks().is_empty());
}
