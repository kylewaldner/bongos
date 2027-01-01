use super::*;
use bongos_authority::cache::{Cache, CacheConfig};
use bongos_authority::store::{RecordFile, RemoteConfig, RemoteStore, write_record_commit};
use bongos_inbox_model::format::{self, Item};
use bongos_inbox_model::remote::{ITEM_FILE, PROJECT, REMOTE_ID, note_file};
use bongos_project_repo::{
    AuthoritySettings, Fresh, Git, Identity, LedgerAppend, LocalAuthority, Location, ProjectHooks,
    ProjectRepo, RefSwap, StateApplyHooks, StateError, StateStore, Swapped, Versioned,
};
use chrono::{TimeZone as _, Utc};
use futures::executor::block_on;
use futures::future::pending;
use gpui::TestAppContext;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tempfile::TempDir;

struct NoWait;

impl RetryWaiter for NoWait {
    fn jitter(&self) -> f64 {
        0.0
    }

    fn wait(&self, _delay: Duration) -> Task<()> {
        Task::ready(())
    }
}

type Records = HashMap<RecordKey, Versioned>;
type Interleave = Box<dyn FnOnce(&mut Records) + Send>;

/// An in-memory shared state: each write gets a new version. `unreachable` fails that many
/// swaps; `before_swap` runs once, right before the next swap checks its versions, as another
/// machine's write landing between the read and the swap.
#[derive(Default)]
struct FakeState {
    records: Mutex<Records>,
    versions: AtomicU32,
    unreachable: AtomicU32,
    /// How many reads fail before they answer.
    read_failures: AtomicU32,
    before_swap: Mutex<Option<Interleave>>,
    swaps: AtomicU32,
}

impl FakeState {
    fn body(&self, key: &RecordKey) -> Option<RemoteItem> {
        let records = self.records.lock();
        Some(RemoteItem::parse(&records.get(key)?.body).unwrap())
    }

    fn put(&self, key: RecordKey, body: String) {
        let version = self.versions.fetch_add(1, Ordering::SeqCst).to_string();
        self.records.lock().insert(key, Versioned { version, body });
    }
}

impl SharedState for FakeState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        if self
            .read_failures
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Task::ready(Err(anyhow!("offline")));
        }
        let records = self.records.lock();
        let records = keys
            .iter()
            .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
            .collect();
        Task::ready(Ok(Fresh { records }))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        self.swaps.fetch_add(1, Ordering::SeqCst);
        if self
            .unreachable
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Task::ready(Err(StateError::RemoteUnreachable("offline".into())));
        }
        let interleave = self.before_swap.lock().take();
        let mut records = self.records.lock();
        if let Some(interleave) = interleave {
            interleave(&mut records);
        }
        let current = |key: &RecordKey| records.get(key).map(|record| record.version.clone());
        if writes
            .iter()
            .any(|write| current(&write.key) != write.expected)
        {
            return Task::ready(Err(StateError::Contention { attempts: 1 }));
        }
        let mut versions = Vec::new();
        for write in writes {
            let version = self.versions.fetch_add(1, Ordering::SeqCst).to_string();
            match write.body {
                Some(body) => {
                    records.insert(
                        write.key.clone(),
                        Versioned {
                            version: version.clone(),
                            body,
                        },
                    );
                    versions.push((write.key, Some(version)));
                }
                None => {
                    records.remove(&write.key);
                    versions.push((write.key, None));
                }
            }
        }
        Task::ready(Ok(Swapped { versions }))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }
}

/// One machine: its maildir and its project's state store, in a fresh temporary folder.
struct Machine {
    dir: TempDir,
    writer: Arc<StateWriter>,
    location: Location,
}

impl Machine {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        maildir::ensure_layout(&dir.path().join("inbox")).unwrap();
        let folder = dir.path().join("project");
        let state = folder.join("state");
        std::fs::create_dir_all(&state).unwrap();
        let location = Location {
            id: "project-1".to_string(),
            repository: folder.join("repository"),
            working_copies: folder.join("working-copies"),
            files: folder.join("files"),
            state,
            folder,
            remote: None,
            converted_from: None,
        };
        let writer = Arc::new(
            StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap(),
        );
        Machine {
            dir,
            writer,
            location,
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("inbox")
    }

