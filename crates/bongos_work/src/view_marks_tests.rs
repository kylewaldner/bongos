//! The dots, badges, disclosure and roll-up marks the view puts on lines. Nothing is drawn here:
//! the marks are plain data on `Line`, built from in-memory trees.

use std::collections::{BTreeMap, HashMap, HashSet};

use bongos_work_model::fixtures::{self, after, file_mut, id_of, leaf, pr_ship};
use bongos_work_model::groups::{GroupRecord, Phase};
use bongos_work_model::store::{Task, WorkTree};
use bongos_work_model::{
    Extra, ResultKind, ResultState, Status, TaskResult, TodoState, UnblockPoint,
};
use chrono::{TimeDelta, Utc};
use ui::{Badge, BadgeKind, DotState};

use crate::filters::Filters;
use crate::registry::LiveModes;
use crate::view::{self, Inputs, Key, Level, Line, LineKind, RollupMarks, pr_number};

fn with_result(mut task: Task, url: &str, state: ResultState) -> Task {
    file_mut(&mut task).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: Some(url.to_string()),
        state: Some(state),
        urls: Vec::new(),
        extra: Extra::new(),
    });
    task
}

/// Starts the implement todo.
fn started(mut task: Task) -> Task {
    file_mut(&mut task).todos[0].started = Some(fixtures::at("2026-01-01T00:00:00Z"));
    task
}

fn tree() -> WorkTree {
    let mut implemented = pr_ship("impl");
    file_mut(&mut implemented).todos[0].state = TodoState::Done;
    let everything = after(
        with_result(
            started(pr_ship("all")),
            "https://github.com/o/r/pull/12",
            ResultState::Open,
        ),
        "ready",
        UnblockPoint::Merged,
    );
    let children = vec![
        pr_ship("ready"),
        started(pr_ship("prog")),
        implemented,
        with_result(
            started(pr_ship("review")),
            "https://github.com/o/r/pull/941",
            ResultState::Open,
        ),
        with_result(
            pr_ship("merged"),
            "https://github.com/o/r/issues/7/",
            ResultState::Merged,
        ),
        leaf("done", Status::Done),
        leaf("cancelled", Status::Cancelled),
        after(pr_ship("blocked"), "ready", UnblockPoint::Merged),
        pr_ship("nm"),
        after(pr_ship("nb"), "ready", UnblockPoint::Merged),
        everything,
        fixtures::group("grp", vec![leaf("g1", Status::Done), pr_ship("g2")]),
    ];
    let mut tree = fixtures::tree(children);
    tree.activities
        .push(fixtures::activity("act", vec![pr_ship("one")]));
    tree
}

#[derive(Clone)]
struct Setup {
    show_stale: bool,
    needs_you: BTreeMap<String, Vec<String>>,
    badge_ids: Vec<String>,
}

fn build(
    tree: &WorkTree,
    setup: &Setup,
    path: &[Key],
    now_shift: TimeDelta,
    stale: TimeDelta,
    graph: bool,
    expanded: &HashSet<Key>,
) -> Level {
    let rebase = HashMap::new();
    let filters = Filters {
        show_stale: setup.show_stale,
        ..Filters::default()
    };
    let live = |_: &str| LiveModes::default();
    let chips = |_: &str| Vec::new();
    let badges = |id: &str| {
        if setup.badge_ids.iter().any(|known| known == id) {
            vec![Badge::checks(2)]
        } else {
            Vec::new()
        }
    };
    let summaries = |_: &str| Vec::new();
    let changed = |_: &str| None;
    view::build(
        path,
        &Inputs {
            tree,
            needs_you: &setup.needs_you,
            rebase: &rebase,
            live_modes: &live,
            row_chips: &chips,
            group_records: &|_| None,
            row_badges: &badges,
            task_summaries: &summaries,
            changed_files: &changed,
            now: Utc::now() + now_shift,
            expanded,
            filters: &filters,
            fade: TimeDelta::days(100_000),
            stale,
            graph,
            repositories: &BTreeMap::new(),
        },
    )
}

