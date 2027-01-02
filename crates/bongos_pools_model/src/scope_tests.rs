use chrono::{DateTime, Utc};

use crate::links_tests::item;
use crate::queue::{Item, ItemState};
use crate::scope::{
    CheckScope, MAX_AREAS, MAX_PATHS, Scope, ScopeHint, ScopeSource, TaskScope,
    UNPLACED_GRACE_MINUTES, placed, pull_rank, scope,
};

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn task() -> TaskScope {
    TaskScope {
        id: "task-7".to_string(),
        name: "build".to_string(),
        areas: strings(&["ui", "core", "ui"]),
    }
}

fn check() -> CheckScope {
    CheckScope {
        name: "lint".to_string(),
        paths: strings(&["src/b.rs", "src/a.rs", "src/b.rs"]),
    }
}

fn now() -> DateTime<Utc> {
    DateTime::parse_from_rfc3339("2026-01-01T12:00:00Z")
        .unwrap()
        .with_timezone(&Utc)
}

fn at(seq: u64, pushed: &str, areas: &[&str]) -> Item {
    let mut it = item(seq, ItemState::Open);
    it.pushed.at = pushed.to_string();
    it.areas = strings(areas);
    it
}

fn order(items: &[Item]) -> Vec<u64> {
    let mut sorted: Vec<&Item> = items.iter().collect();
    sorted.sort_by_key(|it| pull_rank(it, now(), UNPLACED_GRACE_MINUTES));
    sorted.iter().map(|it| it.seq).collect()
}

#[test]
fn given_lists_win_whole() {
    let hint = ScopeHint {
        given_areas: strings(&["z", "a", "a"]),
        task: Some(task()),
        check: Some(check()),
        ..Default::default()
    };
    let got = scope(&hint);
    assert_eq!(got.areas, strings(&["z", "a", "a"]));
    assert!(got.paths.is_empty());
    assert_eq!(got.source, ScopeSource::Given);
    assert_eq!(got.note(), "areas given");
}

#[test]
fn derived_from_a_task_only() {
    let hint = ScopeHint {
        task: Some(task()),
        ..Default::default()
    };
    let got = scope(&hint);
    assert_eq!(got.areas, strings(&["core", "ui"]));
    assert!(got.paths.is_empty());
    assert_eq!(
        got.source,
        ScopeSource::Derived {
            task: Some("task-7".to_string()),
            areas_from: Some("build".to_string()),
            paths_from: None,
        }
    );
    assert_eq!(got.note(), "areas derived from task build");
}

#[test]
fn derived_from_a_check_only() {
    let hint = ScopeHint {
        check: Some(check()),
        ..Default::default()
    };
    let got = scope(&hint);
    assert!(got.areas.is_empty());
    assert_eq!(got.paths, strings(&["src/b.rs", "src/a.rs"]));
    assert_eq!(got.note(), "paths from the inputs of check lint");
}

#[test]
fn derived_from_both() {
    let hint = ScopeHint {
        task: Some(task()),
        check: Some(check()),
        ..Default::default()
    };
    let got = scope(&hint);
    assert_eq!(
        got.source,
        ScopeSource::Derived {
            task: Some("task-7".to_string()),
            areas_from: Some("build".to_string()),
            paths_from: Some("lint".to_string()),
        }
    );
    assert_eq!(
        got.note(),
        "areas derived from task build; paths from the inputs of check lint"
    );
}

#[test]
fn nothing_known_is_unknown() {
    let hint = ScopeHint {
        unknown: Some("the log was cut off".to_string()),
        ..Default::default()
    };
    let got = scope(&hint);
    assert!(got.areas.is_empty() && got.paths.is_empty());
    assert_eq!(got.note(), "no areas: the log was cut off");
    let default = scope(&ScopeHint::default());
    assert_eq!(
        default.source,
        ScopeSource::Unknown {
            why: "the filer did not know them".to_string()
        }
    );
}