    fn inbox(
        &self,
        name: &str,
        handoff: u64,
        state: &Arc<FakeState>,
        cx: &TestAppContext,
    ) -> RemoteInbox {
        self.inbox_with(name, handoff, state, cx, false)
    }

    /// An inbox with `github_lanes.enabled` on.
    fn lanes_inbox(
        &self,
        name: &str,
        handoff: u64,
        state: &Arc<FakeState>,
        cx: &TestAppContext,
    ) -> RemoteInbox {
        self.inbox_with(name, handoff, state, cx, true)
    }

    fn inbox_with(
        &self,
        name: &str,
        handoff: u64,
        state: &Arc<FakeState>,
        cx: &TestAppContext,
        publish_after_complete: bool,
    ) -> RemoteInbox {
        RemoteInbox::new(RemoteInboxConfig {
            publish_after_complete,
            root: self.root(),
            project: self.location.id.clone(),
            state: state.clone(),
            writer: self.writer.clone(),
            machine: EngineId::new(name).unwrap(),
            handoff,
            retry: RetryPolicy::default(),
            waiter: Arc::new(NoWait),
            executor: cx.executor(),
        })
    }

    /// Delivers an item with `target` and answers its id.
    fn add(&self, target: Option<&str>) -> String {
        self.add_for(&self.location.id, target)
    }

    /// Delivers an item of `project` with `target` and answers its id.
    fn add_for(&self, project: &str, target: Option<&str>) -> String {
        let mut item = item(target);
        item.extra.push((PROJECT.to_string(), project.to_string()));
        let path = maildir::deliver(&self.root(), &item).unwrap();
        path.file_name().unwrap().to_str().unwrap().to_string()
    }

    fn remote_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = maildir::scan(&self.root())
            .unwrap()
            .iter()
            .filter_map(|entry| {
                let item = format::parse(&std::fs::read(&entry.path).unwrap()).unwrap();
                item.extra
                    .into_iter()
                    .find(|(key, _)| key == REMOTE_ID)
                    .map(|(_, id)| id)
            })
            .collect();
        ids.sort();
        ids
    }
}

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

fn inbox_key(id: &str) -> RecordKey {
    RecordKey::Inbox(id.to_string())
}

#[gpui::test]
async fn an_empty_maildir_publishes_nothing_and_marks_completion(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let inbox = machine.inbox("pc-a", 1, &state, cx);

    let published = inbox.publish().await.unwrap();
    assert_eq!(
        published,
        Published {
            complete: true,
            ..Published::default()
        }
    );
    assert!(inbox.marker().unwrap().complete);
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);

    machine.add(None);
    let again = inbox.publish().await.unwrap();
    assert!(again.published.is_empty() && again.complete);
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);
}

#[gpui::test]
async fn another_projects_item_is_not_published(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let own = machine.add(None);
    let other = machine.add_for("project-2", None);
    let inbox = machine.inbox("pc-a", 1, &state, cx);

    let published = inbox.publish().await.unwrap();
    assert_eq!(published.published, [own.as_str()]);
    assert!(published.complete);
    assert!(state.body(&inbox_key(&other)).is_none());
    assert!(!inbox.marker().unwrap().items.contains(&other));
}

#[gpui::test]
async fn a_failed_publish_stays_local_and_unmarked_until_the_next_try(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let id = machine.add(Some("task:t1"));
    let inbox = machine.inbox("pc-a", 1, &state, cx);
    state.unreachable.store(1, Ordering::SeqCst);

    let first = inbox.publish().await.unwrap();
    assert_eq!(first.failed, [id.as_str()]);
    assert!(!first.complete);
    let marker = inbox.marker().unwrap();
    assert!(marker.items.is_empty() && !marker.complete);
    assert_eq!(state.body(&inbox_key(&id)), None);
    assert_eq!(
        remote::local_items(&machine.root(), &machine.location.id)
            .unwrap()
            .len(),
        1
    );

    let second = inbox.publish().await.unwrap();
    assert_eq!(second.published, [id.as_str()]);
    assert!(second.complete);
    assert_eq!(state.body(&inbox_key(&id)).unwrap().origin, "pc-a");
    assert!(inbox.marker().unwrap().items.contains(&id));
}