/// The detail line under the title `slug`, with `records` as the run records of branch groups.
fn detail_with(
    tree: &WorkTree,
    slug: &str,
    records: &dyn Fn(&str) -> Option<GroupRecord>,
) -> String {
    let rebase = HashMap::new();
    let filters = Filters::default();
    let live = |_: &str| LiveModes::default();
    let chips = |_: &str| Vec::new();
    let badges = |_: &str| Vec::new();
    let summaries = |_: &str| Vec::new();
    let changed = |_: &str| None;
    let needs_you = BTreeMap::new();
    let expanded = HashSet::new();
    let level = view::build(
        &[Key::Task(id_of(tree, "p"))],
        &Inputs {
            tree,
            needs_you: &needs_you,
            rebase: &rebase,
            live_modes: &live,
            row_chips: &chips,
            group_records: records,
            row_badges: &badges,
            task_summaries: &summaries,
            changed_files: &changed,
            now: Utc::now(),
            expanded: &expanded,
            filters: &filters,
            fade: TimeDelta::days(100_000),
            stale: TimeDelta::days(365),
            graph: false,
            repositories: &BTreeMap::new(),
        },
    );
    let index = level
        .lines
        .iter()
        .position(|line| line.kind == LineKind::Title && line.text == slug)
        .unwrap_or_else(|| panic!("no title {slug:?}: {:?}", level.lines));
    level.lines[index + 1].text.clone()
}

fn branch_tree() -> WorkTree {
    fixtures::tree(vec![
        fixtures::branch_group(
            "bg",
            "strip-picker",
            vec![
                fixtures::landed(pr_ship("l1"), "strip-picker"),
                fixtures::landed(pr_ship("l2"), "strip-picker"),
                started(pr_ship("run")),
                pr_ship("wait"),
            ],
        ),
        fixtures::group("plain", vec![pr_ship("x")]),
    ])
}

#[test]
fn a_branch_group_row_names_its_branch_counts_and_phases() {
    let tree = branch_tree();
    let running = GroupRecord {
        design: Phase::Done { created: 4 },
        ..GroupRecord::default()
    };
    let text = detail_with(&tree, "bg", &|_| Some(running.clone()));
    assert!(
        text.ends_with(
            "owns branch strip-picker · 2 landed, 1 running, 1 waiting, 0 failed; design done, finish waiting"
        ),
        "{text}"
    );
    let done = GroupRecord {
        design: Phase::Done { created: 4 },
        finish: Phase::Done { created: 0 },
        ..GroupRecord::default()
    };
    let text = detail_with(&tree, "bg", &|_| Some(done.clone()));
    assert!(text.ends_with("design done, finish done"), "{text}");
}

#[test]
fn a_design_that_created_no_steps_says_so() {
    let tree = branch_tree();
    let empty = GroupRecord {
        design: Phase::Done { created: 0 },
        ..GroupRecord::default()
    };
    let text = detail_with(&tree, "bg", &|_| Some(empty.clone()));
    assert!(
        text.ends_with("owns branch strip-picker · design created no steps"),
        "{text}"
    );
}

#[test]
fn rows_are_unchanged_while_branches_are_off_and_for_a_group_with_no_branch() {
    let tree = branch_tree();
    let record = GroupRecord::default();
    let off = detail_with(&tree, "bg", &|_| None);
    assert!(!off.contains("owns branch"), "{off}");
    let plain = detail_with(&tree, "plain", &|_| Some(record.clone()));
    assert!(!plain.contains("owns branch"), "{plain}");
}

fn title<'a>(level: &'a Level, text: &str) -> &'a Line {
    level
        .lines
        .iter()
        .find(|line| line.kind == LineKind::Title && line.text == text)
        .unwrap_or_else(|| panic!("no title {text:?}: {:?}", level.lines))
}

fn labels(line: &Line) -> Vec<String> {
    line.badges
        .iter()
        .map(|badge| badge.label().to_string())
        .collect()
}

