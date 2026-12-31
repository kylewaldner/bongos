//! Tests of the notes file against the fake file system, the fake executor's clock and the fake
//! GitHub.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_review_model::{
    Comment, FakeGitHub, GitHub as _, NewNote, NoteAnchor, NoteEdit, NoteState, NotesDoc, PrKey,
    Side, Thread, ThreadState, parse_pr_ref,
};
use fs::{FakeFs, Fs as _, RemoveOptions};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, Subscription, TestAppContext};

use crate::notes_file::{
    NOTES_DEBOUNCE, NotesFile, NotesFileError, NotesFileEvent, PostingReconciled, PrevHeadMarker,
    RelocationSources, SideTexts, WRITE_RETRIES, is_notes_temp_file, notes_path,
};
use crate::store::HeadMoved;

const DIR: &str = "/data/review/l1/acme/billing/418";
const OLD_HEAD: &str = "1111aaaa";
const NEW_HEAD: &str = "2222bbbb";

const ONE_NOTE: &str = "# Review notes: acme/billing#418

## Rounds half-up
file: pr
id: n1 · by: kyle · state: draft
Rounds half-up, the spec says half-even.
";

fn key() -> PrKey {
    parse_pr_ref("acme/billing#418").unwrap()
}

fn path() -> PathBuf {
    notes_path(Path::new(DIR))
}

fn add(heading: &str) -> NoteEdit {
    NoteEdit::Add(NewNote {
        author: "kyle".into(),
        heading: heading.into(),
        anchor: NoteAnchor::Pr,
        snippet: None,
        state: None,
        body: format!("About {heading}."),
    })
}

fn headings(doc: &NotesDoc) -> Vec<String> {
    doc.notes()
        .iter()
        .map(|note| note.heading().to_string())
        .collect()
}

async fn read(fs: &FakeFs) -> String {
    fs.load(&path()).await.unwrap()
}

async fn fake_fs(text: Option<&str>, cx: &mut TestAppContext) -> Arc<FakeFs> {
    let fs = FakeFs::new(cx.executor());
    fs.create_dir(Path::new(DIR)).await.unwrap();
    if let Some(text) = text {
        fs.insert_file(path(), text.as_bytes().to_vec()).await;
    }
    fs
}

fn open(fs: &Arc<FakeFs>, cx: &mut TestAppContext) -> Entity<NotesFile> {
    let file = cx.new(|cx| NotesFile::new(fs.clone(), path(), key(), cx));
    cx.run_until_parked();
    file
}

fn record_events(
    file: &Entity<NotesFile>,
    cx: &mut TestAppContext,
) -> (Arc<Mutex<Vec<NotesFileEvent>>>, Subscription) {
    let events = Arc::new(Mutex::new(Vec::new()));
    let subscription = cx.update(|cx| {
        let events = events.clone();
        cx.subscribe(file, move |_, event: &NotesFileEvent, _| {
            events.lock().unwrap().push(event.clone());
        })
    });
    (events, subscription)
}

fn doc(file: &Entity<NotesFile>, cx: &mut TestAppContext) -> Arc<NotesDoc> {
    file.read_with(cx, |file, _| file.doc())
}

fn wait_out_debounce(cx: &mut TestAppContext) {
    cx.executor().advance_clock(NOTES_DEBOUNCE);
    cx.run_until_parked();
}

fn temp_files(fs: &FakeFs) -> Vec<PathBuf> {
    fs.files()
        .into_iter()
        .filter(|file| {
            file.file_name()
                .is_some_and(|name| is_notes_temp_file(&name.to_string_lossy()))
        })
        .collect()
}

#[gpui::test]
async fn an_outside_append_appears_in_the_parsed_notes_within_the_debounce(
    cx: &mut TestAppContext,
) {
    let fs = fake_fs(Some(ONE_NOTE), cx).await;
    let file = open(&fs, cx);
    assert_eq!(headings(&doc(&file, cx)), ["Rounds half-up"]);

    let appended = format!("{ONE_NOTE}\n## The migration needs a down step\nby: agent\nNo down.\n");
    fs.write(&path(), appended.as_bytes()).await.unwrap();
    cx.run_until_parked();
    assert_eq!(
        headings(&doc(&file, cx)),
        ["Rounds half-up"],
        "read again only once the debounce passed"
    );

    wait_out_debounce(cx);
    assert_eq!(
        headings(&doc(&file, cx)),
        ["Rounds half-up", "The migration needs a down step"]
    );
    assert_eq!(
        file.read_with(cx, |file, _| file.text().map(str::to_string)),
        Some(appended)
    );
}