#[gpui::test]
async fn a_crash_between_the_write_and_the_mark_marks_without_a_duplicate(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let id = machine.add(None);
    let text = format::render(&item(None));
    // The earlier run wrote the record, then stopped before its mark.
    state.put(inbox_key(&id), RemoteItem::new("pc-a", &text).render());
    let before = state.records.lock()[&inbox_key(&id)].clone();
    let inbox = machine.inbox("pc-a", 1, &state, cx);

    let published = inbox.publish().await.unwrap();
    assert_eq!(published.published, [id.as_str()]);
    assert!(published.complete);
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);
    assert_eq!(state.records.lock()[&inbox_key(&id)], before);
    assert!(!state.body(&inbox_key(&id)).unwrap().has_note("pc-a"));
    assert!(inbox.marker().unwrap().items.contains(&id));
}

#[gpui::test]
async fn a_marker_of_an_older_handoff_is_checked_again(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let old = machine.inbox("pc-a", 1, &state, cx);
    old.publish().await.unwrap();
    assert!(old.marker().unwrap().complete);
    let id = machine.add(None);

    let new = machine.inbox("pc-a", 2, &state, cx);
    assert!(!new.marker().unwrap().complete);
    let published = new.publish().await.unwrap();
    assert_eq!(published.published, [id.as_str()]);
    let marker = new.marker().unwrap();
    assert_eq!(marker.handoff, 2);
    assert!(marker.complete);
    assert!(state.body(&inbox_key(&id)).is_some());
}

#[gpui::test]
async fn two_machines_publishing_one_id_make_one_record_and_a_note(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let a = Machine::new();
    let b = Machine::new();
    let id = a.add(None);
    // The same item reached both machines under one name.
    std::fs::copy(
        a.root().join("new").join(&id),
        b.root().join("new").join(&id),
    )
    .unwrap();
    let a_inbox = a.inbox("pc-a", 1, &state, cx);
    let b_inbox = b.inbox("pc-b", 1, &state, cx);
    // pc-b reads the id absent, then pc-a's publish lands before pc-b's swap.
    let a_state = state.clone();
    let a_text = format::render(&item(None));
    let key = inbox_key(&id);
    *state.before_swap.lock() = Some(Box::new(move |records: &mut Records| {
        let version = a_state.versions.fetch_add(1, Ordering::SeqCst).to_string();
        records.insert(
            key,
            Versioned {
                version,
                body: RemoteItem::new("pc-a", &a_text).render(),
            },
        );
    }));

    let b_published = b_inbox.publish().await.unwrap();
    assert_eq!(b_published.published, [id.as_str()]);
    assert_eq!(state.swaps.load(Ordering::SeqCst), 2);
    let a_published = a_inbox.publish().await.unwrap();
    assert_eq!(a_published.published, [id.as_str()]);

    let record = state.body(&inbox_key(&id)).unwrap();
    assert_eq!(record.origin, "pc-a");
    assert!(record.files.contains_key(&note_file("pc-b")));
    assert_eq!(record.files.len(), 2);
    assert_eq!(state.records.lock().len(), 1);
}

#[gpui::test]
async fn machine_only_items_stay_local_and_are_never_published(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let path_item = machine.add(Some("/home/me/plan.md"));
    let process_item = machine.add(Some("pid:4242"));
    let inbox = machine.inbox("pc-a", 1, &state, cx);

    let local = remote::local_items(&machine.root(), &machine.location.id).unwrap();
    assert!(local.iter().all(|item| item.machine_only));
    let published = inbox.publish().await.unwrap();
    assert!(published.published.is_empty() && published.complete);
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);
    assert!(state.records.lock().is_empty());
    let marker = inbox.marker().unwrap();
    assert!(!marker.items.contains(&path_item) && !marker.items.contains(&process_item));
}

