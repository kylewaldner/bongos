use std::collections::BTreeMap;

use crate::decl::QueueDecl;
use crate::dedupe::{fold, target};
use crate::links_tests::{item, task_link};
use crate::queue::{Item, ItemState};

fn decl(dedupe: Option<&str>) -> QueueDecl {
    QueueDecl {
        name: "fixes".to_string(),
        line: 1,
        title: None,
        item: Vec::new(),
        task_field: None,
        max_attempts: None,
        on_exhausted: Default::default(),
        unattended: None,
        dedupe: dedupe.map(str::to_string),
        key_lines: BTreeMap::new(),
    }
}

fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

fn with_signature(seq: u64, state: ItemState, signature: &str) -> Item {
    let mut it = item(seq, state);
    it.fields = fields(&[("signature", signature)]);
    it
}

#[test]
fn a_live_item_with_the_same_field_is_the_target() {
    let push = fields(&[("signature", "abc")]);
    for state in [ItemState::Open, ItemState::Claimed, ItemState::Exhausted] {
        let items = vec![
            with_signature(1, ItemState::Open, "zzz"),
            with_signature(2, state, "abc"),
        ];
        assert_eq!(
            target(&items, &decl(Some("signature")), &push).map(|i| i.seq),
            Some(2)
        );
    }
}

#[test]
fn an_ended_item_is_not_a_target() {
    let push = fields(&[("signature", "abc")]);
    for state in [ItemState::Done, ItemState::Closed] {
        let items = vec![with_signature(1, state, "abc")];
        assert!(target(&items, &decl(Some("signature")), &push).is_none());
    }
}

#[test]
fn no_dedupe_declared_means_no_target() {
    let items = vec![with_signature(1, ItemState::Open, "abc")];
    assert!(target(&items, &decl(None), &fields(&[("signature", "abc")])).is_none());
}

#[test]
fn fold_counts_trims_and_merges_links() {
    let mut it = with_signature(1, ItemState::Open, "abc");
    let push = fields(&[("run", "r1"), ("task", "t1"), ("evidence", "log")]);
    let before = [task_link("A")];
    let after = [task_link("B")];
    fold(&mut it, &push, (&before, &after), "s1", 2);
    let h = it.healing.clone().unwrap();
    assert_eq!(h.count, 1);
    assert_eq!(h.stops[0].run, "r1");
    assert_eq!(h.stops[0].task, "t1");
    assert_eq!(h.stops[0].at, "s1");
    assert_eq!(h.stops[0].evidence.as_deref(), Some("log"));

    fold(
        &mut it,
        &fields(&[("run", "r2")]),
        (&before, &after),
        "s2",
        2,
    );
    fold(
        &mut it,
        &fields(&[("run", "r3")]),
        (&[task_link("C")], &[]),
        "s3",
        2,
    );
    let h = it.healing.unwrap();
    assert_eq!(h.count, 3);
    let runs: Vec<_> = h.stops.iter().map(|s| s.run.as_str()).collect();
    assert_eq!(runs, ["r2", "r3"]);
    assert_eq!(h.stops[1].evidence, None);
    let ids: Vec<_> = it.before.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, ["A", "C"]);
    assert_eq!(it.after.len(), 1);
}
