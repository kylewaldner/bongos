//! `graph: dump`: the five sections in order, no line of a prompt or script file, secrets
//! redacted, the file overwritten; and a project with no declaration and no lane table runs as it
//! does with feature 48 alone.

use std::sync::atomic::Ordering;

use bongos_project_repo::{ProjectRepo, Secrets};
use bongos_workflow_model::LayerDirs;
use futures::executor::block_on;
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::graph_dump::{
    DumpData, RebalanceRow, SECTIONS, StampData, SubmittedRow, declarations, dump_to, gather,
    render,
};
use bongos_graph::GraphEditsSettings;
use bongos_graph::edits::GRAPH_NAMESPACE;
use bongos_graph::rebalance_check_tests::{change, complete, land, landed, project, stamp_at_main};
use bongos_graph::test_support::{PROJECT_TITLE, planner_text, project_with};

const SECRET: &str = "AKIAABCDEFGHIJKLMNOP";
const PROMPT_LINE: &str = "PROMPT-LINE-ZEBRA do the thing";
const SCRIPT_LINE: &str = "SCRIPT-LINE-OKAPI echo hi";

/// A layer directory with the planner (a `[graph_edits]` table), a prompt file and a script.
fn layer_with_planner(root: &TempDir) -> LayerDirs {
    let dir = root.path().join("project-layer");
    let planner = dir.join("planner");
    std::fs::create_dir_all(planner.join("prompts")).unwrap();
    std::fs::write(
        planner.join("workflow.toml"),
        planner_text("own-project", "land_at = \"run-end\""),
    )
    .unwrap();
    std::fs::write(planner.join("prompts/plan.md"), PROMPT_LINE).unwrap();
    std::fs::write(planner.join("run.sh"), SCRIPT_LINE).unwrap();
    LayerDirs {
        project: Some(dir),
        ..LayerDirs::default()
    }
}

fn put(repo: &ProjectRepo, key: &str, value: toml::Value) {
    let writer = repo.state().and_then(|state| state.writer()).unwrap();
    writer
        .transact(|tx| tx.kv(GRAPH_NAMESPACE).put(key, value))
        .unwrap();
}

fn row(text: &str) -> toml::Value {
    toml::from_str::<toml::Table>(text).unwrap().into()
}

fn positions(text: &str) -> Vec<usize> {
    SECTIONS
        .iter()
        .map(|title| {
            text.find(&format!("\n{title}:\n"))
                .unwrap_or_else(|| panic!("{title} is missing from\n{text}"))
        })
        .collect()
}

#[test]
fn the_dump_has_its_five_sections_in_order_and_redacts_secrets() {
    let root = TempDir::new().unwrap();
    let logs = root.path().join("logs");
    let repo = project_with(&root, &[]);
    let dirs = layer_with_planner(&root);
    put(
        &repo,
        "rebalance/aaa",
        row(&format!(
            "digest = \"aaa\"\nagent = false\nat = \"2026-03-01T10:00:00Z\"\nreport = \"Edges:\\n- add edge {SECRET}\\n\""
        )),
    );
    put(
        &repo,
        "rebalance/bbb",
        row(
            "digest = \"bbb\"\nagent = true\nat = \"2026-03-02T10:00:00Z\"\nreport = \"Sizes:\\n- t gets size 2 jobs: why\\n\"",
        ),
    );
    put(
        &repo,
        "submitted/change-1",
        row(&format!(
            "run_id = \"r1\"\nnode = \"plan\"\nlayer = \"project\"\ntarget_project = \"{SECRET}\"\ncreated = [\"x\"]"
        )),
    );

    let path = block_on(dump_to(&repo, PROJECT_TITLE, &dirs, &logs)).unwrap();
    assert_eq!(path, logs.join("graph.txt"));
    let text = std::fs::read_to_string(&path).unwrap();
    let at = positions(&text);
    assert!(at.windows(2).all(|pair| pair[0] < pair[1]), "{text}");

    // The declaration says what the table says; the definition's other files stay out.
    assert!(
        text.contains("planner (layer project): scope own-project, projects -, land_at run-end"),
        "{text}"
    );
    assert!(
        !text.contains("PROMPT-LINE") && !text.contains("SCRIPT-LINE"),
        "{text}"
    );
    assert!(
        !text.contains("nodes.plan") && !text.contains("kind = "),
        "{text}"
    );

    // The newest row is the last proposal; every row is listed.
    let proposal = &text[at[2]..at[3]];
    assert!(proposal.contains("digest: bbb") && proposal.contains("Sizes changed: 1"));
    assert!(
        text[at[4]..].contains("aaa: agent false") && text[at[4]..].contains("bbb: agent true")
    );
    assert!(text[at[3]..at[4]].contains("change-1"));

    // The secret-looking value never reaches the file.
    assert!(!text.contains(SECRET), "{text}");
    assert!(text.contains("<withheld: secret>"), "{text}");

    // A second dump replaces the file.
    put(&repo, "submitted/change-2", row("node = \"later\""));
    block_on(dump_to(&repo, PROJECT_TITLE, &dirs, &logs)).unwrap();
    let again = std::fs::read_to_string(&path).unwrap();
    assert_eq!(again.matches("graph dump of project").count(), 1);
    assert!(again.contains("change-2"));
}