#[test]
fn lines_carry_dots_badges_and_roll_up_marks() {
    let tree = tree();
    let id = |slug: &str| id_of(&tree, slug);
    let setup = Setup {
        show_stale: true,
        needs_you: BTreeMap::from([
            (id("nm"), vec!["answer".to_string()]),
            (id("nb"), Vec::new()),
            (id("all"), Vec::new()),
        ]),
        badge_ids: vec![id("prog"), id("blocked"), id("all")],
    };
    let year = TimeDelta::days(365);
    let none = HashSet::new();
    let project = vec![Key::Task(id("p"))];
    let level = build(
        &tree,
        &setup,
        &project,
        TimeDelta::zero(),
        year,
        false,
        &none,
    );

    // The table, row by row: dot, badges in order, whether the state text is hidden.
    let ring = DotState::Ring;
    let table: [(&str, DotState, &[&str], bool); 11] = [
        ("ready", ring, &[], false),
        ("prog", DotState::InProgress, &["checks 2"], false),
        ("impl", DotState::InProgress, &[], false),
        ("review", DotState::InProgress, &["941"], false),
        ("merged", DotState::Done, &["7"], false),
        ("done", DotState::Done, &[], false),
        ("cancelled", ring, &[], false),
        ("blocked", ring, &["blocked", "checks 2"], true),
        ("nm", DotState::NeedsYou, &["needs you"], false),
        ("nb", DotState::NeedsYou, &["needs you", "blocked"], true),
        (
            "all",
            DotState::NeedsYou,
            &["12", "needs you", "blocked", "checks 2"],
            true,
        ),
    ];
    for (slug, dot, badges, hide) in table {
        let line = title(&level, slug);
        assert_eq!(line.dot, Some(dot), "{slug}");
        assert_eq!(labels(line), badges, "{slug}");
        assert_eq!(line.hide_trailing, hide, "{slug}");
        assert_eq!(line.disclosure, None, "{slug}");
        assert_eq!(line.progress, None, "{slug}");
        assert_eq!(line.rollup, None, "{slug}");
    }

    // `plain()` is what it was: the state text stays in the line whatever the marks say.
    assert_eq!(title(&level, "ready").plain(), "ready  Ready");
    assert_eq!(title(&level, "prog").plain(), "prog  In Progress");
    assert_eq!(title(&level, "blocked").plain(), "blocked  Blocked");
    assert_eq!(title(&level, "merged").plain(), "merged  Merged");

    // A group: disclosure follows the expanded set, progress and roll-up come from its tasks.
    let group = title(&level, "grp");
    assert_eq!(group.disclosure, Some(false));
    assert_eq!(group.progress, Some((1, 2)));
    assert_eq!(group.rollup, None);
    let group_index = level
        .lines
        .iter()
        .position(|line| line.kind == LineKind::Title && line.text == "grp")
        .expect("grp title");
    let group_detail = &level.lines[group_index + 1];
    assert_eq!(group_detail.kind, LineKind::Detail);
    assert_eq!(
        group_detail.rollup,
        Some(RollupMarks {
            done: 1,
            total: 2,
            blocked: 0,
            needs_you: 0,
        })
    );
    assert_eq!((group.dot, group.badges.is_empty()), (None, true));
    let expanded = HashSet::from([Key::Task(id("grp"))]);
    let open = build(
        &tree,
        &setup,
        &project,
        TimeDelta::zero(),
        year,
        false,
        &expanded,
    );
    assert_eq!(title(&open, "grp").disclosure, Some(true));

    // The top level: a project and an activity are groups, nothing is stale yet.
    let top = build(&tree, &setup, &[], TimeDelta::zero(), year, false, &none);
    let activity = title(&top, "act");
    assert_eq!(activity.disclosure, Some(false));
    assert_eq!(activity.progress, Some((0, 1)));
    assert_eq!(activity.dot, None);
    assert!(top.lines.iter().all(|line| line.badges.is_empty()));
    assert!(top.lines.iter().all(|line| !line.text.starts_with("Stale")));

    // Everything idle for a day is stale: the open section has a heading and the rows' last
    // badge is `stale`.
    let stale = build(
        &tree,
        &setup,
        &[],
        TimeDelta::days(3650),
        TimeDelta::days(1),
        false,
        &none,
    );
    let heading = title(&stale, "Stale (2)");
    assert_eq!(heading.disclosure, Some(true));
    assert!(heading.badges.is_empty());
    for slug in ["p", "act"] {
        let line = title(&stale, slug);
        assert_eq!(labels(line), ["stale"], "{slug}");
        assert_eq!(line.badges, [Badge::new(BadgeKind::Stale)]);
    }
    // Folded, the heading says so and the rows are not listed.
    let closed = Setup {
        show_stale: false,
        ..setup.clone()
    };
    let folded = build(
        &tree,
        &closed,
        &[],
        TimeDelta::days(3650),
        TimeDelta::days(1),
        false,
        &none,
    );
    assert_eq!(title(&folded, "Stale (2)").disclosure, Some(false));

    // A graph carries nothing.
    let graph = build(
        &tree,
        &setup,
        &project,
        TimeDelta::zero(),
        year,
        true,
        &none,
    );
    assert!(graph.graph && !graph.lines.is_empty());
    for line in &graph.lines {
        assert_eq!(line.dot, None);
        assert!(line.badges.is_empty());
        assert_eq!(line.disclosure, None);
        assert_eq!(line.progress, None);
        assert_eq!(line.rollup, None);
        assert!(!line.hide_trailing);
    }

    // Pull request numbers.
    assert_eq!(pr_number("https://github.com/o/r/pull/941"), Some(941));
    assert_eq!(pr_number("https://github.com/o/r/issues/7/"), Some(7));
    assert_eq!(pr_number("https://github.com/o/r/pulls"), None);
    assert_eq!(pr_number("https://github.com/o/r/commit/12"), None);
    assert_eq!(pr_number("https://github.com/o/r/pull/x"), None);
    assert_eq!(pr_number(""), None);
}