#[gpui::test]
async fn remote_items_are_delivered_once_and_never_published_back(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let own = machine.add(None);
    let text = format::render(&item(None));
    state.put(inbox_key("r-1"), RemoteItem::new("pc-b", &text).render());
    state.put(inbox_key(&own), RemoteItem::new("pc-b", &text).render());
    state.put(inbox_key("mine"), RemoteItem::new("pc-a", &text).render());
    let keys = [inbox_key("r-1"), inbox_key(&own), inbox_key("mine")];
    let inbox = machine.inbox("pc-a", 1, &state, cx);

    assert_eq!(inbox.deliver(&keys).await.unwrap().len(), 1);
    assert_eq!(machine.remote_ids(), ["r-1"]);
    assert!(inbox.deliver(&keys).await.unwrap().is_empty());

    // After a restart the maildir alone says what was delivered, even once archived.
    let entry = maildir::scan(&machine.root())
        .unwrap()
        .into_iter()
        .find(|entry| entry.unique != own)
        .unwrap();
    maildir::archive(&machine.root(), &entry).unwrap();
    let restarted = machine.inbox("pc-a", 1, &state, cx);
    assert!(restarted.deliver(&keys).await.unwrap().is_empty());

    let published = restarted.publish().await.unwrap();
    assert_eq!(published.published, [own]);
    assert_eq!(state.body(&inbox_key("r-1")).unwrap().files.len(), 1);
}

fn seed_meta(git: &Git, seed: &Path, url: &str) {
    let commit = block_on(write_record_commit(
        git,
        seed,
        &Identity::default(),
        &RecordFile::new(1, "meta"),
        &[],
        "seed meta",
    ))
    .unwrap();
    let swap = RefSwap {
        reference: RecordKey::Meta.ref_name(),
        new: Some(commit),
        expected: None,
    };
    block_on(git.push_cas(seed, url, &[swap], pending())).unwrap();
}

#[gpui::test]
async fn a_cache_refresh_publishes_on_its_first_success_only(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let id = machine.add(None);
    let git = Git::locate().expect("git is installed").isolated();
    let remote = machine.dir.path().join("remote.git");
    let url = remote.to_string_lossy().to_string();
    let mut directories = Vec::new();
    for name in ["seed", "engine"] {
        let directory = machine.dir.path().join(name);
        std::fs::create_dir(&directory).unwrap();
        block_on(git.init_repo(&directory, "main")).unwrap();
        directories.push(directory);
    }
    let store = RemoteStore::new(
        RemoteConfig {
            git: git.clone(),
            directory: directories[1].clone(),
            remote: url.clone(),
            engine: EngineId::new("pc-a").unwrap(),
            handoff: 1,
            retry: RetryPolicy::default(),
        },
        Arc::new(NoWait),
        cx.executor(),
    );
    let inbox = Arc::new(machine.inbox("pc-a", 1, &state, cx));
    let settings = AuthoritySettings {
        enabled: true,
        retry_default: RetryPolicy::default(),
        fresh_seconds: 10,
        refresh_interval_seconds: 60,
        max_writes_per_minute: 6,
    };
    let config = CacheConfig::new(
        "project-1",
        store,
        machine.writer.clone(),
        &settings,
        Arc::new(ProjectHooks::new()),
        cx.executor(),
    )
    .with_exporters(Vec::new())
    .with_added_hook(inbox.clone());
    let cache = Cache::open(config).unwrap();

    // The remote does not exist yet: the refresh fails and runs no hook.
    assert!(cache.refresh().await.is_err());
    inbox.settled().await;
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);
    assert!(!inbox.marker().unwrap().complete);

    std::fs::create_dir(&remote).unwrap();
    block_on(git.run(&remote, &["init", "--bare", "-q", "."])).unwrap();
    seed_meta(&git, &directories[0], &url);
    cache.refresh().await.unwrap();
    inbox.settled().await;
    assert_eq!(state.swaps.load(Ordering::SeqCst), 1);
    assert_eq!(state.body(&inbox_key(&id)).unwrap().origin, "pc-a");
    assert!(inbox.marker().unwrap().complete);

    machine.add(None);
    cache.refresh().await.unwrap();
    inbox.settled().await;
    assert_eq!(state.swaps.load(Ordering::SeqCst), 1);
    assert_eq!(state.records.lock().len(), 1);
}

