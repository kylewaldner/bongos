//! Tests of the snapshots the review store writes into a task's directory, with a real work store
//! on a temporary work root, the fake GitHub and real git standing in for GitHub.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_review_model::snapshot::{
    NOTES_FILE, PR_SNAPSHOT_FILE, THREADS_SNAPSHOT_FILE, artifact_dir,
};
use bongos_work::WorkStore;
use bongos_work_model::{Visibility, read_artifacts, session_context};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{Entity, TestAppContext};

use crate::objects_fixture::{Fixture, pr};
use crate::snapshots::{SnapshotWriter, atomic_writer};
use crate::store::ReviewStoreEvent;
use crate::store_fixture::work::{seed, wait_for_status, work_store, write};
use crate::store_fixture::{Setup, TASK, fresh, pull_request, refresh, simple_pr, thread};

const NOTE_TEXT: &str = "PRIVATE: the rounding is wrong, ask alice before posting.";

/// A review store following a work store whose review leaf `l1` defaults to shared artifacts.
struct Harness {
    setup: Setup,
    _root: tempfile::TempDir,
    task_dir: PathBuf,
    head: String,
    _work: Entity<WorkStore>,
    written: mpsc::UnboundedReceiver<Option<String>>,
}

impl Harness {
    async fn new(cx: &mut TestAppContext) -> Self {
        let fixture = Fixture::new();
        let head = simple_pr(&fixture);
        let setup = Setup::new(fixture, cx);
        setup.fake.set_pr(pull_request(&head, "main"));
        let root_dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(root_dir.path())
            .unwrap()
            .join("bongos");
        let leaf = seed(&root);
        write(
            &leaf,
            &format!(
                "schema = 1\nid = \"{TASK}\"\ngoal = \"Review the rounding\"\nkind = \"review\"\n\
                 status = \"open\"\ncreated = 2020-01-01T10:00:00Z\n\
                 default_visibility = \"shared\"\n"
            ),
        );
        let task_dir = leaf.parent().unwrap().to_path_buf();
        let work = work_store(&root, cx);
        wait_for_status(&work, bongos_work_model::Status::Open, cx).await;

        let (sender, written) = mpsc::unbounded();
        cx.update(|cx| {
            setup
                .store
                .update(cx, |store, cx| store.observe_work_store(&work, cx));
            cx.subscribe(&setup.store, move |_, event: &ReviewStoreEvent, _| {
                if let ReviewStoreEvent::SnapshotsWritten {
                    task_id,
                    key,
                    error,
                } = event
                {
                    assert_eq!((task_id.as_str(), key), (TASK, &pr()));
                    sender.unbounded_send(error.clone()).unwrap();
                }
            })
            .detach();
        });
        Self {
            setup,
            _root: root_dir,
            task_dir,
            head,
            _work: work,
            written,
        }
    }

    fn review_dir(&self) -> PathBuf {
        self.task_dir.join(artifact_dir(&pr()))
    }

    fn read(&self, name: &str) -> String {
        std::fs::read_to_string(self.review_dir().join(name)).unwrap()
    }

    fn manifest_path(&self) -> PathBuf {
        self.task_dir.join("artifacts.toml")
    }

    /// Refreshes the session and waits until its snapshots were written; returns the write's
    /// error.
    async fn refresh(&mut self, cx: &mut TestAppContext) -> Option<String> {
        let session = self.setup.session(cx);
        fresh(refresh(&session, cx).await);
        self.written.next().await.unwrap()
    }

    fn set_writer(&self, writer: SnapshotWriter, cx: &mut TestAppContext) {
        self.setup
            .store
            .update(cx, |store, _| store.set_snapshot_writer(writer));
    }
}

/// Every file under `dir`, recursively, with its text.
fn texts_under(dir: &Path) -> Vec<(PathBuf, String)> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(text) = std::fs::read_to_string(&path) {
                found.push((path, text));
            }
        }
    }
    found
}

#[gpui::test]
async fn a_refresh_writes_pr_md_and_threads_md_beside_the_notes(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;

    assert_eq!(harness.refresh(cx).await, None);

    let pr_md = harness.read(PR_SNAPSHOT_FILE);
    assert!(
        pr_md.starts_with("# acme/widgets#2: Round invoices half-up\n"),
        "{pr_md}"
    );
    assert!(pr_md.contains("- a.txt (+1 -0, added)\n"), "{pr_md}");
    assert!(harness.read(THREADS_SNAPSHOT_FILE).contains("> first\n"));

    // The next refresh rewrites both with what GitHub says now.
    harness
        .setup
        .fake
        .set_threads(pr(), vec![thread("first"), thread("second")]);
    assert_eq!(harness.refresh(cx).await, None);
    let threads_md = harness.read(THREADS_SNAPSHOT_FILE);
    assert!(threads_md.contains("> second\n"), "{threads_md}");
    let leftovers: Vec<_> = std::fs::read_dir(harness.review_dir())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}

