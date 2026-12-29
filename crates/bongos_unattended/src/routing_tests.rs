//! Tests of the routing table of unattended runs: the shipped template, the commit a table is
//! read at, and the model the usage probe asks. Names of models are synthetic.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_project_repo::{Git, Location, ProjectRepo};
use bongos_unattended_model::routing::{RoutingTable, validate_routing_table};
use bongos_workflow::LandedRouting;
use gpui::TestAppContext;

use crate::routing::{
    FileAtCommit, ROUTING_FOLDER, RoutingSource, RoutingSources, RoutingTables, TEMPLATE,
    defaults_from, layer_from, validate_folder,
};
use crate::usage_waits::probe_model;

const TABLE: &str = r#"
[tiers.light]
runner = "claude"
model = "m-light"

[tiers.heavy]
runner = "claude"
model = "m-heavy"
"#;

fn repo() -> ProjectRepo {
    let folder = PathBuf::from("/nonexistent/project");
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        folder,
        remote: None,
        converted_from: None,
    };
    ProjectRepo::new(location, Git::at(PathBuf::from("git")))
}

/// A source whose commit a test moves.
struct Moving(Rc<RefCell<Option<String>>>);

impl RoutingSource for Moving {
    fn commit_for(&self, _repo: &ProjectRepo, _cx: &gpui::App) -> Option<String> {
        self.0.borrow().clone()
    }
}

#[gpui::test]
fn a_replaced_source_pins_the_table_to_its_commit(cx: &mut TestAppContext) {
    let commit = Rc::new(RefCell::new(Some("c1".to_string())));
    let reads = Rc::new(Cell::new(0));
    let counted = reads.clone();
    let reader: FileAtCommit = Rc::new(move |_repo, commit, path| {
        counted.set(counted.get() + 1);
        assert_eq!(path, "routing/routing.toml");
        Some(match commit {
            "c1" => TABLE.to_string(),
            _ => TABLE.replace("m-light", "m-light-2"),
        })
    });
    let repo = repo();
    cx.update(|cx| {
        RoutingSources::set(Rc::new(Moving(commit.clone())), cx);
        RoutingTables::set_reader(reader, cx);
    });
    let model = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let landed = RoutingTables::current(&repo, cx);
            let table = landed.table.expect("a table");
            (landed.commit, table.tiers[0].model.clone())
        })
    };
    assert_eq!(model(cx), ("c1".to_string(), Some("m-light".to_string())));
    // A table read once is kept for its commit.
    assert_eq!(model(cx).0, "c1");
    assert_eq!(reads.get(), 1);
    // A new commit gives the next try the new table, with nothing restarted.
    *commit.borrow_mut() = Some("c2".to_string());
    assert_eq!(model(cx), ("c2".to_string(), Some("m-light-2".to_string())));
    *commit.borrow_mut() = Some("c1".to_string());
    assert_eq!(model(cx).1, Some("m-light".to_string()));
    assert_eq!(reads.get(), 2);
}

#[gpui::test]
fn a_project_with_no_commit_or_no_table_has_no_table(cx: &mut TestAppContext) {
    let commit = Rc::new(RefCell::new(None));
    let repo = repo();
    cx.update(|cx| {
        RoutingSources::set(Rc::new(Moving(commit.clone())), cx);
        RoutingTables::set_reader(Rc::new(|_, _, _| None), cx);
        let landed = RoutingTables::current(&repo, cx);
        assert!(landed.table.is_none());
        assert_eq!(landed.commit, "");
    });
    *commit.borrow_mut() = Some("c1".to_string());
    cx.update(|cx| {
        let landed = RoutingTables::current(&repo, cx);
        assert!(landed.table.is_none());
        assert_eq!(landed.commit, "c1");
    });
}

#[gpui::test]
fn an_unsound_table_is_not_used(cx: &mut TestAppContext) {
    let commit = Rc::new(RefCell::new(Some("c1".to_string())));
    let repo = repo();
    cx.update(|cx| {
        RoutingSources::set(Rc::new(Moving(commit)), cx);
        RoutingTables::set_reader(Rc::new(|_, _, _| Some("[tiers.a]\n".to_string())), cx);
        assert!(RoutingTables::current(&repo, cx).table.is_none());
    });
}

#[test]
fn the_template_is_sound_and_names_no_model() {
    assert!(validate_routing_table(TEMPLATE).is_empty());
    let table = RoutingTable::parse(TEMPLATE).unwrap();
    let names: Vec<&str> = table.tiers.iter().map(|tier| tier.name.as_str()).collect();
    assert_eq!(names, ["light", "standard", "heavy"]);
    assert!(table.tiers.iter().all(|tier| tier.model.is_none()));
    assert_eq!(table.rules.len(), 2);
    assert!(TEMPLATE.contains("left empty"));
}