fn report(changed: &[RecordKey]) -> RefreshReport {
    RefreshReport {
        changed: changed.to_vec(),
        at: Some(1),
    }
}

#[gpui::test]
async fn a_failed_read_of_a_remote_item_is_tried_again_at_the_next_refresh(
    cx: &mut TestAppContext,
) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let text = format::render(&item(None));
    state.put(inbox_key("r-1"), RemoteItem::new("pc-b", &text).render());
    state.read_failures.store(1, Ordering::SeqCst);
    let inbox = machine.inbox("pc-a", 1, &state, cx);

    inbox.after_refresh("project-1", &report(&[inbox_key("r-1")]));
    inbox.settled().await;
    assert!(machine.remote_ids().is_empty());
    assert_eq!(inbox.undelivered(), [inbox_key("r-1")]);

    // The next refresh changed nothing, yet the item is delivered and no longer waits.
    inbox.after_refresh("project-1", &report(&[]));
    inbox.settled().await;
    assert_eq!(machine.remote_ids(), ["r-1"]);
    assert!(inbox.undelivered().is_empty());

    inbox.after_refresh("project-1", &report(&[]));
    inbox.settled().await;
    assert_eq!(machine.remote_ids(), ["r-1"]);
}

#[gpui::test]
async fn a_failed_write_of_a_remote_item_is_tried_again_at_the_next_refresh(
    cx: &mut TestAppContext,
) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let text = format::render(&item(None));
    // An item with no maildir text cannot be written; it stays undelivered, the other arrives.
    state.put(inbox_key("r-1"), RemoteItem::new("pc-b", &text).render());
    state.put(inbox_key("r-2"), RemoteItem::new("pc-b", &text).render());
    let inbox = machine.inbox("pc-a", 1, &state, cx);
    let new_dir = machine.root().join("new");
    std::fs::remove_dir_all(&new_dir).unwrap();
    std::fs::write(&new_dir, b"in the way").unwrap();

    inbox.after_refresh("project-1", &report(&[inbox_key("r-1"), inbox_key("r-2")]));
    inbox.settled().await;
    let mut waiting = inbox.undelivered();
    waiting.sort_by_key(|key| key.ref_name());
    assert_eq!(waiting, [inbox_key("r-1"), inbox_key("r-2")]);

    std::fs::remove_file(&new_dir).unwrap();
    inbox.after_refresh("project-1", &report(&[]));
    inbox.settled().await;
    assert_eq!(machine.remote_ids(), ["r-1", "r-2"]);
    assert!(inbox.undelivered().is_empty());
}

#[gpui::test]
async fn the_inbox_exporter_keeps_the_fetched_records_and_replaces_them(_cx: &mut TestAppContext) {
    use crate::exporter::InboxExporter;
    use bongos_project_repo::StateExporter as _;
    let machine = Machine::new();
    let path = |name: &str| {
        util::rel_path::RelPath::unix(&format!("inbox/{name}.toml"))
            .unwrap()
            .to_rel_path_buf()
    };
    let files = vec![
        (path("a"), "one".to_string()),
        (path("b"), "two".to_string()),
    ];
    machine
        .writer
        .transact(|tx| InboxExporter.import(tx, &files))
        .unwrap();
    let mut exported = machine
        .writer
        .read(|read| InboxExporter.export(read))
        .unwrap();
    exported.sort();
    assert_eq!(exported, files);

    let rest = vec![(path("b"), "three".to_string())];
    machine
        .writer
        .transact(|tx| InboxExporter.import(tx, &rest))
        .unwrap();
    let exported = machine
        .writer
        .read(|read| InboxExporter.export(read))
        .unwrap();
    assert_eq!(exported, rest);

    let stray = vec![(
        util::rel_path::RelPath::unix("queues/a.toml")
            .unwrap()
            .to_rel_path_buf(),
        String::new(),
    )];
    assert!(
        machine
            .writer
            .transact(|tx| InboxExporter.import(tx, &stray))
            .is_err()
    );
}