#[gpui::test]
async fn descriptions_are_written_once_and_visibility_never(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;

    assert_eq!(harness.refresh(cx).await, None);

    let written = std::fs::read_to_string(harness.manifest_path()).unwrap();
    assert!(!written.contains("visibility"), "{written}");
    let manifest = read_artifacts(&harness.manifest_path()).unwrap();
    let described: Vec<(&str, &str, Option<Visibility>)> = manifest
        .artifacts
        .iter()
        .map(|entry| {
            (
                entry.path.as_str(),
                entry.description.as_str(),
                entry.visibility,
            )
        })
        .collect();
    assert_eq!(
        described,
        [
            (
                "review/acme/widgets/2/pr.md",
                "acme/widgets#2: PR metadata and file list",
                None
            ),
            (
                "review/acme/widgets/2/threads.md",
                "acme/widgets#2: review threads on GitHub",
                None
            ),
        ]
    );

    // The person rewrites a description; later refreshes leave it alone.
    let edited = written.replace(
        "acme/widgets#2: PR metadata and file list",
        "What the pull request is",
    );
    std::fs::write(harness.manifest_path(), &edited).unwrap();
    harness.setup.fake.set_threads(pr(), vec![thread("again")]);
    assert_eq!(harness.refresh(cx).await, None);
    assert_eq!(harness.refresh(cx).await, None);

    assert_eq!(
        std::fs::read_to_string(harness.manifest_path()).unwrap(),
        edited
    );
    assert!(harness.read(THREADS_SNAPSHOT_FILE).contains("> again\n"));
}

#[gpui::test]
async fn a_human_only_notes_md_is_never_listed_or_copied(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    std::fs::create_dir_all(harness.review_dir()).unwrap();
    std::fs::write(
        harness.review_dir().join(NOTES_FILE),
        format!(
            "# Review notes: acme/widgets#2\n\n## Rounding\nfile: pr\nby: kyle\n\n{NOTE_TEXT}\n"
        ),
    )
    .unwrap();
    std::fs::write(
        harness.manifest_path(),
        "schema = 1\n\n[[artifact]]\npath = \"review/acme/widgets/2/notes.md\"\n\
         visibility = \"human-only\"\n",
    )
    .unwrap();

    assert_eq!(harness.refresh(cx).await, None);

    let context = session_context(&harness.task_dir).unwrap();
    let listed: Vec<&Path> = context
        .artifacts
        .iter()
        .map(|artifact| artifact.path.as_path())
        .collect();
    let review_dir = harness.review_dir();
    assert!(
        listed.contains(&review_dir.join(PR_SNAPSHOT_FILE).as_path()),
        "{listed:?}"
    );
    assert!(
        listed.contains(&review_dir.join(THREADS_SNAPSHOT_FILE).as_path()),
        "{listed:?}"
    );
    assert!(
        !listed.contains(&review_dir.join(NOTES_FILE).as_path()),
        "{listed:?}"
    );
    let pr_entry = context
        .artifacts
        .iter()
        .find(|artifact| artifact.path == review_dir.join(PR_SNAPSHOT_FILE))
        .unwrap();
    assert_eq!(
        pr_entry.description,
        "acme/widgets#2: PR metadata and file list"
    );

    // The notes stayed human-only (the writer never touched their visibility), and no other
    // file in the task directory holds their text.
    let manifest = std::fs::read_to_string(harness.manifest_path()).unwrap();
    assert!(
        manifest.contains("visibility = \"human-only\""),
        "{manifest}"
    );
    for (path, text) in texts_under(&harness.task_dir) {
        if path != review_dir.join(NOTES_FILE) {
            assert!(
                !text.contains(NOTE_TEXT),
                "{} copies the notes",
                path.display()
            );
        }
    }
}

#[gpui::test]
async fn a_failed_snapshot_write_keeps_the_previous_snapshot(cx: &mut TestAppContext) {
    let mut harness = Harness::new(cx).await;
    assert_eq!(harness.refresh(cx).await, None);
    let pr_before = harness.read(PR_SNAPSHOT_FILE);
    let threads_before = harness.read(THREADS_SNAPSHOT_FILE);

    harness.set_writer(Arc::new(|_, _| Err(std::io::Error::other("disk full"))), cx);
    harness.setup.fake.set_threads(pr(), vec![thread("lost")]);
    let error = harness.refresh(cx).await;

    assert_eq!(
        error.as_deref(),
        Some("could not write the snapshots: disk full")
    );
    assert_eq!(harness.read(PR_SNAPSHOT_FILE), pr_before);
    assert_eq!(harness.read(THREADS_SNAPSHOT_FILE), threads_before);

    // A write that stops between the two files leaves pr.md new and threads.md as it was; the
    // next refresh rewrites both.
    let atomic = atomic_writer();
    harness.set_writer(
        Arc::new(move |path, bytes| {
            if path.ends_with(THREADS_SNAPSHOT_FILE) {
                Err(std::io::Error::other("killed"))
            } else {
                atomic(path, bytes)
            }
        }),
        cx,
    );
    let mut renamed = pull_request(&harness.head, "main");
    renamed.title = "Round invoices half-even".into();
    harness.setup.fake.set_pr(renamed);
    assert!(harness.refresh(cx).await.is_some());
    assert!(harness.read(PR_SNAPSHOT_FILE).contains("half-even"));
    assert_eq!(harness.read(THREADS_SNAPSHOT_FILE), threads_before);

    harness.set_writer(atomic_writer(), cx);
    assert_eq!(harness.refresh(cx).await, None);
    assert!(harness.read(THREADS_SNAPSHOT_FILE).contains("> lost\n"));
}
