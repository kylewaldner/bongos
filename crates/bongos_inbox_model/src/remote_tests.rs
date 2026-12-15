use super::*;
use chrono::{TimeZone as _, Utc};

fn item(target: Option<&str>) -> Item {
    Item {
        version: 1,
        kind: "note".into(),
        created: Utc.with_ymd_and_hms(2026, 1, 2, 3, 4, 5).unwrap(),
        source: "agent/review".into(),
        group: None,
        target: target.map(str::to_string),
        summary: "a summary".into(),
        actions: vec!["accept".into()],
        extra: Vec::new(),
        body: "body\n".into(),
        body_loaded: true,
    }
}

fn of(project: &str, target: Option<&str>) -> Item {
    let mut item = item(target);
    item.extra.push((PROJECT.to_string(), project.to_string()));
    item
}

fn maildir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    maildir::ensure_layout(dir.path()).unwrap();
    dir
}

fn local(id: &str) -> LocalItem {
    LocalItem {
        id: id.into(),
        text: format::render(&item(None)),
        machine_only: false,
    }
}

#[test]
fn paths_and_processes_of_this_machine_are_machine_only() {
    for target in ["/home/me/notes.md", "~/notes.md", "pid:42", "process:cargo"] {
        assert!(machine_only(&item(Some(target))), "{target}");
    }
    for target in ["plan.md:12", "task:t1", "run:r1"] {
        assert!(!machine_only(&item(Some(target))), "{target}");
    }
    assert!(!machine_only(&item(None)));
}

#[test]
fn local_items_skip_delivered_remote_items_and_flag_machine_only() {
    let dir = maildir();
    let shared = maildir::deliver(dir.path(), &of("p1", Some("task:t1"))).unwrap();
    maildir::deliver(dir.path(), &of("p1", Some("/etc/hosts"))).unwrap();
    maildir::deliver(dir.path(), &of("p2", None)).unwrap();
    maildir::deliver(dir.path(), &item(None)).unwrap();
    let remote = RemoteItem::new("other", &format::render(&item(None)));
    deliver_remote(dir.path(), "r-1", &remote).unwrap();

    let items = local_items(dir.path(), "p1").unwrap();
    assert_eq!(items.len(), 2);
    let shared_id = shared.file_name().unwrap().to_str().unwrap();
    let flags: Vec<(bool, bool)> = items
        .iter()
        .map(|item| (item.id == shared_id, item.machine_only))
        .collect();
    assert!(flags.contains(&(true, false)));
    assert!(flags.contains(&(false, true)));
}

#[test]
fn known_ids_hold_local_uniques_and_remote_ids_even_archived() {
    let dir = maildir();
    let path = deliver_remote(
        dir.path(),
        "r-1",
        &RemoteItem::new("other", &format::render(&item(None))),
    )
    .unwrap();
    let delivered = format::parse(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(remote_id(&delivered), Some("r-1"));
    let entry = maildir::scan(dir.path()).unwrap().remove(0);
    maildir::archive(dir.path(), &entry).unwrap();
    let local = maildir::deliver(dir.path(), &item(None)).unwrap();

    let known = known_ids(dir.path()).unwrap();
    assert!(known.contains("r-1"));
    assert!(known.contains(local.file_name().unwrap().to_str().unwrap()));
    assert_eq!(known.len(), 2);
}

#[test]
fn publish_writes_when_absent_and_notes_another_machines_record() {
    let mine = local("u1");
    let Publish::Write(body) = publish("a", &mine, None).unwrap() else {
        panic!("an absent record is written");
    };
    let written = RemoteItem::parse(&body).unwrap();
    assert_eq!(written.origin, "a");
    assert_eq!(written.item(), Some(mine.text.as_str()));

    assert_eq!(publish("a", &mine, Some(&body)).unwrap(), Publish::Done);

    let Publish::Write(noted) = publish("b", &mine, Some(&body)).unwrap() else {
        panic!("another machine's record gets a note");
    };
    let noted = RemoteItem::parse(&noted).unwrap();
    assert_eq!(noted.origin, "a");
    assert!(noted.files.contains_key("notes/b.md"));
    assert_eq!(
        publish("b", &mine, Some(&noted.render())).unwrap(),
        Publish::Done
    );
    assert!(publish("b", &mine, Some("not = [toml")).is_err());
}

#[test]
fn a_marker_of_another_handoff_starts_afresh() {
    let stored = PublishMarker {
        handoff: 1,
        items: BTreeSet::from(["u1".to_string()]),
        complete: true,
    };
    assert_eq!(PublishMarker::for_handoff(Some(stored.clone()), 1), stored);
    assert_eq!(
        PublishMarker::for_handoff(Some(stored), 2),
        PublishMarker {
            handoff: 2,
            ..PublishMarker::default()
        }
    );
}