#[gpui::test]
async fn a_write_racing_an_outside_append_keeps_both(cx: &mut TestAppContext) {
    let fs = fake_fs(Some(ONE_NOTE), cx).await;
    let file = open(&fs, cx);

    // The agent appends; the file has not been read again yet when the note is written.
    let appended = format!("{ONE_NOTE}\n## From the agent\nby: agent\nLooks risky.\n");
    fs.write(&path(), appended.as_bytes()).await.unwrap();
    let written = file.update(cx, |file, cx| file.apply(add("From the editor"), cx));
    written.await.unwrap();

    let on_disk = NotesDoc::parse(&read(&fs).await);
    assert_eq!(
        headings(&on_disk),
        ["Rounds half-up", "From the agent", "From the editor"]
    );
    assert!(read(&fs).await.starts_with(&appended));
    assert_eq!(headings(&doc(&file, cx)), headings(&on_disk));
    assert!(temp_files(&fs).is_empty());
}

#[gpui::test]
async fn a_file_that_keeps_changing_is_refused_after_three_retries_and_keeps_the_text(
    cx: &mut TestAppContext,
) {
    let fs = fake_fs(Some(ONE_NOTE), cx).await;
    let file = open(&fs, cx);
    let changes = Arc::new(AtomicUsize::new(0));
    file.update(cx, |file, _| {
        let fs = fs.clone();
        let changes = changes.clone();
        file.set_before_compare(Arc::new(move || {
            let fs = fs.clone();
            let n = changes.fetch_add(1, Ordering::SeqCst);
            async move {
                let text = fs.load(&path()).await.unwrap();
                let text = format!("{text}\n## Outside {n}\nby: agent\nAgain.\n");
                fs.write(&path(), text.as_bytes()).await.unwrap();
            }
            .boxed()
        }));
    });
    let before = doc(&file, cx);

    let written = file.update(cx, |file, cx| file.apply(add("Never written"), cx));
    let error = written.await.unwrap_err();

    assert_eq!(
        error,
        NotesFileError::KeptChanging {
            path: path().display().to_string(),
            attempts: WRITE_RETRIES + 1,
        }
    );
    assert_eq!(changes.load(Ordering::SeqCst), WRITE_RETRIES + 1);
    assert!(!read(&fs).await.contains("Never written"));
    assert_eq!(doc(&file, cx), before, "the parsed notes are unchanged");
    assert!(temp_files(&fs).is_empty());
}

#[gpui::test]
async fn two_writes_started_together_run_one_at_a_time_and_keep_both(cx: &mut TestAppContext) {
    let fs = fake_fs(Some(ONE_NOTE), cx).await;
    let file = open(&fs, cx);
    // The first write to reach the compare waits there until the test lets it go.
    let (release, gate) = futures::channel::oneshot::channel::<()>();
    let gate = Arc::new(Mutex::new(Some(gate)));
    let compares = Arc::new(AtomicUsize::new(0));
    file.update(cx, |file, _| {
        let gate = gate.clone();
        let compares = compares.clone();
        file.set_before_compare(Arc::new(move || {
            compares.fetch_add(1, Ordering::SeqCst);
            let gate = gate.lock().unwrap().take();
            async move {
                if let Some(gate) = gate {
                    gate.await.ok();
                }
            }
            .boxed()
        }));
    });

    let first = file.update(cx, |file, cx| file.apply(add("First"), cx));
    let second = file.update(cx, |file, cx| file.apply(add("Second"), cx));
    cx.run_until_parked();
    assert_eq!(
        compares.load(Ordering::SeqCst),
        1,
        "the second write waits until the first is done"
    );

    release.send(()).unwrap();
    first.await.unwrap();
    second.await.unwrap();
    cx.run_until_parked();

    let on_disk = NotesDoc::parse(&read(&fs).await);
    let mut written = headings(&on_disk);
    written.sort();
    assert_eq!(written, ["First", "Rounds half-up", "Second"]);
    let mut ids: Vec<_> = on_disk
        .notes()
        .iter()
        .map(|note| note.id().unwrap().to_string())
        .collect();
    ids.sort();
    assert_eq!(ids, ["n1", "n2", "n3"]);
    assert_eq!(compares.load(Ordering::SeqCst), 2, "neither write retried");
    assert_eq!(headings(&doc(&file, cx)), headings(&on_disk));
    assert!(temp_files(&fs).is_empty());
}

