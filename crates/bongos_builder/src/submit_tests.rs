//! `propose_tasks` saved by the builder, over a `FakeFs` wrapped so a write or a rename can fail
//! or never finish, with an in-memory tree; nothing waits on a timer.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use bongos_builder_model::apply::file_hash;
use bongos_mcp_model::{
    ProposalStatus, ProposeTasksInput, ProposeTasksOutput, SessionIdentity, SessionKind,
};
use bongos_work::model::store::{Project, Task, WorkTree};
use bongos_work::model::{Kind, ProjectFile, TaskFile};
use fs::{FakeFs, Fs as _};
use gpui::{TestAppContext, UpdateGlobal as _};
use serde_json::json;
use settings::{Settings as _, SettingsStore};

use crate::TaskBuilderSettings;
use crate::actions::OFF_MESSAGE;
use crate::later::{Caller, Later};
use crate::submit::{PARTIAL_SUFFIX, ProposalFs, StoreFs, submit_on};

const TASK_DIR: &str = "/root/files/b";

/// What the wrapped file system does on a write or a rename.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Works,
    FailWrite,
    FailRename,
    /// The write never finishes, as when the app dies in it.
    HangWrite,
}

/// The fake file system with a write or a rename that fails or never finishes.
#[derive(Clone)]
struct Flaky {
    fs: Arc<FakeFs>,
    mode: Arc<Mutex<Mode>>,
}

impl Flaky {
    fn inner(&self) -> StoreFs {
        StoreFs(self.fs.clone())
    }

    fn mode(&self) -> Mode {
        *self.mode.lock().unwrap()
    }

    fn set(&self, mode: Mode) {
        *self.mode.lock().unwrap() = mode;
    }
}

impl ProposalFs for Flaky {
    async fn create_dir(&self, path: &Path) -> Result<()> {
        self.inner().create_dir(path).await
    }

    async fn create_new(&self, path: &Path) -> Result<()> {
        self.inner().create_new(path).await
    }

    async fn exists(&self, path: &Path) -> bool {
        self.inner().exists(path).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf> {
        self.inner().canonicalize(path).await
    }

    async fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        match self.mode() {
            Mode::FailWrite => Err(anyhow!("disk full")),
            Mode::HangWrite => futures::future::pending().await,
            Mode::Works | Mode::FailRename => self.inner().write(path, bytes).await,
        }
    }

    async fn rename_over(&self, from: &Path, to: &Path) -> Result<()> {
        match self.mode() {
            Mode::FailRename => Err(anyhow!("rename refused")),
            _ => self.inner().rename_over(from, to).await,
        }
    }

    async fn remove(&self, path: &Path) -> Result<()> {
        self.inner().remove(path).await
    }
}

fn task(id: &str, goal: &str, children: Vec<Task>) -> Task {
    let mut file = TaskFile::new(goal, Kind::Other);
    file.id = id.to_string();
    Task {
        slug: id.to_string(),
        dir: PathBuf::from("/root/files").join(id),
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        definition: None,
        pending: None,
        needs_conversion: false,
        done_hold: None,
        broken_edges: Vec::new(),
        files: Default::default(),
        hashes: Default::default(),
        children,
    }
}

/// `top` holds the leaf `b`, the root of every proposal here.
fn tree() -> WorkTree {
    WorkTree {
        root: PathBuf::from("/root"),
        projects: vec![Project {
            slug: "p".to_string(),
            file: Some(ProjectFile::new("P")),
            task: task("top", "Top", vec![task("b", "Billing", Vec::new())]),
        }],
        ..WorkTree::default()
    }
}

fn chat() -> SessionIdentity {
    SessionIdentity {
        id: "s".into(),
        kind: SessionKind::Chat {
            chat_id: "c".into(),
        },
        project: None,
        task: Some("b".into()),
        label: "c chat".into(),
    }
}

/// A proposal that adds `children` under `b`.
fn input(children: &[&str]) -> ProposeTasksInput {
    let children: Vec<_> = children
        .iter()
        .map(|label| json!({ "label": label, "goal": format!("Do {label}") }))
        .collect();
    serde_json::from_value(json!({
        "why": "found more work",
        "root": { "label": "b", "goal": "Billing", "children": children },
    }))
    .unwrap()
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_builder.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// The settings with the builder on, the builder's view of proposal files, and the task `b`'s
/// empty directory on a fake file system.
async fn setup(cx: &mut TestAppContext) -> Flaky {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        TaskBuilderSettings::register(cx);
        cx.set_global(Later::default());
    });
    set_enabled(cx, true);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/root", json!({ "files": { "b": {} } }))
        .await;
    Flaky {
        fs,
        mode: Arc::new(Mutex::new(Mode::Works)),
    }
}

