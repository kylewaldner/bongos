//! Tests of the session of a Review tab with no window: notes are added and relocated through
//! the session alone, over the fake file system.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_review::notes_file::{PrevHeadMarker, RelocationSources, SideTexts};
use bongos_review::notes_relocation::Relocator;
use bongos_review::state::{ViewState, ViewStateStore};
use bongos_review::store::HeadMoved;
use bongos_review_model::{NewNote, NoteAnchor, NotesDoc, PrFile, PrKey, Side, parse_pr_ref};
use fs::Fs as _;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{AppContext as _, Entity, TestAppContext};
use project::FakeFs;

use crate::session::ReviewSession;
use bongos_review::store_fixture::TASK;

const NOTES_PATH: &str = "/notes/notes.md";
const OLD: &str = "a1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const NEW: &str = "b1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
const LINE: &str = "    sum.round(HALF_EVEN)";

fn key() -> PrKey {
    parse_pr_ref("acme/widgets#2").unwrap()
}

/// A session with a file system and a notes file path, and no window.
async fn session(
    cx: &mut TestAppContext,
) -> (Entity<ReviewSession>, Arc<FakeFs>, tempfile::TempDir) {
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.create_dir(Path::new("/notes")).await.unwrap();
    fs.insert_file(NOTES_PATH, b"# Review notes: acme/widgets#2\n\n".to_vec())
        .await;
    let dir = tempfile::tempdir().unwrap();
    let session = cx.new(|_| {
        ReviewSession::new(
            TASK.to_string(),
            ViewState::default(),
            ViewStateStore::new(dir.path().join("state")),
            Some(NOTES_PATH.into()),
        )
    });
    session.update(cx, |session, cx| {
        assert!(session.set_fs(fs.clone()));
        assert!(session.start_notes(key(), cx).is_some());
        assert!(session.start_notes(key(), cx).is_none());
    });
    (session, fs, dir)
}

async fn disk(fs: &FakeFs) -> NotesDoc {
    NotesDoc::parse(&fs.load(Path::new(NOTES_PATH)).await.unwrap())
}

fn line_note(line: u32) -> NewNote {
    NewNote {
        author: "kyle".to_string(),
        heading: "Rounding".to_string(),
        anchor: NoteAnchor::Line {
            path: "a.rs".to_string(),
            line,
            end_line: None,
            side: Side::Right,
            sha: OLD.to_string(),
        },
        snippet: Some(vec![LINE.to_string()]),
        state: None,
        body: "Check the rounding.".to_string(),
    }
}

#[gpui::test]
async fn a_note_is_added_without_a_window(cx: &mut TestAppContext) {
    let (session, fs, _dir) = session(cx).await;
    let added = session.update(cx, |session, cx| session.add_note(line_note(2), cx));
    added.await.unwrap();
    cx.run_until_parked();
    let doc = disk(&fs).await;
    assert_eq!(doc.notes().len(), 1);
    assert_eq!(doc.notes()[0].body(), "Check the rounding.");
    let notes = session.read_with(cx, |session, _| session.notes().cloned().unwrap());
    assert_eq!(notes.read_with(cx, |notes, _| notes.doc().notes().len()), 1);
}

struct Counted {
    removed: Arc<AtomicUsize>,
}

impl PrevHeadMarker for Counted {
    fn remove(&self) -> BoxFuture<'static, Result<(), String>> {
        self.removed.fetch_add(1, Ordering::SeqCst);
        async { Ok(()) }.boxed()
    }
}

/// A relocator whose new head has one more line above the note's line.
struct Shifted {
    removed: Arc<AtomicUsize>,
}

impl Relocator for Shifted {
    fn prepare(
        &self,
        moved: HeadMoved,
        _: Vec<PrFile>,
    ) -> BoxFuture<'static, Result<(RelocationSources, Arc<dyn PrevHeadMarker>), String>> {
        let head = SideTexts {
            sha: moved.new,
            texts: BTreeMap::from([(
                "a.rs".to_string(),
                format!("// new\nfn total() {{\n{LINE}\n}}\n"),
            )]),
        };
        let sources = RelocationSources {
            head,
            base: SideTexts::default(),
        };
        let marker: Arc<dyn PrevHeadMarker> = Arc::new(Counted {
            removed: self.removed.clone(),
        });
        async move { Ok((sources, marker)) }.boxed()
    }
}

#[gpui::test]
async fn notes_are_relocated_without_a_window(cx: &mut TestAppContext) {
    let (session, fs, _dir) = session(cx).await;
    session
        .update(cx, |session, cx| session.add_note(line_note(2), cx))
        .await
        .unwrap();
    let removed = Arc::new(AtomicUsize::new(0));
    session.update(cx, |session, cx| {
        session.set_relocator(Arc::new(Shifted {
            removed: removed.clone(),
        }));
        let moved = HeadMoved {
            old: OLD.to_string(),
            new: NEW.to_string(),
            changed_files: vec!["a.rs".to_string()],
        };
        // The fallback is not used: the relocator set above wins.
        session.relocate_notes(moved, Vec::new(), Arc::new(Unused), cx);
    });
    cx.run_until_parked();
    let doc = disk(&fs).await;
    let NoteAnchor::Line { line, sha, .. } = doc.notes()[0].anchor().clone() else {
        panic!("a line note");
    };
    assert_eq!((line, sha.as_str()), (3, NEW));
    assert_eq!(removed.load(Ordering::SeqCst), 1);
}

struct Unused;

impl Relocator for Unused {
    fn prepare(
        &self,
        _: HeadMoved,
        _: Vec<PrFile>,
    ) -> BoxFuture<'static, Result<(RelocationSources, Arc<dyn PrevHeadMarker>), String>> {
        async { Err("the fallback must not be used".to_string()) }.boxed()
    }
}