const STALE_ONLY: &str = "# Review notes: acme/billing#418

## Uses the old helper
file: src/old.rs:3, new, 1111aaaa
by: kyle · state: stale
```snippet
    legacy_round(x)
```

Should use the new helper.
";

#[gpui::test]
async fn relocation_leaves_an_already_stale_note_alone_and_writes_nothing(cx: &mut TestAppContext) {
    let fs = fake_fs(Some(STALE_ONLY), cx).await;
    let file = open(&fs, cx);
    let (events, _subscription) = record_events(&file, cx);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let prev_head = Arc::new(FakePrevHead {
        fs: fs.clone(),
        seen: seen.clone(),
    });
    let moved = HeadMoved {
        old: OLD_HEAD.into(),
        new: NEW_HEAD.into(),
        changed_files: vec!["src/old.rs".into()],
    };

    let relocated = file.update(cx, |file, cx| {
        file.relocate(&moved, RelocationSources::default(), prev_head, cx)
    });
    let relocated = relocated.await.unwrap();
    cx.run_until_parked();

    assert_eq!((relocated.moved, relocated.stale), (0, 0));
    assert_eq!(
        read(&fs).await,
        STALE_ONLY,
        "no id was added, nothing written"
    );
    assert!(!events.lock().unwrap().contains(&NotesFileEvent::Written));
    assert_eq!(*seen.lock().unwrap(), [STALE_ONLY.to_string()]);
}

const TWO_LINE_NOTES: &str = "# Review notes: acme/billing#418

## Rounds half-up
file: src/money.rs:42-43, new, 1111aaaa
id: n1 · by: kyle · state: draft
```snippet
    let cents = (amount * 100.0).round();
    total += cents;
```

Rounds half-up.

## Uses the old helper
file: src/old.rs:3, new, 1111aaaa
id: n2 · by: kyle · state: draft
```snippet
    legacy_round(x)
```

Should use the new helper.

## Untouched
file: src/other.rs:7, new, 1111aaaa
id: n3 · by: kyle · state: draft
```snippet
    keep()
```

Its file did not change.
";

/// A `prev-head` marker that records the notes file as it was when it was removed.
struct FakePrevHead {
    fs: Arc<FakeFs>,
    seen: Arc<Mutex<Vec<String>>>,
}

impl PrevHeadMarker for FakePrevHead {
    fn remove(&self) -> BoxFuture<'static, Result<(), String>> {
        let fs = self.fs.clone();
        let seen = self.seen.clone();
        async move {
            let text = fs.load(&path()).await.map_err(|error| error.to_string())?;
            seen.lock().unwrap().push(text);
            Ok(())
        }
        .boxed()
    }
}

#[gpui::test]
async fn relocation_moves_a_found_note_and_marks_another_stale_in_one_write_then_removes_prev_head(
    cx: &mut TestAppContext,
) {
    let fs = fake_fs(Some(TWO_LINE_NOTES), cx).await;
    let file = open(&fs, cx);
    let (events, _subscription) = record_events(&file, cx);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let prev_head = Arc::new(FakePrevHead {
        fs: fs.clone(),
        seen: seen.clone(),
    });

    let mut money = String::new();
    for line in 1..=49 {
        money.push_str(&format!("// line {line}\n"));
    }
    money.push_str("    let cents = (amount * 100.0).round();\n    total += cents;\n");
    let sources = RelocationSources {
        head: SideTexts {
            sha: NEW_HEAD.into(),
            texts: [
                ("src/money.rs".to_string(), money),
                (
                    "src/old.rs".to_string(),
                    "fn f() {\n    new_round(x)\n}\n".to_string(),
                ),
            ]
            .into_iter()
            .collect(),
        },
        base: SideTexts::default(),
    };
    let moved = HeadMoved {
        old: OLD_HEAD.into(),
        new: NEW_HEAD.into(),
        changed_files: vec!["src/money.rs".into(), "src/old.rs".into()],
    };

    let relocated = file.update(cx, |file, cx| file.relocate(&moved, sources, prev_head, cx));
    let relocated = relocated.await.unwrap();
    assert_eq!((relocated.moved, relocated.stale), (1, 1));
    assert_eq!(relocated.prev_head_error, None);

    let text = read(&fs).await;
    let on_disk = NotesDoc::parse(&text);
    assert_eq!(
        on_disk.notes()[0].anchor(),
        &NoteAnchor::Line {
            path: "src/money.rs".into(),
            line: 50,
            end_line: Some(51),
            side: Side::Right,
            sha: NEW_HEAD.into(),
        }
    );
    assert_eq!(on_disk.notes()[1].state(), Some(&NoteState::Stale));
    assert_eq!(
        on_disk.notes()[2].raw(),
        NotesDoc::parse(TWO_LINE_NOTES).notes()[2].raw()
    );

    let writes = events
        .lock()
        .unwrap()
        .iter()
        .filter(|event| **event == NotesFileEvent::Written)
        .count();
    assert_eq!(writes, 1, "the move and the stale mark are one write");
    assert_eq!(
        *seen.lock().unwrap(),
        [text],
        "prev-head is removed once, after the write"
    );
}

