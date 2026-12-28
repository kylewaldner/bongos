//! The chat sources of a project removal: what they report for a project and what forgetting does.
//! Chats run over display-only terminals (no process); the task to project mapping is a table.

use std::sync::Arc;

use bongos_chat_model::{Agent, ChatRecord, record_path, write_record};
use bongos_project_repo::{ActivitySource, MachineRecordSource};
use gpui::TestAppContext;

use crate::buffer_tests::{World, setup};
use crate::project_sources::{Resolver, build_for_test};
use crate::runtime_tests::write;

const HANG_GUARD: std::time::Duration = std::time::Duration::from_secs(60);

fn resolver() -> Resolver {
    Arc::new(|task_id, _| match task_id {
        "t1" => Some("project-a".to_string()),
        "t2" => Some("project-b".to_string()),
        _ => None,
    })
}

/// A world with the sources built over its runtime, and the chats the tests need.
struct Fixture {
    world: World,
    activity: Arc<dyn ActivitySource>,
    records: Arc<dyn MachineRecordSource>,
}

async fn fixture(cx: &mut TestAppContext) -> Fixture {
    let mut world = setup(cx).await;
    let (activity, records) = world
        .cx
        .update(|_, cx| build_for_test(&world.runtime, resolver(), cx));
    world.cx.run_until_parked();
    Fixture {
        world,
        activity,
        records,
    }
}

impl Fixture {
    /// A prompted record in a task directory beside the world's task, waited for in the index.
    /// `task` is the content of its `task.toml`.
    async fn record_in(&mut self, dir: &str, task: &str) -> ChatRecord {
        let scope = self.world.scope.parent().unwrap().join(dir);
        write(&scope.join("task.toml"), task);
        let mut record = ChatRecord::new(Agent::Claude, "plan", scope.clone());
        record.prompted = true;
        record.session_id = Some(format!("session-of-{}", record.id));
        let path = record_path(&scope, &record.id);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        write_record(&path, &record).unwrap();
        let (store, id) = (self.world.store.clone(), record.id.clone());
        crate::runtime_tests::wait_for(
            &mut self.world.cx,
            "the record in the index",
            HANG_GUARD,
            |cx| store.read_with(cx, |store, _| store.find(&id).is_some()),
        )
        .await;
        self.world.cx.run_until_parked();
        record
    }
}

fn task_toml(id: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"Goal\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n"
    )
}

#[gpui::test]
async fn test_a_running_chat_agent_of_the_project_is_an_activity_line(cx: &mut TestAppContext) {
    let mut f = fixture(cx).await;
    assert!(f.activity.activity("project-a").is_empty());
    assert_eq!(f.records.count("project-a"), vec![("chats".to_string(), 0)]);

    let record = f.world.record("backfill chat").await;
    f.world.run(&record, false);
    f.world.cx.run_until_parked();

    let lines = f.activity.activity("project-a");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("backfill chat"), "{lines:?}");
    assert!(f.activity.activity("project-b").is_empty());
}

#[gpui::test]
async fn test_a_launching_chat_is_an_activity_line_before_the_launch_finishes(
    cx: &mut TestAppContext,
) {
    let mut f = fixture(cx).await;
    let record = f.world.record("launching chat").await;
    f.world.cx.run_until_parked();
    assert!(f.activity.activity("project-a").is_empty());

    let guard = f.world.runtime.update(&mut f.world.cx, |runtime, cx| {
        runtime.mark_launching_for_test(&record.id, cx)
    });
    f.world.cx.run_until_parked();

    let lines = f.activity.activity("project-a");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("launching chat"), "{lines:?}");
    drop(guard);
}

#[gpui::test]
async fn test_a_finished_chat_is_not_an_activity_line(cx: &mut TestAppContext) {
    let mut f = fixture(cx).await;
    let record = f.world.record("done chat").await;
    f.world.run(&record, false);
    assert_eq!(f.activity.activity("project-a").len(), 1);

    let id = record.id.clone();
    f.world
        .runtime
        .update(&mut f.world.cx, |runtime, cx| runtime.close(&id, cx));
    f.world.cx.run_until_parked();

    assert!(f.activity.activity("project-a").is_empty());
    // The record stays, so the chat still counts.
    assert_eq!(f.records.count("project-a"), vec![("chats".to_string(), 1)]);
}

#[gpui::test]
async fn test_the_count_is_the_chats_of_the_project_only(cx: &mut TestAppContext) {
    let mut f = fixture(cx).await;
    assert_eq!(f.records.count("project-a"), vec![("chats".to_string(), 0)]);
    f.world.record("one").await;
    f.world.record("two").await;
    f.record_in("other", &task_toml("t2")).await;

    assert_eq!(f.records.count("project-a"), vec![("chats".to_string(), 2)]);
    assert_eq!(f.records.count("project-b"), vec![("chats".to_string(), 1)]);
    assert_eq!(f.records.count("project-c"), vec![("chats".to_string(), 0)]);
    assert!(f.records.paths("project-a").is_empty());
}

#[gpui::test]
async fn test_forget_closes_the_open_chat_buffer(cx: &mut TestAppContext) {
    let mut f = fixture(cx).await;
    let mine = f.world.record("mine").await;
    let other = f.record_in("other", &task_toml("t2")).await;
    let buffers = f.world.cx.update(|_, cx| {
        (
            crate::buffer::chat_buffer(&mine.id, None, cx),
            crate::buffer::chat_buffer(&other.id, None, cx),
        )
    });
    assert!(buffers.0.is_some() && buffers.1.is_some());
    f.world.run(&mine, false);
    f.world.cx.run_until_parked();
    let before = std::fs::read(record_path(&f.world.scope, &mine.id)).unwrap();

    f.records.forget("project-a").unwrap();
    f.world.cx.run_until_parked();

    f.world.cx.update(|_, cx| {
        assert!(crate::buffer::existing_chat_buffer(&mine.id, cx).is_none());
        assert!(crate::buffer::existing_chat_buffer(&other.id, cx).is_some());
    });
    // Nothing was deleted.
    let path = record_path(&f.world.scope, &mine.id);
    assert!(path.exists());
    assert_eq!(std::fs::read(&path).unwrap(), before);
    assert_eq!(f.records.count("project-a"), vec![("chats".to_string(), 1)]);
    // The running chat was not closed.
    assert_eq!(f.activity.activity("project-a").len(), 1);
}

#[gpui::test]
async fn test_a_chat_with_no_task_is_not_counted(cx: &mut TestAppContext) {
    let mut f = fixture(cx).await;
    assert_eq!(f.records.count("project-a"), vec![("chats".to_string(), 0)]);
    let orphan = f.record_in("orphan", "this is not a task {{").await;
    let tasked = f.world.record("with a task").await;

    // The index itself gives the orphan no task, so the sources skip it.
    f.world.cx.update(|_, cx| {
        let store = f.world.store.read(cx);
        let task_of = |id: &str| {
            let indexed = store.index().values().find(|i| i.entry.id() == id);
            indexed.expect("indexed").task_id.clone()
        };
        assert_eq!(task_of(&orphan.id), None);
        assert_eq!(task_of(&tasked.id).as_deref(), Some("t1"));
    });

    for project in ["project-a", "project-b"] {
        let counted = f.records.count(project)[0].1;
        assert_eq!(counted, usize::from(project == "project-a"), "{project}");
    }
    assert!(f.activity.activity("project-a").is_empty());
}