#[test]
fn the_routing_folder_validator_reports_problems_by_file() {
    assert_eq!(ROUTING_FOLDER, "routing");
    assert!(validate_folder(Path::new("routing.toml"), TEMPLATE).is_empty());
    assert!(validate_folder(Path::new("notes.md"), "not toml [").is_empty());
    let problems = validate_folder(Path::new("routing.toml"), "[tiers.a]\n");
    assert!(!problems.is_empty());
    assert_eq!(problems[0].path, "routing.toml");
}

#[test]
fn no_model_name_is_in_the_shipped_code_or_assets() {
    // The patterns are built from fragments so this file does not match itself.
    let patterns = [
        ["son", "net"].concat(),
        ["op", "us"].concat(),
        ["hai", "ku"].concat(),
        ["fa", "ble"].concat(),
        ["claude", "-"].concat(),
        ["gp", "t-"].concat(),
    ];
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut found = Vec::new();
    for folder in ["src", "assets"] {
        for entry in std::fs::read_dir(root.join(folder)).unwrap() {
            let path = entry.unwrap().path();
            // Tests may use any name; the shipped code and assets may not.
            if path.to_string_lossy().ends_with("_tests.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
            for pattern in &patterns {
                if text.contains(pattern.as_str()) {
                    found.push(format!("{} has {pattern}", path.display()));
                }
            }
        }
    }
    assert!(found.is_empty(), "{found:#?}");
}

fn landed(text: &str) -> LandedRouting {
    LandedRouting {
        table: Some(Arc::new(RoutingTable::parse(text).unwrap())),
        commit: "c1".to_string(),
        defaults: Default::default(),
        tries: Default::default(),
    }
}

#[test]
fn the_usage_probe_asks_the_lightest_tiers_model() {
    let default = "m-default";
    let mut routing = BTreeMap::new();
    assert_eq!(probe_model(&routing, default), default);
    routing.insert("run-1".to_string(), landed(TABLE));
    assert_eq!(probe_model(&routing, default), "m-light");
    // A lightest tier with no model string is the runner's default.
    let empty = TABLE.replace("m-light", "");
    routing.insert("run-1".to_string(), landed(&empty));
    assert_eq!(probe_model(&routing, default), default);
    // No table landed: the default.
    routing.insert("run-1".to_string(), LandedRouting::default());
    assert_eq!(probe_model(&routing, default), default);
}

#[test]
fn the_project_routing_layer_sits_between_the_table_and_the_app() {
    use bongos_unattended_model::routing::Settings;
    let project_toml: toml::Table = "[routing]\nceiling = \"heavy\"\nescalate = false\n"
        .parse()
        .unwrap();
    let project = layer_from(|key| {
        let mut parts = key.split('.');
        let mut value = project_toml.get(parts.next()?)?;
        for part in parts {
            value = value.as_table()?.get(part)?;
        }
        Some(value.clone())
    });
    assert_eq!(project.ceiling.as_deref(), Some("heavy"));
    assert_eq!(project.escalate, Some(false));
    let app = Settings {
        ceiling: Some("light".to_string()),
        escalate: Some(true),
    };
    // The project beats the app.
    assert_eq!(defaults_from(&project, &app), project);
    // A project without the keys leaves the app's.
    assert_eq!(defaults_from(&layer_from(|_| None), &app), app);
    // The table's own settings, applied where a step is routed, beat both.
    let table = Settings {
        ceiling: Some("mid".to_string()),
        escalate: None,
    };
    let effective = bongos_unattended_model::routing::effective(
        &table,
        &defaults_from(&project, &app),
        &Settings::default(),
    );
    assert_eq!(effective.ceiling.as_deref(), Some("mid"));
    assert_eq!(effective.escalate, Some(false));
}

#[test]
fn the_routing_diagnostics_print_the_text_the_problems_always_had() {
    let found = crate::routing::diagnostics(Path::new("routing.toml"), "[tiers.a]\n");
    assert!(!found.is_empty());
    assert!(found.iter().all(|found| found.span.is_some()));
    assert_eq!(found[0].to_problem().path, "routing.toml");
    assert_eq!(
        found[0].to_problem().reason,
        "line 1: tier 'a' needs a runner"
    );
    let problems = validate_folder(Path::new("routing.toml"), "[tiers.a]\n");
    let printed: Vec<_> = found.iter().map(|found| found.to_problem()).collect();
    assert_eq!(problems, printed);
}
