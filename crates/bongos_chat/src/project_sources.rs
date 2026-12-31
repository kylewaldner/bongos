//! What chats tell a project repository when a project is removed: the running chat agents of
//! the project (an activity source the remove waits on, which also holds back new chat starts)
//! and the chats the project has (a machine record source that counts them and closes their
//! buffers). Everything is in memory: the records live in the task directories, which belong to
//! the project's kept files.
//!
//! The sources are read from any thread, the runtime only on the main one, so a mirror of the
//! project's chats is kept up to date on the main thread and the sources read the mirror.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use bongos_project_repo::{ActivitySource, MachineRecordSource, project_hooks};
use bongos_work::WorkStore;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, Entity, WeakEntity};

use crate::{ChatRuntime, ChatRuntimeEvent, ChatStoreEvent};

/// The name of both sources.
pub const SOURCE_NAME: &str = "chats";

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The projects a remove holds new chat agents back in.
#[derive(Clone, Default)]
pub struct ProjectHolds(Arc<Mutex<BTreeMap<String, usize>>>);

impl ProjectHolds {
    pub fn is_empty(&self) -> bool {
        locked(&self.0).is_empty()
    }

    pub fn is_held(&self, project_id: &str) -> bool {
        locked(&self.0).contains_key(project_id)
    }

    fn hold(&self, project_id: &str) {
        *locked(&self.0).entry(project_id.to_string()).or_default() += 1;
    }

    fn release(&self, project_id: &str) {
        let mut holds = locked(&self.0);
        if let Some(count) = holds.get_mut(project_id) {
            *count -= 1;
            if *count == 0 {
                holds.remove(project_id);
            }
        }
    }
}

/// The id of the open project repository the task `task_id` belongs to.
pub(crate) fn project_of_task(task_id: &str, cx: &App) -> Option<String> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let task = tree.task_by_id(task_id)?;
    bongos_work::project_repo_of(task, cx).map(|repo| repo.location().id.clone())
}

/// Which project a task belongs to.
pub(crate) type Resolver = Arc<dyn Fn(&str, &App) -> Option<String>>;

/// A chat of a project, as the sources see it.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    chat_id: String,
    label: String,
    project_id: String,
    running: bool,
}

/// The indexed chats that have a task in a project, and whether each is running.
fn rows(runtime: &Entity<ChatRuntime>, resolver: &Resolver, cx: &App) -> Vec<Row> {
    let runtime = runtime.read(cx);
    runtime
        .store()
        .read(cx)
        .index()
        .values()
        .filter_map(|indexed| {
            let project_id = resolver(indexed.task_id.as_deref()?, cx)?;
            let chat_id = indexed.entry.id();
            let label = indexed
                .entry
                .record()
                .map(|record| record.name.clone())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| chat_id.clone());
            let live = runtime.live_ids().any(|id| id == chat_id.as_str())
                && !runtime.state(&chat_id).is_final();
            let running = live || runtime.is_launching(&chat_id);
            Some(Row {
                chat_id,
                label,
                project_id,
                running,
            })
        })
        .collect()
}

type Mirror = Arc<Mutex<Vec<Row>>>;

/// One line per running chat agent of the project.
struct ChatActivity {
    mirror: Mirror,
    holds: ProjectHolds,
}

impl ActivitySource for ChatActivity {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn activity(&self, project_id: &str) -> Vec<String> {
        locked(&self.mirror)
            .iter()
            .filter(|row| row.running && row.project_id == project_id)
            .map(|row| format!("chat {} running", row.label))
            .collect()
    }

    fn hold_new_work(&self, project_id: &str) {
        self.holds.hold(project_id);
    }

    fn release_new_work(&self, project_id: &str) {
        self.holds.release(project_id);
    }
}

/// The chats of the project; forgetting them closes their buffers and writes nothing.
struct ChatRecords {
    mirror: Mirror,
    forget: mpsc::UnboundedSender<String>,
}

impl MachineRecordSource for ChatRecords {
    fn name(&self) -> &str {
        SOURCE_NAME
    }

