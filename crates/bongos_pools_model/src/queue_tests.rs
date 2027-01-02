//! Queue items: their keys and record, the check of a push's fields, `pulls` entries, the inputs an
//! item gives its job, and the unattended choice of its run.

use std::collections::BTreeMap;

use crate::decl::{ExhaustedAction, FieldType, ItemField, QueueDecl};
use crate::queue::{
    BaseFix, Claim, ClaimBy, Healing, Item, ItemRefusal, ItemState, Link, LinkKind, MAX_LINK_NOTES,
    Priority, Stamp, StopEntry, TaskBranch, Unattended, UnattendedFrom, check_fields, item_inputs,
    item_key, item_prefix, oldest_takeable, parse_pulls, secret_field, seq_key, unattended_choice,
};

fn field(name: &str, ty: FieldType, optional: bool) -> ItemField {
    ItemField {
        name: name.to_string(),
        ty,
        optional,
    }
}

fn fixes() -> QueueDecl {
    QueueDecl {
        name: "fixes".to_string(),
        line: 2,
        title: None,
        item: vec![
            field("test", FieldType::Text, false),
            field("task", FieldType::Task, true),
            field("tries", FieldType::Number, true),
            field("flaky", FieldType::Bool, true),
        ],
        task_field: Some("task".to_string()),
        max_attempts: None,
        on_exhausted: ExhaustedAction::Notify,
        unattended: None,
        dedupe: None,
        key_lines: BTreeMap::new(),
    }
}

fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, text)| (name.to_string(), text.to_string()))
        .collect()
}

