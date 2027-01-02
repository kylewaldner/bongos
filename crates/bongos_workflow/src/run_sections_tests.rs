//! The extra sections other crates add to the run view: they come from the registered sources in
//! registration order, and render after the cleared-flakes line in both modes. The data is
//! built from fixed values: no clock, process or disk is read.

use std::rc::Rc;

use bongos_workflow_model::record::{FinishedNode, NodeKey, RunState, StopOptions};
use gpui::{App, TestAppContext};
use serde_json::json;

use crate::lifecycle::RunId;
use crate::present::run_view::{Mode, RunData, Snapshot};
use crate::run_sections::{RunSection, RunSectionSource, RunSections};

struct Fixed(Option<RunSection>);

impl RunSectionSource for Fixed {
    fn section(&self, _run: &RunId, _cx: &App) -> Option<RunSection> {
        self.0.clone()
    }
}

fn section(title: &str, lines: &[&str]) -> Option<RunSection> {
    Some(RunSection {
        title: title.to_string(),
        lines: lines.iter().map(|line| line.to_string()).collect(),
    })
}

/// A run of one checks node that cleared a flaky test, so the cleared line is shown.
fn data() -> RunData {
    let definition = bongos_workflow_model::parse(
        r#"
schema = 1
name = "verify"
start = "suite"

[nodes.suite]
kind = "program"
use = "checks"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap();
    let state = RunState {
        finished: vec![FinishedNode {
            key: NodeKey::new("suite", 1),
            try_number: 1,
            result: Some(json!({ "verdict": "pass", "cleared": ["suite: billing::retry"] })),
            failure: None,
            cost_usd: 0.0,
            turns: None,
            elapsed_ms: 0,
            session_id: None,
            tokens: None,
            stop: StopOptions::default(),
            had_start: true,
        }],
        ..RunState::default()
    };
    RunData {
        run: "run".to_string(),
        workflow: "verify".to_string(),
        layer: "user".to_string(),
        todo: "todo".to_string(),
        definition,
        state,
        worktree: None,
        attempt_dir: None,
        session_limit: 6,
        node_status: Default::default(),
        unsandboxed: false,
        unattended: None,
        sections: Vec::new(),
    }
}

fn with_sections(cx: &mut TestAppContext) -> RunData {
    cx.update(|cx| {
        let mut data = data();
        data.sections = RunSections::all(&data.run, cx);
        data
    })
}

fn register(cx: &mut TestAppContext, source: Option<RunSection>) {
    cx.update(|cx| RunSections::register(Rc::new(Fixed(source)), cx));
}

const CLEARED: &str = "flaky tests cleared: 1 (suite: billing::retry)";

#[gpui::test]
fn a_section_renders_after_the_cleared_line_in_both_modes(cx: &mut TestAppContext) {
    register(cx, section("Checks in project", &["lint: ok", "test: ok"]));
    let data = with_sections(cx);
    for mode in [Mode::List, Mode::Graph] {
        let text = Snapshot::build(&data, None).text(mode);
        let at = text.find(CLEARED).expect("the cleared line");
        let rest = &text[at + CLEARED.len()..];
        assert!(
            rest.starts_with("\nChecks in project\n  lint: ok\n  test: ok\n"),
            "{text}"
        );
    }
}

#[gpui::test]
fn a_source_answering_none_adds_nothing(cx: &mut TestAppContext) {
    let bare = Snapshot::build(&data(), None).text(Mode::List);
    register(cx, None);
    let data = with_sections(cx);
    assert!(data.sections.is_empty());
    assert_eq!(Snapshot::build(&data, None).text(Mode::List), bare);
}

#[gpui::test]
fn two_sources_render_in_registration_order(cx: &mut TestAppContext) {
    register(cx, section("Second", &["b"]));
    register(cx, None);
    register(cx, section("First", &["a"]));
    let data = with_sections(cx);
    let titles: Vec<&str> = data.sections.iter().map(|s| s.title.as_str()).collect();
    assert_eq!(titles, ["Second", "First"]);
    let text = Snapshot::build(&data, None).text(Mode::List);
    assert!(text.contains("Second\n  b\nFirst\n  a\n"), "{text}");
}

#[gpui::test]
fn a_run_with_no_sources_gives_the_text_it_gave_before(cx: &mut TestAppContext) {
    let data = with_sections(cx);
    assert!(data.sections.is_empty());
    let text = Snapshot::build(&data, None).text(Mode::List);
    assert_eq!(text, Snapshot::build(&self::data(), None).text(Mode::List));
    assert!(text.contains(CLEARED), "{text}");
    assert!(!text.contains("Checks in project"), "{text}");
}

#[test]
fn a_worked_ahead_childs_run_shows_each_forward_merge_and_notice() {
    use bongos_workflow_model::record::ForwardMerge;

    let mut data = data();
    data.state.forward_merges.push(ForwardMerge {
        parent: "t-parent".to_string(),
        commits: 2,
        files: vec!["src/a.rs".to_string()],
        conflicts: vec!["src/b.rs".to_string()],
        delayed: None,
        merged_at: "2026-01-02T03:04:05Z".to_string(),
        told_at: Some("2026-01-02T03:05:00Z".to_string()),
    });
    data.state
        .work_ahead_notices
        .push((1, "2026-01-02T03:05:00Z".to_string()));

    let snapshot = Snapshot::build(&data, None);
    let text = snapshot.text(Mode::List);

    assert_eq!(snapshot.work_ahead.len(), 2);
    assert!(
        text.contains(
            "forward merge of t-parent at 2026-01-02T03:04:05Z: 2 commit(s), 1 file(s), \
             conflicts: src/b.rs, agent told at 2026-01-02T03:05:00Z"
        ),
        "{text}"
    );
    assert!(
        text.contains("work-ahead notice 1 given to the agent at 2026-01-02T03:05:00Z"),
        "{text}"
    );
}