#[test]
fn caps_drop_and_count() {
    let hint = ScopeHint {
        given_areas: (0..65).map(|n| format!("a{n}")).collect(),
        given_paths: (0..257).map(|n| format!("p{n}")).collect(),
        ..Default::default()
    };
    let got = scope(&hint);
    assert_eq!(got.areas.len(), MAX_AREAS);
    assert_eq!(got.paths.len(), MAX_PATHS);
    assert_eq!((got.dropped_areas, got.dropped_paths), (1, 1));
    assert_eq!(
        got.note(),
        "areas given (dropped 1 areas, 1 paths over the cap)"
    );
    let hint = ScopeHint {
        given_paths: (0..260).map(|n| format!("p{n}")).collect(),
        ..Default::default()
    };
    assert_eq!(
        scope(&hint).note(),
        "areas given (dropped 4 paths over the cap)"
    );
}

#[test]
fn placed_item_ranks_before_a_younger_unplaced_one() {
    let placed_item = at(2, "2026-01-01T11:59:00Z", &["ui"]);
    let unplaced = at(1, "2026-01-01T11:58:00Z", &[]);
    assert!(placed(&placed_item) && !placed(&unplaced));
    assert_eq!(order(&[unplaced, placed_item]), vec![2, 1]);
}

#[test]
fn unplaced_past_grace_sorts_by_age_with_placed() {
    let old_unplaced = at(1, "2026-01-01T09:00:00Z", &[]);
    let placed_item = at(2, "2026-01-01T10:00:00Z", &["ui"]);
    let young_unplaced = at(3, "2026-01-01T11:30:00Z", &[]);
    assert_eq!(pull_rank(&old_unplaced, now(), 60).0, 0);
    assert_eq!(pull_rank(&young_unplaced, now(), 60).0, 1);
    assert_eq!(
        order(&[young_unplaced, placed_item, old_unplaced]),
        vec![1, 2, 3]
    );
}

#[test]
fn trigger_filed_unplaced_item_ranks_before_a_placed_one() {
    let mut trigger = at(1, "2026-01-01T11:59:00Z", &[]);
    trigger.pushed.by = "trigger fixer".to_string();
    let placed_item = at(2, "2026-01-01T11:00:00Z", &["ui"]);
    assert_eq!(pull_rank(&trigger, now(), 60).0, -1);
    assert_eq!(order(&[placed_item, trigger]), vec![1, 2]);
}

#[test]
fn non_trigger_unplaced_item_within_grace_stays_tier_one() {
    let mut it = at(1, "2026-01-01T11:59:00Z", &[]);
    it.pushed.by = "someone".to_string();
    assert_eq!(pull_rank(&it, now(), 60).0, 1);
}

#[test]
fn unparseable_push_time_is_not_past_grace() {
    let it = at(1, "t0", &[]);
    assert_eq!(pull_rank(&it, now(), 60), (1, "t0", 1));
}

#[test]
fn all_unplaced_within_grace_sorts_by_push_time_then_seq() {
    let items = vec![
        at(3, "2026-01-01T11:50:00Z", &[]),
        at(2, "2026-01-01T11:40:00Z", &[]),
        at(1, "2026-01-01T11:40:00Z", &[]),
    ];
    let mut by_key: Vec<&Item> = items.iter().collect();
    by_key.sort_by_key(|it| (it.pushed.at.clone(), it.seq));
    let expected: Vec<u64> = by_key.iter().map(|it| it.seq).collect();
    assert_eq!(order(&items), expected);
    assert_eq!(expected, vec![1, 2, 3]);
}

#[test]
fn serde_round_trips() {
    let sources = vec![
        ScopeSource::Given,
        ScopeSource::Derived {
            task: Some("t".to_string()),
            areas_from: Some("n".to_string()),
            paths_from: None,
        },
        ScopeSource::Derived {
            task: None,
            areas_from: None,
            paths_from: Some("c".to_string()),
        },
        ScopeSource::Unknown {
            why: "w".to_string(),
        },
    ];
    for source in sources {
        let text = toml::to_string(&source).unwrap();
        assert_eq!(toml::from_str::<ScopeSource>(&text).unwrap(), source);
    }
    let whole = scope(&ScopeHint {
        task: Some(task()),
        check: Some(check()),
        ..Default::default()
    });
    let text = toml::to_string(&whole).unwrap();
    assert_eq!(toml::from_str::<Scope>(&text).unwrap(), whole);
}