fn file(number: u32) -> PathBuf {
    Path::new(TASK_DIR).join(format!("proposals/{number}.proposal.txt"))
}

fn submit(
    cx: &mut TestAppContext,
    fs: &Flaky,
    input: ProposeTasksInput,
) -> gpui::Task<Result<ProposeTasksOutput, String>> {
    let fs = fs.clone();
    cx.update(|cx| submit_on(fs, &tree(), chat(), input, cx))
}

async fn read(fs: &Flaky, number: u32) -> Option<String> {
    fs.fs.load(&file(number)).await.ok()
}

/// Every file under the task's directory.
fn files(fs: &Flaky) -> Vec<PathBuf> {
    fs.fs
        .files()
        .into_iter()
        .filter(|path| path.starts_with(TASK_DIR))
        .collect()
}

fn later(cx: &mut TestAppContext) -> (usize, usize, usize) {
    cx.update(|cx| {
        let later = cx.global::<Later>();
        (
            later.attested.len(),
            later.judged.len(),
            later.entries.len(),
        )
    })
}

#[gpui::test]
async fn submit_first_use_creates_proposals_and_takes_number_one(cx: &mut TestAppContext) {
    let fs = setup(cx).await;
    assert!(!fs.fs.is_dir(&Path::new(TASK_DIR).join("proposals")).await);

    let output = submit(cx, &fs, input(&["rates"])).await.unwrap();
    assert_eq!(output.proposal, 1);
    assert_eq!(output.status, ProposalStatus::Pending);
    assert_eq!(PathBuf::from(&output.path), file(1));
    assert!(fs.fs.is_dir(&Path::new(TASK_DIR).join("proposals")).await);

    let text = read(&fs, 1).await.unwrap();
    assert!(
        text.contains("\nproposal 1\nfor b\nwhy found more work\n"),
        "{text}"
    );
    assert!(text.contains("task rates: Do rates"), "{text}");
    assert!(
        !text.lines().any(|line| line.starts_with("by ")),
        "a by line: {text}"
    );
    // Only the proposal is left: no partial file.
    assert_eq!(files(&fs), vec![file(1)]);
    assert!(
        !files(&fs)
            .iter()
            .any(|path| { path.to_string_lossy().ends_with(PARTIAL_SUFFIX) })
    );

    // Attested and judged with the hash of what landed, so the watcher never queues it.
    let hash = file_hash(text.as_bytes());
    cx.update(|cx| {
        let later = cx.global::<Later>();
        let attestation = later.attested.get(&file(1)).unwrap();
        assert_eq!(attestation.hash, hash);
        assert_eq!(attestation.reason, "found more work");
        assert_eq!(
            attestation.caller,
            Caller::Chat {
                id: "c".into(),
                name: "c chat".into()
            }
        );
        assert_eq!(later.judged.get(&file(1)), Some(&hash));
    });
}

#[gpui::test]
async fn submit_rejected_writes_nothing(cx: &mut TestAppContext) {
    let fs = setup(cx).await;

    let error = submit(cx, &fs, input(&["rates", "rates"]))
        .await
        .unwrap_err();
    assert!(error.contains("duplicate label"), "{error}");
    assert!(error.contains("Fix:"), "{error}");
    assert!(error.ends_with("Nothing was saved; call propose_tasks again with the fix."));
    assert!(files(&fs).is_empty(), "{:?}", files(&fs));
    assert!(!fs.fs.is_dir(&Path::new(TASK_DIR).join("proposals")).await);
    // No attestation, no judgment and nothing for the needs-you badge.
    assert_eq!(later(cx), (0, 0, 0));
}

#[gpui::test]
async fn submit_for_an_unknown_root_writes_nothing(cx: &mut TestAppContext) {
    let fs = setup(cx).await;
    // A chat names a root the tree does not have, whether through `task` or its own task.
    let mut named = input(&["rates"]);
    named.task = Some("gone".to_string());
    let error = submit(cx, &fs, named).await.unwrap_err();
    assert_eq!(error, "no task has the id gone; pass an id from list_tasks");
    assert!(files(&fs).is_empty(), "{:?}", files(&fs));
    assert_eq!(later(cx), (0, 0, 0));
}