#[gpui::test]
async fn a_failed_relocation_write_keeps_prev_head(cx: &mut TestAppContext) {
    let fs = fake_fs(Some(TWO_LINE_NOTES), cx).await;
    let file = open(&fs, cx);
    fs.insert_file(path(), vec![0xff, 0xfe]).await;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let prev_head = Arc::new(FakePrevHead {
        fs: fs.clone(),
        seen: seen.clone(),
    });
    let moved = HeadMoved {
        old: OLD_HEAD.into(),
        new: NEW_HEAD.into(),
        changed_files: vec!["src/old.rs".into()],
    };

    let relocated = file.update(cx, |file, cx| {
        file.relocate(&moved, RelocationSources::default(), prev_head, cx)
    });
    assert!(matches!(relocated.await, Err(NotesFileError::Read { .. })));
    assert!(seen.lock().unwrap().is_empty());
}

const POSTING: &str = "# Review notes: acme/billing#418

## Rounds half-up
file: src/money.rs:42, new, 1111aaaa
id: n1 · by: kyle · state: posting 2026-01-01T10:00:00Z
Rounds half-up, the spec says half-even.

## Never reached GitHub
file: src/money.rs:60, new, 1111aaaa
id: n2 · by: kyle · state: posting 2026-01-01T10:00:01Z
This post was cut off.
";

const POSTED_URL: &str = "https://github.com/acme/billing/pull/418#discussion_r9";

fn posted_thread() -> Thread {
    Thread {
        id: "T9".into(),
        path: "src/money.rs".into(),
        line: Some(42),
        start_line: None,
        original_line: Some(42),
        side: Side::Right,
        state: ThreadState::Open,
        outdated: false,
        diff_hunk: "@@ -40,3 +40,3 @@".into(),
        comments: vec![Comment {
            id: "C9".into(),
            author: "kyle".into(),
            body: "Rounds half-up, the spec says half-even.".into(),
            created_at: "2026-01-01T10:00:02Z".into(),
            url: POSTED_URL.into(),
            by_viewer: true,
        }],
    }
}

#[gpui::test]
async fn a_posting_note_becomes_posted_when_the_fake_has_the_thread_and_draft_otherwise(
    cx: &mut TestAppContext,
) {
    let fs = fake_fs(Some(POSTING), cx).await;
    let file = open(&fs, cx);
    let github = FakeGitHub::new();
    github.set_threads(key(), vec![posted_thread()]);
    let threads = github.fetch_threads(key()).await.unwrap();

    let reconciled = file.update(cx, |file, cx| file.reconcile_posting(threads, cx));
    assert_eq!(
        reconciled.await.unwrap(),
        PostingReconciled {
            posted: 1,
            back_to_draft: 1,
        }
    );

    let on_disk = NotesDoc::parse(&read(&fs).await);
    assert_eq!(on_disk.notes().len(), 2, "no note is dropped");
    assert_eq!(
        on_disk.notes()[0].state(),
        Some(&NoteState::Posted(POSTED_URL.into()))
    );
    assert_eq!(on_disk.notes()[1].state(), Some(&NoteState::Draft));
    assert_eq!(on_disk.notes()[1].body(), "This post was cut off.");
}

#[gpui::test]
async fn a_deleted_file_is_recreated_by_the_next_note_with_its_title(cx: &mut TestAppContext) {
    let fs = fake_fs(Some(ONE_NOTE), cx).await;
    let file = open(&fs, cx);
    fs.remove_file(&path(), RemoveOptions::default())
        .await
        .unwrap();
    wait_out_debounce(cx);
    assert!(doc(&file, cx).notes().is_empty());
    assert_eq!(file.read_with(cx, |file, _| file.error().cloned()), None);

    let written = file.update(cx, |file, cx| file.apply(add("A new start"), cx));
    written.await.unwrap();

    let text = read(&fs).await;
    assert!(text.starts_with("# Review notes: acme/billing#418\n\n## A new start\n"));
    assert_eq!(headings(&NotesDoc::parse(&text)), ["A new start"]);
}