    fn count(&self, project_id: &str) -> Vec<(String, usize)> {
        let chats = locked(&self.mirror)
            .iter()
            .filter(|row| row.project_id == project_id)
            .count();
        vec![("chats".to_string(), chats)]
    }

    /// The records live in the task directories, which are kept files of the project.
    fn paths(&self, _project_id: &str) -> Vec<PathBuf> {
        Vec::new()
    }

    /// Queues the close on the main thread, where the runtime lives.
    fn forget(&self, project_id: &str) -> Result<()> {
        self.forget
            .unbounded_send(project_id.to_string())
            .map_err(|_| anyhow::anyhow!("chats are shutting down"))
    }
}

/// Drops the open buffers of the chats of `project_id`. The chats themselves stay as they are:
/// nothing is killed and no record is written.
fn close_project_chats(
    runtime: &WeakEntity<ChatRuntime>,
    resolver: &Resolver,
    project_id: &str,
    cx: &mut App,
) {
    let Some(runtime) = runtime.upgrade() else {
        return;
    };
    for row in rows(&runtime, resolver, cx)
        .into_iter()
        .filter(|row| row.project_id == project_id)
    {
        crate::buffer::drop_chat_buffer(&row.chat_id, cx);
    }
}

/// Makes the two sources of `runtime`, kept up to date while the runtime lives.
fn build(
    runtime: &Entity<ChatRuntime>,
    resolver: Resolver,
    cx: &mut App,
) -> (Arc<dyn ActivitySource>, Arc<dyn MachineRecordSource>) {
    let mirror: Mirror = Arc::default();
    let refresh = {
        let (mirror, resolver, runtime) = (mirror.clone(), resolver.clone(), runtime.downgrade());
        move |cx: &mut App| {
            if let Some(runtime) = runtime.upgrade() {
                *locked(&mirror) = rows(&runtime, &resolver, cx);
            }
        }
    };
    refresh(cx);
    let store = runtime.read(cx).store().clone();
    let work = store.read(cx).work().clone();
    {
        let refresh = refresh.clone();
        cx.observe(runtime, move |_, cx| refresh(cx)).detach();
    }
    {
        let refresh = refresh.clone();
        cx.subscribe(runtime, move |_, _: &ChatRuntimeEvent, cx| refresh(cx))
            .detach();
    }
    {
        let refresh = refresh.clone();
        cx.subscribe(&store, move |_, _: &ChatStoreEvent, cx| refresh(cx))
            .detach();
    }
    cx.observe(&work, move |_, cx| refresh(cx)).detach();

    let (forget, mut queue) = mpsc::unbounded::<String>();
    let weak = runtime.downgrade();
    cx.spawn(async move |cx| {
        while let Some(project_id) = queue.next().await {
            cx.update(|cx| close_project_chats(&weak, &resolver, &project_id, cx));
        }
    })
    .detach();

    let holds = runtime.read(cx).holds();
    (
        Arc::new(ChatActivity {
            mirror: mirror.clone(),
            holds,
        }),
        Arc::new(ChatRecords { mirror, forget }),
    )
}

/// Registers the sources of `runtime` in the project hooks the engine installed. Nothing is
/// registered when none were installed (a process that never started the engine).
pub(crate) fn init(runtime: &Entity<ChatRuntime>, cx: &mut App) {
    let (activity, records) = build(
        runtime,
        Arc::new(|task_id, cx| project_of_task(task_id, cx)),
        cx,
    );
    let Some(hooks) = project_hooks(cx) else {
        return;
    };
    hooks.activity_sources.push(activity);
    hooks.machine_record_sources.push(records);
}

#[cfg(all(test, unix))]
pub(crate) fn build_for_test(
    runtime: &Entity<ChatRuntime>,
    resolver: Resolver,
    cx: &mut App,
) -> (Arc<dyn ActivitySource>, Arc<dyn MachineRecordSource>) {
    build(runtime, resolver, cx)
}