#[gpui::test]
async fn dropping_the_authority_of_a_project_closes_its_remote_inbox(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let hooks = Arc::new(ProjectHooks::new());
    let inboxes = init(machine.root(), &hooks);
    let git = Git::locate().expect("git is installed").isolated();
    let repo = ProjectRepo::new(machine.location.clone(), git);
    repo.use_hooks(hooks);
    let id = machine.location.id.clone();

    // An authority is open and its inbox runs.
    repo.use_authority(Arc::new(LocalAuthority::new(
        EngineId::new("pc-a").unwrap(),
        Default::default(),
    )));
    inboxes
        .inboxes
        .lock()
        .insert(id.clone(), Arc::new(machine.inbox("pc-a", 1, &state, cx)));
    assert!(inboxes.is_open(&id));

    // Opening the next system lets the first go, and the inbox with it.
    repo.use_authority(Arc::new(LocalAuthority::new(
        EngineId::new("pc-b").unwrap(),
        Default::default(),
    )));
    assert!(!inboxes.is_open(&id));
}

#[gpui::test]
async fn with_lanes_on_an_item_made_after_completion_is_published_at_the_next_refresh(
    cx: &mut TestAppContext,
) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let first = machine.add(None);
    let inbox = machine.lanes_inbox("pc-a", 1, &state, cx);

    let published = inbox.publish().await.unwrap();
    assert_eq!(published.published, [first.as_str()]);
    assert!(published.complete);

    let later = machine.add(None);
    let published = inbox.publish().await.unwrap();
    assert_eq!(published.published, [later.as_str()]);
    assert!(published.complete);
    assert_eq!(state.body(&inbox_key(&later)).unwrap().origin, "pc-a");
    let marker = inbox.marker().unwrap();
    assert!(marker.complete && marker.items.contains(&first) && marker.items.contains(&later));
}

#[gpui::test]
async fn with_lanes_on_a_published_item_is_not_written_twice(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    machine.add(None);
    let inbox = machine.lanes_inbox("pc-a", 1, &state, cx);
    inbox.publish().await.unwrap();
    let swaps = state.swaps.load(Ordering::SeqCst);
    let records = state.records.lock().clone();

    let again = inbox.publish().await.unwrap();
    assert!(again.published.is_empty() && again.failed.is_empty() && again.complete);
    assert_eq!(state.swaps.load(Ordering::SeqCst), swaps);
    assert_eq!(*state.records.lock(), records);
}

#[gpui::test]
async fn with_lanes_on_nothing_is_written_for_an_empty_inbox(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let inbox = machine.lanes_inbox("pc-a", 1, &state, cx);

    for _ in 0..2 {
        let published = inbox.publish().await.unwrap();
        assert!(published.published.is_empty() && published.complete);
    }
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);
    assert!(state.records.lock().is_empty());
    assert!(inbox.marker().unwrap().items.is_empty());
}

#[gpui::test]
async fn with_lanes_off_publishing_stops_at_completion(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let first = machine.add(None);
    let inbox = machine.inbox("pc-a", 1, &state, cx);
    assert_eq!(inbox.publish().await.unwrap().published, [first.as_str()]);

    let later = machine.add(None);
    let again = inbox.publish().await.unwrap();
    assert!(again.published.is_empty() && again.complete);
    assert!(state.body(&inbox_key(&later)).is_none());
    assert!(!inbox.marker().unwrap().items.contains(&later));
}

