//! Tests of the diff of the Review tab: the blobs read for one file (against real git) and the
//! word-level changes of a hunk (in a test window).

use std::sync::Arc;

use bongos_review_model::{FakeClock, FileStatus, PrFile, parse_pr_ref};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use project::{FakeFs, Project};
use settings::{Settings as _, SettingsStore};
use theme::LoadThemes;
use workspace::Workspace;

use crate::diff::{BlobPair, DiffSurface, SideText, load_blob_pair};
use bongos_review::objects::{DiffBase, FetchRequest, ObjectStore};
use bongos_review::objects_fixture::{Fixture, PR, pr};
use bongos_review::store::{PrSession, ReviewStore};
use bongos_review::store_fixture::TASK;

const BASE_TEXT: &str = "fn total() {\n    sum.round(HALF_UP)\n}\n";
const HEAD_TEXT: &str = "fn total() {\n    sum.round(HALF_EVEN)\n}\n";

pub(crate) fn modified(path: &str) -> PrFile {
    PrFile {
        path: path.to_string(),
        old_path: None,
        status: FileStatus::Modified,
        added: 1,
        removed: 1,
        old_oid: "1".repeat(40),
        new_oid: "2".repeat(40),
        binary: false,
    }
}

#[test]
fn opening_a_file_reads_exactly_its_two_blobs() {
    let fixture = Fixture::new();
    let main = fixture.commit(
        &[("a.rs", BASE_TEXT.as_bytes()), ("b.rs", b"untouched\n")],
        "base",
    );
    fixture.push(&main, "refs/heads/main");
    fixture.git(&fixture.seed(), &["checkout", "-b", "feature"]);
    let head = fixture.commit(
        &[("a.rs", HEAD_TEXT.as_bytes()), ("c.rs", b"new file\n")],
        "change",
    );
    fixture.push(&head, &format!("refs/pull/{PR}/head"));
    let objects = fixture.store();
    smol::block_on(async {
        let mirror = objects.resolve_store(&pr(), None).await.unwrap();
        objects
            .fetch_pr(
                &mirror,
                &pr(),
                FetchRequest {
                    base: "main",
                    trunk: None,
                    expected_head: &head,
                },
            )
            .await
            .unwrap();
        let files = objects
            .pr_files(&mirror, &pr(), DiffBase::Own)
            .await
            .unwrap();
        let before = objects.blob_read_count();

        let changed = files.iter().find(|file| file.path == "a.rs").unwrap();
        let pair = load_blob_pair(&objects, &mirror, changed).await.unwrap();
        assert_eq!(objects.blob_read_count() - before, 2);
        assert_eq!(
            pair,
            BlobPair {
                base: SideText::Text(BASE_TEXT.to_string()),
                head: SideText::Text(HEAD_TEXT.to_string()),
            }
        );

        // An added file has an empty base.
        let added = files.iter().find(|file| file.path == "c.rs").unwrap();
        let pair = load_blob_pair(&objects, &mirror, added).await.unwrap();
        assert_eq!(objects.blob_read_count() - before, 4);
        assert_eq!(pair.base, SideText::Text(String::new()));
        assert_eq!(pair.head, SideText::Text("new file\n".to_string()));
    });
}

#[test]
fn a_binary_file_has_no_text_and_a_notice() {
    let fixture = Fixture::new();
    let main = fixture.commit(&[("img.bin", b"\x00\x01\x02\x03")], "base");
    fixture.push(&main, "refs/heads/main");
    fixture.git(&fixture.seed(), &["checkout", "-b", "feature"]);
    let head = fixture.commit(&[("img.bin", b"\x00\x01\x02\x04")], "change");
    fixture.push(&head, &format!("refs/pull/{PR}/head"));
    let objects = fixture.store();
    smol::block_on(async {
        let mirror = objects.resolve_store(&pr(), None).await.unwrap();
        objects
            .fetch_pr(
                &mirror,
                &pr(),
                FetchRequest {
                    base: "main",
                    trunk: None,
                    expected_head: &head,
                },
            )
            .await
            .unwrap();
        let mut file = objects
            .pr_files(&mirror, &pr(), DiffBase::Own)
            .await
            .unwrap()
            .remove(0);
        // Whether git flagged it or not, the content says binary.
        file.binary = false;
        let pair = load_blob_pair(&objects, &mirror, &file).await.unwrap();
        assert_eq!(pair.notice(), Some("(binary file)"));
    });
}

pub(crate) fn init_test(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(LoadThemes::JustBase, cx);
        language::language_settings::AllLanguageSettings::register(cx);
        editor::init(cx);
        project::project_settings::ProjectSettings::register(cx);
        project::WorktreeSettings::register(cx);
        workspace::WorkspaceSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.project.all_languages.defaults.word_diff_enabled = Some(true);
            });
        });
    });
}

pub(crate) async fn surface(
    cx: &mut TestAppContext,
) -> (Entity<DiffSurface>, &mut VisualTestContext) {
    init_test(cx);
    let fs = FakeFs::new(cx.background_executor.clone());
    fs.insert_tree("/root", serde_json::json!({ "a.rs": "" }))
        .await;
    let project = Project::test(fs, ["/root".as_ref()], cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project.clone(), window, cx));
    let workspace = window.root(cx).unwrap();
    let cx = VisualTestContext::from_window(*window, cx).into_mut();
    let dir = tempfile::tempdir().unwrap();
    let objects = ObjectStore::new("git", dir.path().join("mirror"));
    let clock = Arc::new(FakeClock::at_unix_seconds(1_700_000_000));
    let store = cx.new(|_| ReviewStore::new(objects, dir.path().join("cache"), clock));
    let key = parse_pr_ref("acme/widgets#2").unwrap();
    let session: Entity<PrSession> =
        store.update(cx, |store, cx| store.session(TASK, key, None, cx).unwrap());
    let surface = cx.update(|window, cx| {
        cx.new(|cx| DiffSurface::new(session, project, workspace, window, cx))
    });
    (surface, cx)
}

#[gpui::test]
async fn a_one_word_change_shows_word_level_highlights(cx: &mut TestAppContext) {
    let (surface, cx) = surface(cx).await;
    let pair = BlobPair {
        base: SideText::Text(BASE_TEXT.to_string()),
        head: SideText::Text(HEAD_TEXT.to_string()),
    };
    let task = surface.update_in(cx, |surface, window, cx| {
        surface.show_pair(modified("a.rs"), pair, window, cx)
    });
    task.await.unwrap();

    let words = cx.update(|_, cx| {
        let surface = surface.read(cx);
        assert_eq!(surface.path(), Some("a.rs"));
        assert_eq!(surface.notice(), None);
        let snapshot = surface.buffer_diff().unwrap().read(cx).snapshot(cx);
        let buffer = snapshot.buffer_snapshot().clone();
        snapshot
            .hunks(&buffer)
            .flat_map(|hunk| hunk.buffer_word_diffs)
            .map(|range| buffer.text_for_range(range).collect::<String>())
            .collect::<Vec<_>>()
    });
    assert_eq!(words, vec!["HALF_EVEN".to_string()]);
}