#[gpui::test]
async fn submit_failed_write_or_rename_leaves_the_claim_empty(cx: &mut TestAppContext) {
    let fs = setup(cx).await;
    for (mode, number) in [(Mode::FailWrite, 1), (Mode::FailRename, 2)] {
        fs.set(mode);
        let error = submit(cx, &fs, input(&["rates"])).await.unwrap_err();
        assert!(
            error.starts_with(&format!("could not save proposal {number}")),
            "{error}"
        );
        assert_eq!(read(&fs, number).await.as_deref(), Some(""), "{mode:?}");
        // The partial file is gone and the attestation dropped.
        assert!(
            !files(&fs)
                .iter()
                .any(|path| { path.to_string_lossy().ends_with(PARTIAL_SUFFIX) })
        );
        assert_eq!(later(cx), (0, 0, 0), "{mode:?}");
    }
    assert_eq!(files(&fs), vec![file(1), file(2)]);
}

#[gpui::test]
async fn submit_after_a_crash_between_claim_and_rename_takes_the_next_number(
    cx: &mut TestAppContext,
) {
    let fs = setup(cx).await;
    fs.set(Mode::HangWrite);
    let crashed = submit(cx, &fs, input(&["rates"]));
    cx.run_until_parked();
    assert_eq!(read(&fs, 1).await.as_deref(), Some(""));
    // The app dies with the write in flight.
    drop(crashed);
    cx.run_until_parked();

    fs.set(Mode::Works);
    let output = submit(cx, &fs, input(&["rates"])).await.unwrap();
    assert_eq!(output.proposal, 2);
    assert_eq!(
        read(&fs, 1).await.as_deref(),
        Some(""),
        "the empty claim changed"
    );
    assert!(read(&fs, 2).await.unwrap().contains("\nproposal 2\n"));
}

#[gpui::test]
async fn submit_skips_a_number_another_writer_holds(cx: &mut TestAppContext) {
    let fs = setup(cx).await;
    // Another writer holds 1, which the tree does not list yet.
    fs.fs
        .create_dir(&Path::new(TASK_DIR).join("proposals"))
        .await
        .unwrap();
    fs.fs.insert_file(file(1), b"theirs".to_vec()).await;

    let output = submit(cx, &fs, input(&["rates"])).await.unwrap();
    assert_eq!(output.proposal, 2);
    assert_eq!(read(&fs, 1).await.as_deref(), Some("theirs"));
    assert!(read(&fs, 2).await.unwrap().contains("\nproposal 2\n"));
    cx.update(|cx| assert!(!cx.global::<Later>().attested.contains_key(&file(1))));
}

#[gpui::test]
async fn submit_concurrent_callers_get_distinct_numbers(cx: &mut TestAppContext) {
    let fs = setup(cx).await;
    let first = submit(cx, &fs, input(&["rates"]));
    let second = submit(cx, &fs, input(&["taxes"]));
    cx.run_until_parked();
    let (first, second) = (first.await.unwrap(), second.await.unwrap());

    let mut numbers = vec![first.proposal, second.proposal];
    numbers.sort();
    assert_eq!(numbers, vec![1, 2]);
    for (output, label) in [(&first, "rates"), (&second, "taxes")] {
        let text = read(&fs, output.proposal).await.unwrap();
        assert!(
            text.contains(&format!("\nproposal {}\n", output.proposal)),
            "{text}"
        );
        assert!(text.contains(&format!("task {label}: ")), "{text}");
    }
    assert_eq!(later(cx).0, 2);
}

#[gpui::test]
async fn submit_while_the_builder_is_off_is_refused(cx: &mut TestAppContext) {
    let fs = setup(cx).await;
    set_enabled(cx, false);

    let error = submit(cx, &fs, input(&["rates"])).await.unwrap_err();
    assert_eq!(error, OFF_MESSAGE);
    assert!(files(&fs).is_empty());
    assert!(!fs.fs.is_dir(&Path::new(TASK_DIR).join("proposals")).await);
    assert_eq!(later(cx), (0, 0, 0));
}
