//! Tests of the fix plan and the link check, over a fake tree of tasks.

use std::collections::BTreeMap;

use crate::links::{
    AreaMeet, FixHold, FixWait, GroupInFlight, ItemStanding, TaskFacts, check_links, glob_matches,
    plan,
};
use crate::queue::{Item, ItemState, Link, LinkKind, LinkNote, Stamp};

#[derive(Debug, Clone, Default)]
pub(crate) struct FakeTask {
    pub name: String,
    pub parent: Option<String>,
    pub done: bool,
    pub started: bool,
    /// The task's own waits; its ancestors' are added by `waits_on`.
    pub waits: Vec<String>,
}

/// A tree of tasks by id.
#[derive(Debug, Clone, Default)]
pub(crate) struct FakeFacts {
    pub tasks: BTreeMap<String, FakeTask>,
}

impl FakeFacts {
    pub fn add(&mut self, id: &str, name: &str, parent: Option<&str>) -> &mut FakeTask {
        self.tasks.insert(
            id.to_string(),
            FakeTask {
                name: name.to_string(),
                parent: parent.map(str::to_string),
                ..FakeTask::default()
            },
        );
        self.tasks.get_mut(id).unwrap()
    }

    fn is_under(&self, task: &str, group: &str) -> bool {
        let mut at = Some(task.to_string());
        while let Some(id) = at {
            if id == group {
                return true;
            }
            at = self.tasks.get(&id).and_then(|task| task.parent.clone());
        }
        false
    }
}

impl TaskFacts for FakeFacts {
    fn exists(&self, task: &str) -> bool {
        self.tasks.contains_key(task)
    }

    fn done(&self, task: &str) -> bool {
        self.tasks.get(task).is_some_and(|task| task.done)
    }

    fn started(&self, task: &str) -> bool {
        self.tasks
            .iter()
            .any(|(id, fact)| (fact.started || fact.done) && self.is_under(id, task))
    }

    fn name(&self, task: &str) -> Option<String> {
        self.tasks.get(task).map(|task| task.name.clone())
    }

    fn waits_on(&self, task: &str) -> Vec<String> {
        let mut waits = Vec::new();
        let mut at = self.tasks.get(task);
        while let Some(fact) = at {
            waits.extend(fact.waits.iter().cloned());
            at = fact
                .parent
                .as_ref()
                .and_then(|parent| self.tasks.get(parent));
        }
        waits
    }

    fn leaves(&self, task: &str) -> Vec<String> {
        if !self.exists(task) {
            return Vec::new();
        }
        self.tasks
            .keys()
            .filter(|id| {
                self.is_under(id, task)
                    && !self
                        .tasks
                        .values()
                        .any(|other| other.parent.as_deref() == Some(id.as_str()))
            })
            .cloned()
            .collect()
    }
}