#[gpui::test]
async fn the_first_note_creates_the_file_with_its_title(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let file = open(&fs, cx);
    assert!(file.read_with(cx, |file, _| file.text().is_none()));

    let written = file.update(cx, |file, cx| file.apply(add("First"), cx));
    written.await.unwrap();

    let text = read(&fs).await;
    assert!(text.starts_with("# Review notes: acme/billing#418\n\n## First\n"));
    assert_eq!(headings(&doc(&file, cx)), ["First"]);
}

#[gpui::test]
async fn a_failed_read_returns_an_error_and_keeps_the_text(cx: &mut TestAppContext) {
    let fs = fake_fs(Some(ONE_NOTE), cx).await;
    let file = open(&fs, cx);
    let (events, _subscription) = record_events(&file, cx);
    let before = doc(&file, cx);
    let unreadable = vec![b'#', 0xff, 0xfe];
    fs.insert_file(path(), unreadable.clone()).await;

    let written = file.update(cx, |file, cx| file.apply(add("Not now"), cx));
    assert!(matches!(written.await, Err(NotesFileError::Read { .. })));
    assert_eq!(fs.load_bytes(&path()).await.unwrap(), unreadable);
    assert!(temp_files(&fs).is_empty());

    wait_out_debounce(cx);
    assert_eq!(doc(&file, cx), before);
    assert!(matches!(
        file.read_with(cx, |file, _| file.error().cloned()),
        Some(NotesFileError::Read { .. })
    ));
    assert!(
        events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(event, NotesFileEvent::ReadFailed(_)))
    );
}

#[gpui::test]
async fn a_stray_temp_file_from_a_crash_is_ignored(cx: &mut TestAppContext) {
    // A crash between the temporary write and the rename leaves the old file whole.
    let fs = fake_fs(Some(ONE_NOTE), cx).await;
    let stray = Path::new(DIR).join(".notes.md.tmp-77-0");
    fs.insert_file(&stray, b"## Half a note\nid: n9\n".to_vec())
        .await;
    let file = open(&fs, cx);
    let (events, _subscription) = record_events(&file, cx);
    assert_eq!(headings(&doc(&file, cx)), ["Rounds half-up"]);

    fs.insert_file(
        Path::new(DIR).join(".notes.md.tmp-77-1"),
        b"## Other\n".to_vec(),
    )
    .await;
    wait_out_debounce(cx);
    assert!(events.lock().unwrap().is_empty());

    let written = file.update(cx, |file, cx| file.apply(add("After the crash"), cx));
    written.await.unwrap();
    assert_eq!(
        headings(&NotesDoc::parse(&read(&fs).await)),
        ["Rounds half-up", "After the crash"]
    );
    assert_eq!(
        NotesDoc::parse(&read(&fs).await).notes()[1].id(),
        Some("n2")
    );
    assert!(is_notes_temp_file(".notes.md.tmp-77-0"));
    assert!(!is_notes_temp_file("notes.md"));
    assert!(!is_notes_temp_file(".notes.md"));
}

const EXPECTED: &str = "\
# Review notes: acme/billing#418

## First
file: pr
id: n1 · by: kyle
About First.

## Second
file: pr
id: n2 · by: kyle
About Second.

## Third
file: pr
id: n3 · by: kyle
About Third.
";

#[gpui::test]
async fn the_notes_file_bytes_survive_a_reload_and_a_further_write(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    let file = open(&fs, cx);
    for heading in ["First", "Second", "Third"] {
        let written = file.update(cx, |file, cx| file.apply(add(heading), cx));
        written.await.unwrap();
    }
    let text = read(&fs).await;
    assert_eq!(text, EXPECTED);

    let two_notes = {
        let fs = FakeFs::new(cx.executor());
        let file = open(&fs, cx);
        for heading in ["First", "Second"] {
            let written = file.update(cx, |file, cx| file.apply(add(heading), cx));
            written.await.unwrap();
        }
        read(&fs).await
    };
    let reloaded_fs = fake_fs(Some(&two_notes), cx).await;
    let reloaded = open(&reloaded_fs, cx);
    assert_eq!(headings(&doc(&reloaded, cx)), ["First", "Second"]);
    let written = reloaded.update(cx, |file, cx| file.apply(add("Third"), cx));
    written.await.unwrap();
    assert_eq!(read(&reloaded_fs).await, EXPECTED);
}