#[test]
fn render_says_none_for_a_project_with_nothing_and_matches_only_equal_digests() {
    let secrets = Secrets::new(&[], &[]).unwrap();
    let empty = DumpData {
        project: "p".to_string(),
        declarations: Vec::new(),
        stamp: StampData::Read {
            recorded: None,
            current: None,
            diff: Vec::new(),
        },
        rebalance: Vec::new(),
        submitted: Vec::new(),
    };
    let text = render(&empty, &secrets);
    positions(&text);
    assert!(text.contains("recorded digest: none") && text.contains("matches: no"));

    let mut same = empty.clone();
    same.stamp = StampData::Read {
        recorded: Some("d1".to_string()),
        current: Some("d1".to_string()),
        diff: Vec::new(),
    };
    assert!(render(&same, &secrets).contains("matches: true"));
    same.stamp = StampData::Read {
        recorded: Some("d1".to_string()),
        current: Some("d2".to_string()),
        diff: vec!["graph changed since the stamp: added x".to_string()],
    };
    let text = render(&same, &secrets);
    assert!(text.contains("matches: false") && text.contains("added x"));

    // Rows with no time sort before rows with one.
    let mut rows = empty;
    rows.rebalance = vec![
        RebalanceRow {
            digest: "new".to_string(),
            agent: Some(true),
            at: Some("2026-01-01T00:00:00Z".to_string()),
            report: String::new(),
        },
        RebalanceRow {
            digest: "old".to_string(),
            agent: None,
            at: None,
            report: String::new(),
        },
    ];
    rows.submitted = vec![SubmittedRow {
        change_id: "c".to_string(),
        fields: vec![("node".to_string(), "n".to_string())],
    }];
    assert!(render(&rows, &secrets).contains("digest: new"));
}

#[test]
fn only_definitions_with_a_graph_edits_table_are_declared() {
    let root = TempDir::new().unwrap();
    let dirs = layer_with_planner(&root);
    let plain = root.path().join("project-layer/plain");
    std::fs::create_dir_all(&plain).unwrap();
    std::fs::write(
        plain.join("workflow.toml"),
        "schema = 1\nname = \"plain\"\nstart = \"work\"\n\n[nodes.work]\nkind = \"agent\"\n\
         output = { summary = { type = \"text\" } }\nroutes = [{ to = \"done\" }]\n\n\
         [ends.done]\nkind = \"success\"\n",
    )
    .unwrap();
    let rows = declarations(&dirs);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].name, "planner");
    assert_eq!(rows[0].digest.len(), 64);
}

// With no declaration and no lane table, graph edits are on and change nothing: a landing writes no
// stamp, no rebalance row and no submitted row (the check runs and leaves the change alone), and the
// dump finds nothing.
#[test]
fn a_project_with_no_declaration_and_no_lane_table_runs_as_with_lanes_alone() {
    let root = TempDir::new().unwrap();
    let (repo, counts) = project(&root, &[]);
    let change_id = change(&repo, "plain", &[complete("d", "c")]);
    landed(land(&repo, &change_id));
    assert_eq!(stamp_at_main(&repo), None);
    assert_eq!(counts.amended.load(Ordering::SeqCst), 0);

    let data = block_on(gather(&repo, PROJECT_TITLE, &LayerDirs::default())).unwrap();
    assert!(data.declarations.is_empty() && data.rebalance.is_empty() && data.submitted.is_empty());
    // The fixture landed nothing through the state store, so no commit is verified and the stamp is
    // read with no digest on either side.
    match &data.stamp {
        StampData::Read {
            recorded, current, ..
        } => assert_eq!((recorded, current), (&None, &None)),
        StampData::Unavailable(why) => panic!("the stamp is unavailable: {why}"),
    }
}

#[gpui::test]
fn graph_edits_are_on_by_default(cx: &mut TestAppContext) {
    let enabled = cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        GraphEditsSettings::from_settings(store.merged_settings()).enabled
    });
    assert!(enabled);
}