#[gpui::test]
async fn with_lanes_on_machine_only_and_delivered_items_stay_out(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let inbox = machine.lanes_inbox("pc-a", 1, &state, cx);
    inbox.publish().await.unwrap();

    let path_item = machine.add(Some("/home/me/plan.md"));
    let text = format::render(&item(None));
    state.put(inbox_key("r-1"), RemoteItem::new("pc-b", &text).render());
    let keys = [inbox_key("r-1")];
    assert_eq!(inbox.deliver(&keys).await.unwrap().len(), 1);
    assert!(inbox.deliver(&keys).await.unwrap().is_empty());

    let published = inbox.publish().await.unwrap();
    assert!(published.published.is_empty() && published.complete);
    assert!(state.body(&inbox_key(&path_item)).is_none());
    assert_eq!(state.body(&inbox_key("r-1")).unwrap().files.len(), 1);
    assert_eq!(machine.remote_ids(), ["r-1"]);
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);
}

#[gpui::test]
async fn with_lanes_on_a_failed_swap_is_published_at_the_next_refresh(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let inbox = machine.lanes_inbox("pc-a", 1, &state, cx);
    inbox.publish().await.unwrap();
    let later = machine.add(None);
    state.unreachable.store(u32::MAX, Ordering::SeqCst);

    let failed = inbox.publish().await.unwrap();
    assert_eq!(failed.failed, [later.as_str()]);
    assert!(inbox.marker().unwrap().complete);
    assert!(!inbox.marker().unwrap().items.contains(&later));
    assert!(state.body(&inbox_key(&later)).is_none());

    state.unreachable.store(0, Ordering::SeqCst);
    let next = inbox.publish().await.unwrap();
    assert_eq!(next.published, [later.as_str()]);
    assert!(inbox.marker().unwrap().items.contains(&later));
}

#[gpui::test]
async fn with_lanes_on_a_record_written_before_the_mark_is_only_marked(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let inbox = machine.lanes_inbox("pc-a", 1, &state, cx);
    inbox.publish().await.unwrap();
    let id = machine.add(None);
    let text = format::render(&item(None));
    state.put(inbox_key(&id), RemoteItem::new("pc-a", &text).render());
    let before = state.records.lock()[&inbox_key(&id)].clone();

    let published = inbox.publish().await.unwrap();
    assert_eq!(published.published, [id.as_str()]);
    assert_eq!(state.swaps.load(Ordering::SeqCst), 0);
    assert_eq!(state.records.lock()[&inbox_key(&id)], before);
    assert!(inbox.marker().unwrap().items.contains(&id));
}

#[gpui::test]
async fn the_marker_set_only_grows(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let inbox = machine.lanes_inbox("pc-a", 1, &state, cx);
    let retained = PublishMarker {
        handoff: 1,
        items: ["gone-1".to_string(), "gone-2".to_string()].into(),
        complete: true,
    };
    write_marker(&inbox.config, &retained).unwrap();
    let id = machine.add(None);

    inbox.publish().await.unwrap();
    let first = inbox.marker().unwrap();
    assert!(first.items.is_superset(&retained.items));
    assert!(first.items.contains(&id));
    assert_eq!(first.items.len(), 3);

    // A second item whose swap fails stays out of the set, and the set keeps what it had.
    let later = machine.add(None);
    state.unreachable.store(u32::MAX, Ordering::SeqCst);
    let failed = inbox.publish().await.unwrap();
    assert_eq!(failed.failed, [later.as_str()]);
    let second = inbox.marker().unwrap();
    assert!(second.items.is_superset(&first.items));
    assert!(!second.items.contains(&later));

    // Once the swap works the set gains the item and still holds everything before it.
    state.unreachable.store(0, Ordering::SeqCst);
    inbox.publish().await.unwrap();
    let third = inbox.marker().unwrap();
    assert!(third.items.is_superset(&second.items));
    assert!(third.items.contains(&later));
    assert_eq!(third.items.len(), 4);
}