fn item(seq: u64, state: ItemState) -> Item {
    Item {
        scope: None,
        id: format!("id-{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: fields(&[("test", "t")]),
        state,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kim".to_string(),
            at: "2026-03-01T10:00:00Z".to_string(),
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

#[test]
fn item_keys_sort_in_push_order() {
    assert_eq!(item_key("fixes", 7), "item/fixes/00000000000000000007");
    assert!(item_key("fixes", 9) < item_key("fixes", 10));
    assert!(item_key("fixes", 10).starts_with(&item_prefix("fixes")));
    assert!(!item_key("fixes-2", 1).starts_with(&item_prefix("fixes")));
    assert_eq!(seq_key("fixes"), "seq/fixes");
}

#[test]
fn an_item_round_trips_through_toml() {
    let mut claimed = item(3, ItemState::Claimed);
    claimed.claim = Some(Claim {
        by: ClaimBy::Lane("build-1".to_string()),
        run: "0190run".to_string(),
        since: "2026-03-01T10:05:00Z".to_string(),
    });
    claimed.unattended = Some(false);
    claimed.refused = Some(ItemRefusal {
        reason: "no".to_string(),
        at: "2026-03-01T10:06:00Z".to_string(),
        workflow: Some("fix".to_string()),
    });
    let value = toml::Value::try_from(&claimed).unwrap();
    let back: Item = value.try_into().unwrap();
    assert_eq!(back, claimed);
}

#[test]
fn the_fields_of_a_push_follow_the_declaration() {
    let known = |task: &str| task == "0193task";
    assert_eq!(
        check_fields(&fixes(), &fields(&[("test", "a")]), known),
        Ok(())
    );
    assert_eq!(
        check_fields(
            &fixes(),
            &fields(&[
                ("test", "a"),
                ("task", "0193task"),
                ("tries", "2.5"),
                ("flaky", "true"),
            ]),
            known,
        ),
        Ok(())
    );
    let refused =
        |pairs: &[(&str, &str)]| check_fields(&fixes(), &fields(pairs), known).unwrap_err();
    assert_eq!(refused(&[]), "queue `fixes`: item field `test` is required");
    assert_eq!(
        refused(&[("test", "a"), ("note", "b")]),
        "queue `fixes` has no item field `note`"
    );
    assert_eq!(
        refused(&[("test", "a"), ("tries", "many")]),
        "queue `fixes`: item field `tries` is a number, not \"many\""
    );
    assert_eq!(
        refused(&[("test", "a"), ("flaky", "yes")]),
        "queue `fixes`: item field `flaky` is true or false, not \"yes\""
    );
    assert_eq!(
        refused(&[("test", "a"), ("task", "0193gone")]),
        "queue `fixes`: item field `task` names task 0193gone, which is not in master"
    );
}

#[test]
fn the_secret_field_is_the_first_whose_text_matches() {
    let given = fields(&[("a", "plain"), ("b", "token=abc"), ("c", "token=def")]);
    assert_eq!(
        secret_field(&given, |text| text.contains("token=")),
        Some("b")
    );
    assert_eq!(secret_field(&given, |_| false), None);
}

#[test]
fn the_oldest_takeable_item_is_taken() {
    let mut refused = item(1, ItemState::Open);
    refused.refused = Some(ItemRefusal {
        reason: "no".to_string(),
        at: String::new(),
        workflow: None,
    });
    let items = [
        item(0, ItemState::Claimed),
        refused,
        item(2, ItemState::Done),
        item(3, ItemState::Open),
        item(4, ItemState::Open),
    ];
    assert_eq!(
        oldest_takeable(&items, |_| true).map(|item| item.seq),
        Some(3)
    );
    assert_eq!(
        oldest_takeable(&items, |item| item.seq != 3).map(|item| item.seq),
        Some(4)
    );
    assert_eq!(oldest_takeable(&items, |_| false), None);
}

#[test]
fn an_item_runs_on_the_task_its_task_field_names() {
    let mut on_task = item(0, ItemState::Open);
    assert_eq!(on_task.task(&fixes()), None);
    on_task
        .fields
        .insert("task".to_string(), "0193task".to_string());
    assert_eq!(on_task.task(&fixes()), Some("0193task"));
    let mut no_field = fixes();
    no_field.task_field = None;
    assert_eq!(on_task.task(&no_field), None);
}

#[test]
fn pulls_entries_parse_with_their_priority_and_inputs() {
    let value: toml::Value = toml::from_str::<toml::Table>(
        r#"pulls = [
            { queue = "fixes", priority = "before_picker", workflow = "fix release", inputs = { failing = "item.test", note = "item.note" }, unattended = true, repo = "app", base = "main", merge_into = "queue/fixes" },
            { queue = "chores", priority = "after_picker", workflow = "chore" },
            { queue = "x", workflow = "w" },
            { queue = "x", workflow = "w", priority = "first" },
            { queue = "x" },
        ]"#,
    )
    .unwrap()
    .remove("pulls")
    .unwrap();
    let entries = parse_pulls(&value, 4);
    let first = entries[0].as_ref().unwrap();
    assert_eq!(first.priority, Priority::BeforePicker);
    assert_eq!(first.workflow, "fix release");
    assert_eq!(first.unattended, Some(true));
    assert_eq!(first.merge_into.as_deref(), Some("queue/fixes"));
    assert_eq!(first.line, 4);
    assert_eq!(entries[1].as_ref().unwrap().priority, Priority::AfterPicker);
    // An entry naming no priority comes after the picker.
    assert_eq!(entries[2].as_ref().unwrap().priority, Priority::AfterPicker);
    assert_eq!(
        entries[3].as_ref().unwrap_err(),
        "priority of a pulls entry is before_picker or after_picker, not \"first\""
    );
    assert_eq!(
        entries[4].as_ref().unwrap_err(),
        "a pulls entry needs a workflow"
    );

    let mut pushed = item(0, ItemState::Open);
    pushed
        .fields
        .insert("test".to_string(), "crates/a::b".to_string());
    // A missing optional field gives no input.
    assert_eq!(
        item_inputs(first, &pushed),
        vec![("failing".to_string(), "crates/a::b".to_string())]
    );
}

#[test]
fn the_unattended_choice_is_the_first_that_states_it() {
    let choice = |start, item, pulls, queue, lane| {
        let Unattended { value, from } = unattended_choice(start, item, pulls, queue, lane, true);
        (value, from)
    };
    use UnattendedFrom::*;
    let all = Some(false);
    assert_eq!(choice(all, all, all, all, all), (false, Start));
    assert_eq!(choice(None, all, Some(true), all, all), (false, Item));
    assert_eq!(choice(None, None, all, Some(true), all), (false, Pulls));
    assert_eq!(choice(None, None, None, all, Some(true)), (false, Queue));
    assert_eq!(choice(None, None, None, None, all), (false, Lane));
    assert_eq!(choice(None, None, None, None, None), (true, Project));
}

fn stamp(by: &str, at: &str) -> Stamp {
    Stamp {
        by: by.to_string(),
        at: at.to_string(),
    }
}

fn linked_item() -> Item {
    let mut linked = item(4, ItemState::Open);
    linked.before = vec![
        Link {
            kind: LinkKind::Task,
            id: "0190task-a".to_string(),
            name: "Build".to_string(),
            started: true,
            stopped: false,
            added: stamp("kim", "2026-03-02T09:00:00Z"),
        },
        Link {
            kind: LinkKind::Item,
            id: "0190item-b".to_string(),
            name: "Other".to_string(),
            started: false,
            stopped: false,
            added: stamp("lee", "2026-03-02T09:01:00Z"),
        },
    ];
    linked.after = vec![Link {
        kind: LinkKind::Task,
        id: "0190task-c".to_string(),
        name: "Ship".to_string(),
        started: false,
        stopped: false,
        added: stamp("kim", "2026-03-02T09:02:00Z"),
    }];
    linked.push_note("linked Build", "2026-03-02T09:00:00Z");
    linked
}

#[test]
fn an_item_without_links_serializes_as_before() {
    let text = toml::to_string(&item(1, ItemState::Open)).unwrap();
    let expected = r#"id = "id-1"
queue = "fixes"
seq = 1
state = "open"
attempts = 0

[fields]
test = "t"

[pushed]
by = "kim"
at = "2026-03-01T10:00:00Z"
"#;
    assert_eq!(text, expected);
    for key in ["before", "after", "link_notes"] {
        assert!(!text.contains(key), "{key} in {text}");
    }
}

#[test]
fn an_item_with_links_round_trips_through_toml() {
    let linked = linked_item();
    let text = toml::to_string(&linked).unwrap();
    assert_eq!(text.matches("started = true").count(), 1);
    assert_eq!(text.matches("started").count(), 1);
    let back: Item = toml::from_str(&text).unwrap();
    assert_eq!(back, linked);
    let value = toml::Value::try_from(&linked).unwrap();
    let back: Item = value.try_into().unwrap();
    assert_eq!(back, linked);
    assert_eq!(back.before[0].kind, LinkKind::Task);
    assert!(text.contains("kind = \"item\""));
}

#[test]
fn an_old_record_parses_with_no_links() {
    let old = r#"id = "id-1"
queue = "fixes"
seq = 1
state = "open"

[pushed]
by = "kim"
at = "2026-03-01T10:00:00Z"
"#;
    let parsed: Item = toml::from_str(old).unwrap();
    assert!(parsed.before.is_empty());
    assert!(parsed.after.is_empty());
    assert!(parsed.link_notes.is_empty());
}

#[test]
fn push_note_keeps_the_last_ten() {
    let mut notes = item(1, ItemState::Open);
    for n in 0..12 {
        notes.push_note(format!("note {n}"), format!("2026-03-03T10:00:{n:02}Z"));
    }
    assert_eq!(notes.link_notes.len(), MAX_LINK_NOTES);
    assert_eq!(notes.link_notes[0].text, "note 2");
    assert_eq!(notes.link_notes[9].text, "note 11");
    assert_eq!(notes.link_notes[9].at, "2026-03-03T10:00:11Z");
}

fn healing_person_item() -> Item {
    let mut held = item(8, ItemState::Open);
    held.healing = Some(Healing {
        stops: vec![
            StopEntry {
                run: "0190run-a".to_string(),
                task: "0190task".to_string(),
                at: "2026-03-03T10:00:00Z".to_string(),
                evidence: Some("exit 1".to_string()),
            },
            StopEntry {
                run: "0190run-b".to_string(),
                task: "0190task".to_string(),
                at: "2026-03-03T11:00:00Z".to_string(),
                evidence: None,
            },
        ],
        count: 2,
        depth: 1,
        subject: Some("0190task".to_string()),
        person: Some("kim".to_string()),
        heals: 3,
        ..Healing::default()
    });
    held
}

#[test]
fn an_item_without_healing_serializes_without_the_new_keys() {
    let text = toml::to_string(&linked_item()).unwrap();
    assert!(!text.contains("healing"));
    assert!(!text.contains("stopped"));
    let plain = toml::to_string(&item(1, ItemState::Open)).unwrap();
    assert!(!plain.contains("healing"));
}

#[test]
fn an_item_with_healing_round_trips_through_toml() {
    let held = healing_person_item();
    let text = toml::to_string(&held).unwrap();
    assert!(text.contains("healing"));
    let back: Item = toml::from_str(&text).unwrap();
    assert_eq!(back, held);
    let value = toml::Value::try_from(&held).unwrap();
    assert_eq!(value.try_into::<Item>().unwrap(), held);
}

#[test]
fn an_old_record_parses_without_healing_or_stopped() {
    let text = r#"id = "id-1"
queue = "fixes"
seq = 1
state = "open"

[fields]
test = "t"

[pushed]
by = "kim"
at = "2026-03-01T10:00:00Z"

[[before]]
kind = "task"
id = "0190task"
name = "Build"

[before.added]
by = "kim"
at = "2026-03-01T10:00:00Z"
"#;
    let parsed: Item = toml::from_str(text).unwrap();
    assert_eq!(parsed.healing, None);
    assert!(!parsed.before[0].stopped);
    let partial: Healing = toml::from_str("count = 1").unwrap();
    assert_eq!(partial.count, 1);
    assert!(partial.stops.is_empty());
    assert_eq!(partial.person, None);
}

#[test]
fn a_person_only_item_is_not_takeable() {
    let held = healing_person_item();
    assert!(!held.is_takeable());
    let items = [held.clone(), item(9, ItemState::Open)];
    assert_eq!(oldest_takeable(&items, |_| true).map(|i| i.seq), Some(9));
    let mut machine = held;
    machine.healing.as_mut().unwrap().person = None;
    assert!(machine.is_takeable());
}

#[test]
fn a_link_stopped_round_trips_and_is_omitted_when_false() {
    let mut linked = linked_item();
    linked.before[0].stopped = true;
    let text = toml::to_string(&linked).unwrap();
    assert_eq!(text.matches("stopped").count(), 1);
    let back: Item = toml::from_str(&text).unwrap();
    assert!(back.before[0].stopped);
    assert!(!back.before[1].stopped);
    assert_eq!(back, linked);
}

#[test]
fn the_healing_text_of_an_item_leads_with_the_class_and_reason_of_its_stop() {
    let mut held = healing_person_item();
    let plain = held.healing.as_ref().unwrap().text().unwrap();
    assert_eq!(held.healing_text(), Some(plain.clone()));
    held.fields.insert("class".to_string(), "task".to_string());
    held.fields
        .insert("reason".to_string(), "tests_failed".to_string());
    assert_eq!(
        held.healing_text(),
        Some(format!("task: tests_failed; {plain}"))
    );
    held.healing = None;
    assert_eq!(held.healing_text(), None);
}

fn branch_item(branch: TaskBranch) -> Item {
    let mut held = item(20, ItemState::Open);
    held.healing = Some(Healing {
        branch: Some(branch),
        ..Healing::default()
    });
    held
}

#[test]
fn old_healing_round_trips_byte_for_byte() {
    let old = "stops = []\ncount = 1\ndepth = 0\nheals = 2\n";
    let healing: Healing = toml::from_str(old).unwrap();
    assert_eq!(healing.branch, None);
    assert_eq!(healing.base, None);
    assert_eq!(healing.awaits_retry, None);
    let text = toml::to_string(&healing).unwrap();
    assert_eq!(text, old);
    for key in ["branch", "base", "awaits_retry"] {
        assert!(!text.contains(key), "{key}");
    }
}

#[test]
fn branch_text_names_retry_of_bound() {
    let mut held = branch_item(TaskBranch {
        task: "t".to_string(),
        node: Some("checks".to_string()),
        ..TaskBranch::default()
    });
    held.attempts = 1;
    assert_eq!(
        held.branch_text(3, 5).as_deref(),
        Some("retry 2 of 3 on its branch after a red gate")
    );
    assert_eq!(
        held.branch_text(9, 5).as_deref(),
        Some("retry 2 of 5 on its branch after a red gate")
    );
    held.healing.as_mut().unwrap().branch.as_mut().unwrap().node = Some("build".to_string());
    assert_eq!(
        held.branch_text(3, 5).as_deref(),
        Some("retry 2 of 3 on its branch after a failed build")
    );
    held.healing.as_mut().unwrap().awaits_retry = Some("t".to_string());
    assert_eq!(
        held.branch_text(3, 5).as_deref(),
        Some("retry 2 of 3 on its branch after a failed build; waits for the task's counted retry")
    );
    assert_eq!(item(1, ItemState::Open).branch_text(3, 5), None);
}

#[test]
fn branch_text_names_discard() {
    let mut held = branch_item(TaskBranch {
        snapshot: Some("1a2b3c4d5e".to_string()),
        discarded: Some("the task branch moved past the snapshot".to_string()),
        ..TaskBranch::default()
    });
    assert_eq!(
        held.branch_text(3, 5).as_deref(),
        Some("fix result discarded: the task branch moved past the snapshot (1a2b3c4)")
    );
    held.healing
        .as_mut()
        .unwrap()
        .branch
        .as_mut()
        .unwrap()
        .snapshot = None;
    assert_eq!(
        held.branch_text(3, 5).as_deref(),
        Some("fix result discarded: the task branch moved past the snapshot")
    );
}

#[test]
fn base_wait_text_names_test() {
    let mut held = item(21, ItemState::Open);
    assert_eq!(held.base_wait_text(), None);
    held.healing = Some(Healing {
        base: Some(BaseFix {
            base: "main".to_string(),
            check: "checks".to_string(),
            test: "t_one".to_string(),
            commit: None,
            tasks: vec!["a".to_string()],
        }),
        ..Healing::default()
    });
    assert_eq!(
        held.base_wait_text().as_deref(),
        Some("waits for the base fix of t_one")
    );
    assert_eq!(
        held.branch_text(3, 5).as_deref(),
        Some("base fix of t_one on main, for 1 task")
    );
    held.healing
        .as_mut()
        .unwrap()
        .base
        .as_mut()
        .unwrap()
        .tasks
        .push("b".to_string());
    assert_eq!(
        held.branch_text(3, 5).as_deref(),
        Some("base fix of t_one on main, for 2 tasks")
    );
}

#[test]
fn heal_task_prefers_task_field() {
    let queue = fixes();
    let mut held = branch_item(TaskBranch {
        task: "from-branch".to_string(),
        ..TaskBranch::default()
    });
    assert_eq!(held.heal_task(&queue).as_deref(), Some("from-branch"));
    held.fields
        .insert("task".to_string(), "from-field".to_string());
    assert_eq!(held.heal_task(&queue).as_deref(), Some("from-field"));
    assert_eq!(item(1, ItemState::Open).heal_task(&queue), None);
}