pub(crate) fn item(seq: u64, state: ItemState) -> Item {
    Item {
        scope: None,
        id: format!("id-{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: BTreeMap::new(),
        state,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kim".to_string(),
            at: "t0".to_string(),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

pub(crate) fn task_link(id: &str) -> Link {
    Link {
        kind: LinkKind::Task,
        id: id.to_string(),
        name: format!("link name of {id}"),
        started: false,
        stopped: false,
        added: Stamp {
            by: "kim".to_string(),
            at: "t1".to_string(),
        },
    }
}

pub(crate) fn item_link(seq: u64) -> Link {
    Link {
        kind: LinkKind::Item,
        id: format!("id-{seq}"),
        name: format!("fixes#{seq}"),
        started: false,
        stopped: false,
        added: Stamp {
            by: "kim".to_string(),
            at: "t1".to_string(),
        },
    }
}

fn parser() -> FakeFacts {
    let mut facts = FakeFacts::default();
    facts.add("P", "Parser rework", None);
    facts
}

#[test]
fn a_free_item_is_pickable() {
    let items = vec![item(1, ItemState::Open)];
    let fix_plan = plan(&items, &FakeFacts::default());
    assert_eq!(fix_plan.items["id-1"], ItemStanding::Pickable);
    assert!(fix_plan.holds.is_empty());
}

#[test]
fn an_item_after_an_unfinished_task_waits_until_it_is_done() {
    let mut facts = parser();
    let mut fix = item(1, ItemState::Open);
    fix.after.push(task_link("P"));
    let items = vec![fix];

    let waits = plan(&items, &facts).items["id-1"].clone();
    let ItemStanding::Waits(reasons) = waits else {
        panic!("expected a wait, got {waits:?}");
    };
    assert_eq!(
        reasons,
        vec![FixWait::AfterTask {
            name: "Parser rework".to_string()
        }]
    );
    assert_eq!(reasons[0].to_string(), "after Parser rework");

    facts.tasks.get_mut("P").unwrap().done = true;
    assert_eq!(plan(&items, &facts).items["id-1"], ItemStanding::Pickable);
}

#[test]
fn a_later_free_item_is_pickable_while_an_earlier_one_waits() {
    let facts = parser();
    let mut first = item(1, ItemState::Open);
    first.after.push(task_link("P"));
    let items = vec![first, item(2, ItemState::Open)];
    let fix_plan = plan(&items, &facts);
    assert!(matches!(fix_plan.items["id-1"], ItemStanding::Waits(_)));
    assert_eq!(fix_plan.items["id-2"], ItemStanding::Pickable);
}

#[test]
fn items_that_are_not_open_have_ended() {
    let items: Vec<Item> = [
        ItemState::Claimed,
        ItemState::Done,
        ItemState::Exhausted,
        ItemState::Closed,
    ]
    .into_iter()
    .enumerate()
    .map(|(at, state)| item(at as u64 + 1, state))
    .collect();
    let fix_plan = plan(&items, &FakeFacts::default());
    assert!(
        fix_plan
            .items
            .values()
            .all(|standing| *standing == ItemStanding::Ended)
    );
}

#[test]
fn before_holds_an_unstarted_task_and_not_a_started_one() {
    let mut facts = FakeFacts::default();
    facts.add("A", "Alpha", None);
    facts.add("B", "Beta", None).started = true;
    facts.add("C", "Gamma", None);
    let mut fix = item(3, ItemState::Claimed);
    fix.before = vec![task_link("A"), task_link("B"), task_link("C")];
    fix.before[2].started = true;
    let fix_plan = plan(&[fix], &facts);
    assert_eq!(
        fix_plan.holds,
        BTreeMap::from([(
            "A".to_string(),
            vec![FixHold {
                item: "id-3".to_string(),
                name: "fixes#3".to_string(),
                exhausted: false,
                note: None,
            }]
        )])
    );
    assert_eq!(
        fix_plan.holds["A"][0].to_string(),
        "fix fixes#3 comes before it"
    );

    facts.tasks.get_mut("A").unwrap().started = true;
    let mut fix = item(3, ItemState::Claimed);
    fix.before = vec![task_link("A")];
    assert!(plan(&[fix], &facts).holds.is_empty());
}

#[test]
fn a_hold_carries_the_retry_text_of_its_fix() {
    use crate::queue::Healing;
    use crate::retry::{ExhaustReason, Retry};

    let mut facts = FakeFacts::default();
    facts.add("A", "Alpha", None);
    let mut fix = item(3, ItemState::Exhausted);
    fix.before = vec![task_link("A")];
    let plain = plan(std::slice::from_ref(&fix), &facts);
    assert_eq!(plain.holds["A"][0].note, None);

    // 2027-01-01 14:20:00 UTC.
    fix.healing = Some(Healing {
        retry: Some(Retry {
            reason: ExhaustReason::Fix,
            rounds: 1,
            next_at: Some(1_798_813_200),
            ..Retry::default()
        }),
        ..Healing::default()
    });
    let expected = fix.retry_text(&chrono::Utc, 4);
    assert_eq!(
        expected.as_deref(),
        Some(
            "exhausted (fix); next retry at 2027-01-01 14:20 UTC, round 2 of 4, or at the next \
             release or definitions change"
        )
    );
    let held = plan(&[fix], &facts);
    assert_eq!(held.holds["A"][0].note, expected);
}

#[test]
fn a_stopped_link_holds_a_started_task_until_the_fix_is_done() {
    let mut facts = FakeFacts::default();
    facts.add("A", "Alpha", None).started = true;
    let link = |started| {
        let mut link = task_link("A");
        link.started = started;
        link.stopped = true;
        link
    };
    for started in [false, true] {
        let mut fix = item(1, ItemState::Open);
        fix.before = vec![link(started)];
        let held = plan(&[fix.clone()], &facts).holds;
        assert_eq!(held["A"][0].item, "id-1");
        fix.state = ItemState::Done;
        assert!(plan(&[fix], &facts).holds.is_empty());
    }
}

#[test]
fn a_done_task_is_not_held() {
    let mut facts = FakeFacts::default();
    facts.add("A", "Alpha", None).done = true;
    let mut fix = item(1, ItemState::Open);
    fix.before.push(task_link("A"));
    assert!(plan(&[fix], &facts).holds.is_empty());
}

#[test]
fn an_exhausted_fix_marks_its_holds() {
    let mut facts = FakeFacts::default();
    facts.add("A", "Alpha", None);
    let mut fix = item(3, ItemState::Exhausted);
    fix.before.push(task_link("A"));
    let fix_plan = plan(&[fix], &facts);
    let hold = &fix_plan.holds["A"][0];
    assert!(hold.exhausted);
    assert_eq!(hold.to_string(), "held by exhausted fix fixes#3");
}

#[test]
fn an_item_after_a_live_fix_waits_and_names_it() {
    let mut later = item(4, ItemState::Open);
    later.after.push(item_link(3));
    for (state, text) in [
        (ItemState::Open, "after fixes#3"),
        (ItemState::Claimed, "after fixes#3"),
        (ItemState::Exhausted, "after exhausted fix fixes#3"),
    ] {
        let items = vec![item(3, state), later.clone()];
        let ItemStanding::Waits(reasons) =
            plan(&items, &FakeFacts::default()).items["id-4"].clone()
        else {
            panic!("expected a wait after a {state:?} fix");
        };
        assert_eq!(reasons.len(), 1);
        assert_eq!(reasons[0].to_string(), text);
    }
}

#[test]
fn closing_or_finishing_a_fix_releases_its_links() {
    let mut facts = FakeFacts::default();
    facts.add("A", "Alpha", None);
    for state in [ItemState::Done, ItemState::Closed] {
        let mut earlier = item(2, state);
        earlier.before.push(item_link(5));
        earlier.before.push(task_link("A"));
        let mut later = item(4, ItemState::Open);
        later.after.push(item_link(2));
        let items = vec![earlier, later, item(5, ItemState::Open)];
        let fix_plan = plan(&items, &facts);
        assert_eq!(fix_plan.items["id-4"], ItemStanding::Pickable, "{state:?}");
        assert_eq!(fix_plan.items["id-5"], ItemStanding::Pickable, "{state:?}");
        assert!(fix_plan.holds.is_empty(), "{state:?}");
    }
}

#[test]
fn a_live_fix_before_an_item_keeps_it_waiting() {
    let mut earlier = item(2, ItemState::Claimed);
    earlier.before.push(item_link(5));
    let items = vec![earlier, item(5, ItemState::Open)];
    let ItemStanding::Waits(reasons) = plan(&items, &FakeFacts::default()).items["id-5"].clone()
    else {
        panic!("expected a wait");
    };
    assert_eq!(
        reasons,
        vec![FixWait::ItemBefore {
            name: "fixes#2".to_string()
        }]
    );
    assert_eq!(reasons[0].to_string(), "fix fixes#2 comes before it");
}

#[test]
fn a_missing_task_or_item_is_satisfied() {
    let mut fix = item(1, ItemState::Open);
    fix.after.push(task_link("gone"));
    fix.after.push(item_link(9));
    fix.before.push(task_link("gone too"));
    let fix_plan = plan(&[fix], &FakeFacts::default());
    assert_eq!(fix_plan.items["id-1"], ItemStanding::Pickable);
    assert!(fix_plan.holds.is_empty());
}

#[test]
fn a_task_name_falls_back_to_the_link_name() {
    let mut facts = FakeFacts::default();
    facts.add("P", "", None);
    let mut fix = item(1, ItemState::Open);
    fix.after.push(task_link("P"));
    let facts = NamelessFacts(facts);
    let ItemStanding::Waits(reasons) = plan(&[fix], &facts).items["id-1"].clone() else {
        panic!("expected a wait");
    };
    assert_eq!(reasons[0].to_string(), "after link name of P");
}

/// Facts that know no task names.
struct NamelessFacts(FakeFacts);

impl TaskFacts for NamelessFacts {
    fn exists(&self, task: &str) -> bool {
        self.0.exists(task)
    }
    fn done(&self, task: &str) -> bool {
        self.0.done(task)
    }
    fn started(&self, task: &str) -> bool {
        self.0.started(task)
    }
    fn name(&self, _task: &str) -> Option<String> {
        None
    }
    fn waits_on(&self, task: &str) -> Vec<String> {
        self.0.waits_on(task)
    }
    fn leaves(&self, task: &str) -> Vec<String> {
        self.0.leaves(task)
    }
}

fn group() -> FakeFacts {
    let mut facts = FakeFacts::default();
    facts.add("G", "Grammar", None);
    facts.add("L", "Lexer", Some("G"));
    facts.add("M", "Macros", Some("G"));
    facts.add("X", "Xref", None);
    facts.add("Y", "Yank", None);
    facts
}

#[test]
fn a_link_to_the_item_itself_is_refused() {
    let mut fix = item(4, ItemState::Open);
    fix.after.push(item_link(4));
    let error = check_links(&fix, &[], &group()).unwrap_err();
    assert_eq!(error, "fixes#4 cannot be linked to itself");
}

#[test]
fn a_target_in_both_lists_is_refused() {
    let mut fix = item(4, ItemState::Open);
    fix.after.push(task_link("X"));
    fix.before.push(task_link("X"));
    let error = check_links(&fix, &[], &group()).unwrap_err();
    assert_eq!(error, "fixes#4 cannot come both before and after Xref");

    let mut fix = item(4, ItemState::Open);
    fix.after.push(item_link(2));
    fix.before.push(item_link(2));
    let error = check_links(&fix, &[item(2, ItemState::Open)], &group()).unwrap_err();
    assert_eq!(error, "fixes#4 cannot come both before and after fixes#2");
}

#[test]
fn a_cycle_through_task_waits_is_refused() {
    let mut facts = group();
    facts
        .tasks
        .get_mut("Y")
        .unwrap()
        .waits
        .push("X".to_string());
    let mut fix = item(4, ItemState::Open);
    fix.before.push(task_link("X"));
    fix.after.push(task_link("Y"));
    let error = check_links(&fix, &[], &facts).unwrap_err();
    assert_eq!(
        error,
        "fixes#4 must come after Yank and before Xref, and Xref comes before Yank"
    );
}

#[test]
fn after_group_before_its_leaf_is_refused() {
    let mut fix = item(4, ItemState::Open);
    fix.after.push(task_link("G"));
    fix.before.push(task_link("L"));
    let error = check_links(&fix, &[], &group()).unwrap_err();
    assert_eq!(
        error,
        "fixes#4 must come after Grammar and before Lexer, and Lexer is part of Grammar"
    );
}

#[test]
fn after_a_leaf_before_its_group_is_refused() {
    let mut fix = item(4, ItemState::Open);
    fix.after.push(task_link("L"));
    fix.before.push(task_link("G"));
    let error = check_links(&fix, &[], &group()).unwrap_err();
    assert_eq!(
        error,
        "fixes#4 must come after Lexer and before Grammar, and Lexer is part of Grammar"
    );
}

#[test]
fn a_legal_pair_is_accepted() {
    let mut fix = item(4, ItemState::Open);
    fix.after.push(task_link("L"));
    fix.before.push(task_link("M"));
    fix.before.push(task_link("X"));
    assert_eq!(check_links(&fix, &[], &group()), Ok(Vec::new()));
}

#[test]
fn two_fixes_each_before_the_other_are_refused() {
    let mut other = item(2, ItemState::Open);
    other.before.push(item_link(4));
    let mut fix = item(4, ItemState::Open);
    fix.before.push(item_link(2));
    let error = check_links(&fix, &[other.clone()], &group()).unwrap_err();
    assert_eq!(error, "fixes#4 and fixes#2 each come before the other");

    other.state = ItemState::Closed;
    assert_eq!(check_links(&fix, &[other], &group()), Ok(Vec::new()));
}

#[test]
fn a_cycle_through_another_fix_is_refused() {
    let mut other = item(2, ItemState::Exhausted);
    other.after.push(task_link("X"));
    other.before.push(task_link("Y"));
    let mut fix = item(4, ItemState::Open);
    fix.after.push(task_link("Y"));
    fix.before.push(task_link("X"));
    let error = check_links(&fix, &[other], &group()).unwrap_err();
    assert_eq!(
        error,
        "fixes#4 must come after Yank and before Xref, and Xref comes before fixes#2, and fixes#2 comes before Yank"
    );
}

#[test]
fn the_item_itself_in_the_list_of_others_is_skipped() {
    let mut stored = item(4, ItemState::Open);
    stored.before.push(task_link("G"));
    let mut fix = item(4, ItemState::Open);
    fix.after.push(task_link("X"));
    assert_eq!(check_links(&fix, &[stored], &group()), Ok(Vec::new()));
}

#[test]
fn a_started_before_task_yields_a_note() {
    let mut facts = group();
    facts.tasks.get_mut("L").unwrap().started = true;
    let mut fix = item(4, ItemState::Open);
    fix.before.push(task_link("G"));
    fix.before.push(task_link("X"));
    assert_eq!(
        check_links(&fix, &[], &facts),
        Ok(vec![LinkNote {
            text: "Grammar had already started".to_string(),
            at: "t1".to_string(),
        }])
    );

    fix.before[0].started = true;
    assert_eq!(check_links(&fix, &[], &facts), Ok(Vec::new()));
}

/// Facts with a fixed list of groups in flight.
struct Groups(Vec<GroupInFlight>);

impl TaskFacts for Groups {
    fn exists(&self, _: &str) -> bool {
        false
    }
    fn done(&self, _: &str) -> bool {
        false
    }
    fn started(&self, _: &str) -> bool {
        false
    }
    fn name(&self, _: &str) -> Option<String> {
        None
    }
    fn waits_on(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
    fn leaves(&self, _: &str) -> Vec<String> {
        Vec::new()
    }
    fn groups_in_flight(&self) -> Vec<GroupInFlight> {
        self.0.clone()
    }
}

fn flight(areas: &[&str], changed: Option<&[&str]>, parked: bool) -> GroupInFlight {
    GroupInFlight {
        task: "G".to_string(),
        name: "Parser rework".to_string(),
        areas: areas.iter().map(|area| area.to_string()).collect(),
        changed: changed.map(|files| files.iter().map(|file| file.to_string()).collect()),
        truncated: false,
        parked,
    }
}

fn standing(fix: Item, group: GroupInFlight) -> ItemStanding {
    plan(&[fix], &Groups(vec![group])).items["id-1"].clone()
}

#[test]
fn an_old_item_record_reads_with_no_areas_or_paths() {
    let written = toml::to_string(&item(1, ItemState::Open)).unwrap();
    assert!(!written.contains("areas") && !written.contains("paths"));
    let read: Item = toml::from_str(&written).unwrap();
    assert!(read.areas.is_empty() && read.paths.is_empty());
}

#[test]
fn a_fix_meeting_a_group_by_area_waits_and_names_it() {
    let mut fix = item(1, ItemState::Open);
    fix.areas = vec!["editor".to_string(), "parser".to_string()];
    let got = standing(fix, flight(&["parser", "ui"], None, false));
    let expected = FixWait::AreaGroup {
        task: "G".to_string(),
        name: "Parser rework".to_string(),
        by: AreaMeet::Area("parser".to_string()),
    };
    assert_eq!(got, ItemStanding::Waits(vec![expected.clone()]));
    assert_eq!(
        expected.to_string(),
        "waits for task group Parser rework (area parser)"
    );
}

#[test]
fn a_parked_group_holds_no_fix() {
    let mut fix = item(1, ItemState::Open);
    fix.areas = vec!["parser".to_string()];
    assert_eq!(
        standing(fix, flight(&["parser"], None, true)),
        ItemStanding::Pickable
    );
}

#[test]
fn a_path_glob_meets_a_changed_file_and_unknown_changes_never_meet() {
    let mut fix = item(1, ItemState::Open);
    fix.paths = vec!["crates/parser/**".to_string()];
    let got = standing(
        fix.clone(),
        flight(&[], Some(&["docs/a.md", "crates/parser/src/lib.rs"]), false),
    );
    let ItemStanding::Waits(waits) = got else {
        panic!("expected a wait, got {got:?}");
    };
    assert_eq!(
        waits[0].to_string(),
        "waits for task group Parser rework (path crates/parser/**)"
    );
    assert_eq!(
        standing(fix.clone(), flight(&[], None, false)),
        ItemStanding::Pickable
    );
    assert_eq!(
        standing(fix, flight(&[], Some(&["docs/a.md"]), false)),
        ItemStanding::Pickable
    );
}

#[test]
fn a_fix_with_no_areas_or_paths_is_unchanged() {
    let fix = item(1, ItemState::Open);
    assert_eq!(
        standing(fix, flight(&["parser"], Some(&["a.rs"]), false)),
        ItemStanding::Pickable
    );
}

// A placed item held by a group does not hold an unplaced one back, and the unplaced one goes
// while the group is in flight.
#[test]
fn a_placed_fix_held_by_a_group_leaves_an_unplaced_one_pickable() {
    let mut placed = item(1, ItemState::Open);
    placed.areas = vec!["parser".to_string()];
    let unplaced = item(2, ItemState::Open);
    let plan = plan(
        &[placed, unplaced],
        &Groups(vec![flight(&["parser"], Some(&["a.rs"]), false)]),
    );
    assert!(matches!(plan.items["id-1"], ItemStanding::Waits(_)));
    assert_eq!(plan.items["id-2"], ItemStanding::Pickable);
}

#[test]
fn globs_match_whole_paths() {
    assert!(glob_matches("a/*.rs", "a/b.rs"));
    assert!(!glob_matches("a/*.rs", "a/b/c.rs"));
    assert!(glob_matches("a/**/c.rs", "a/b/c.rs"));
    assert!(glob_matches("a/**/c.rs", "a/c.rs"));
    assert!(glob_matches("a/b.rs", "a/b.rs"));
    assert!(!glob_matches("a/b", "a/b.rs"));
}