#[gpui::test]
async fn with_lanes_on_a_losing_absent_lease_adds_only_a_note(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let a = Machine::new();
    let b = Machine::new();
    let b_inbox = b.lanes_inbox("pc-b", 1, &state, cx);
    b_inbox.publish().await.unwrap();
    let id = a.add(None);
    std::fs::copy(
        a.root().join("new").join(&id),
        b.root().join("new").join(&id),
    )
    .unwrap();
    // pc-b reads the id absent, then pc-a's record lands before pc-b's swap, so pc-b's first
    // swap loses the absent lease.
    let a_state = state.clone();
    let a_text = format::render(&item(None));
    let key = inbox_key(&id);
    *state.before_swap.lock() = Some(Box::new(move |records: &mut Records| {
        let version = a_state.versions.fetch_add(1, Ordering::SeqCst).to_string();
        records.insert(
            key,
            Versioned {
                version,
                body: RemoteItem::new("pc-a", &a_text).render(),
            },
        );
    }));
    let swaps_before = state.swaps.load(Ordering::SeqCst);

    let b_published = b_inbox.publish().await.unwrap();
    assert_eq!(b_published.published, [id.as_str()]);
    // The lost swap and the retry.
    assert_eq!(state.swaps.load(Ordering::SeqCst) - swaps_before, 2);
    assert_eq!(state.records.lock().len(), 1);
    let after = state.body(&inbox_key(&id)).unwrap();
    // The loser never overwrites the winner's item, and adds only its own note.
    assert_eq!(after.origin, "pc-a");
    assert_eq!(after.files.len(), 2);
    assert!(after.files.contains_key(&note_file("pc-b")) && after.files.contains_key(ITEM_FILE));
    assert!(b_inbox.marker().unwrap().items.contains(&id));
}

#[gpui::test]
async fn two_apps_do_not_share_their_remote_inboxes(cx: &mut TestAppContext) {
    let state = Arc::new(FakeState::default());
    let machine = Machine::new();
    let other = Machine::new();
    let hooks_a = Arc::new(ProjectHooks::new());
    let hooks_b = Arc::new(ProjectHooks::new());
    let a = init(machine.root(), &hooks_a);
    let b = init(other.root(), &hooks_b);
    assert_ne!(*a.root.lock(), *b.root.lock());

    let git = Git::locate().expect("git is installed").isolated();
    let repo = ProjectRepo::new(machine.location.clone(), git);
    repo.use_hooks(hooks_a);
    let id = machine.location.id.clone();
    repo.use_authority(Arc::new(LocalAuthority::new(
        EngineId::new("pc-a").unwrap(),
        Default::default(),
    )));
    a.inboxes
        .lock()
        .insert(id.clone(), Arc::new(machine.inbox("pc-a", 1, &state, cx)));
    b.inboxes
        .lock()
        .insert(id.clone(), Arc::new(other.inbox("pc-a", 1, &state, cx)));
    assert!(a.is_open(&id) && b.is_open(&id));

    // Dropping the authority in the first app closes only its inbox.
    repo.use_authority(Arc::new(LocalAuthority::new(
        EngineId::new("pc-b").unwrap(),
        Default::default(),
    )));
    assert!(!a.is_open(&id));
    assert!(b.is_open(&id));

    // Closing in the second leaves the first alone.
    a.inboxes
        .lock()
        .insert(id.clone(), Arc::new(machine.inbox("pc-a", 1, &state, cx)));
    b.close(&id);
    assert!(a.is_open(&id));
    assert!(!b.is_open(&id));
}

#[gpui::test]
async fn installing_twice_in_one_app_registers_the_hooks_once(cx: &mut TestAppContext) {
    let machine = Machine::new();
    let hooks = Arc::new(ProjectHooks::new());
    cx.update(|cx| {
        install(machine.root(), &hooks, cx);
        let first = RemoteInboxes::global(cx).expect("installed");
        install(PathBuf::from("second"), &hooks, cx);
        let second = RemoteInboxes::global(cx).expect("installed");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(*first.root.lock(), Some(PathBuf::from("second")));
    });
    assert_eq!(hooks.after_refresh.len(), 1);
    assert_eq!(hooks.authority_dropped.len(), 1);
}
