//! Tests of what the Review tab says and does when the pull request is refreshed: the head-moved
//! banner and the marks of the changed files, the diff that is not rebuilt under an open editor,
//! and the banners of the GitHub CLI. The tab is in a test window over the fake file system, and
//! the head moves and CLI states are put into the session directly; no process runs.

use std::time::{Duration, SystemTime};

use std::sync::Arc;

use bongos_review_model::{GhStatus, PrFile};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{Entity, TestAppContext, VisualTestContext};

use crate::local_notes_tests::{
    BASE_TEXT, HEAD, HEAD_TEXT, Rig, disk, modified, notes_text, press, rig, select_row,
};
use crate::refresh::{BannerKind, time_of_day};
use crate::surface_tests::{install_source, pair};
use crate::writes::not_ready_reason;
use bongos_review::gh::GhStatusModel;
use bongos_review::notes_file::{PrevHeadMarker, RelocationSources, SideTexts};
use bongos_review::notes_relocation::Relocator;
use bongos_review::store::{HeadMoved, PrData, RefreshProblem};
use bongos_review::store_fixture::pull_request;

const NEW_HEAD: &str = "b1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
/// The time the rig's copy was fetched: seconds after the epoch.
const FETCHED: u64 = 1_700_000_000;

/// What the rig's session holds once the head moved: `a.rs` at another blob.
fn moved_data() -> PrData {
    PrData {
        pr: pull_request(NEW_HEAD, "main"),
        threads: Vec::new(),
        stack: Vec::new(),
        files: vec![PrFile {
            new_oid: "3".repeat(40),
            ..modified("a.rs")
        }],
        fetched_at: SystemTime::UNIX_EPOCH + Duration::from_secs(FETCHED + 60),
    }
}

struct NoMarker;

impl PrevHeadMarker for NoMarker {
    fn remove(&self) -> BoxFuture<'static, Result<(), String>> {
        async { Ok(()) }.boxed()
    }
}

/// A relocator that reads nothing: the notes of these tests are not about relocation.
struct NoTexts;

impl Relocator for NoTexts {
    fn prepare(
        &self,
        moved: HeadMoved,
        _: Vec<PrFile>,
    ) -> BoxFuture<'static, Result<(RelocationSources, Arc<dyn PrevHeadMarker>), String>> {
        let side = SideTexts {
            sha: moved.new,
            ..SideTexts::default()
        };
        let sources = RelocationSources {
            head: side.clone(),
            base: side,
        };
        let marker: Arc<dyn PrevHeadMarker> = Arc::new(NoMarker);
        async move { Ok((sources, marker)) }.boxed()
    }
}

fn head_moves(rig: &Rig, cx: &mut VisualTestContext) {
    head_moves_with(rig, moved_data(), HEAD, NEW_HEAD, &["a.rs"], cx);
}

fn head_moves_with(
    rig: &Rig,
    data: PrData,
    old: &str,
    new: &str,
    changed: &[&str],
    cx: &mut VisualTestContext,
) {
    rig.view
        .update(cx, |view, cx| view.set_relocator(Arc::new(NoTexts), cx));
    rig.session.update(cx, |session, cx| {
        session.set_head_moved_for_test(
            data,
            HeadMoved {
                old: old.to_string(),
                new: new.to_string(),
                changed_files: changed.iter().map(|path| path.to_string()).collect(),
            },
            cx,
        )
    });
    cx.run_until_parked();
}

fn set_status(status: GhStatus, cx: &mut VisualTestContext) {
    let model = cx.update(|_, cx| GhStatusModel::global(cx));
    model.update(cx, |model, cx| model.set_status_for_test(status, cx));
    cx.run_until_parked();
}

fn banners(rig: &Rig, cx: &mut VisualTestContext) -> Vec<crate::refresh::Banner> {
    rig.view.read_with(cx, |view, cx| view.banners(cx))
}

fn rows_changed(rig: &Rig, cx: &mut VisualTestContext) -> Vec<(String, bool, bool)> {
    let list: Entity<crate::files::FileList> =
        rig.view.read_with(cx, |view, _| view.file_list().clone());
    list.read_with(cx, |list, _| {
        list.file_rows()
            .map(|row| (row.file.path.clone(), row.changed, row.viewed))
            .collect()
    })
}

#[test]
fn the_time_of_day_is_read_from_the_time() {
    let at = |seconds: u64| time_of_day(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds));
    assert_eq!(at(14 * 3600 + 2 * 60), "14:02 UTC");
    assert_eq!(at(86_400 + 5), "00:00 UTC");
}

#[gpui::test]
async fn a_moved_head_shows_the_banner_and_marks_the_changed_files(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;
    // Whatever the diff reads again comes from here, not from git.
    install_source(
        &rig.diff,
        vec![("a.rs", pair(BASE_TEXT, HEAD_TEXT))],
        &[],
        cx,
    );
    rig.view.update(cx, |view, cx| {
        view.file_list()
            .update(cx, |list, cx| list.set_viewed("a.rs", true, cx))
    });
    assert_eq!(rows_changed(&rig, cx), [("a.rs".into(), false, true)]);
    assert!(banners(&rig, cx).is_empty());

    head_moves(&rig, cx);

    let banners = banners(&rig, cx);
    assert_eq!(banners.len(), 1);
    assert_eq!(banners[0].kind, BannerKind::HeadMoved);
    assert_eq!(
        banners[0].text,
        "The head moved from a1b2c3d to b1b2c3d: 1 file changed."
    );
    assert_eq!(
        rows_changed(&rig, cx),
        [("a.rs".into(), true, false)],
        "the file is marked changed and lost its viewed mark"
    );
}

#[gpui::test]
async fn a_second_head_move_keeps_the_first_marks_and_the_first_old_sha(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;
    install_source(
        &rig.diff,
        vec![("a.rs", pair(BASE_TEXT, HEAD_TEXT))],
        &[],
        cx,
    );
    let third = "c1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    let mut data = moved_data();
    data.files.push(modified("b.rs"));
    // An open note editor keeps the rebuild pending, so the first move is still unbuilt.
    select_row(&rig.diff, 3, cx);
    press("ctrl-c r a", cx);
    cx.simulate_input("half-even");

    head_moves(&rig, cx);
    head_moves_with(&rig, data, NEW_HEAD, third, &["b.rs"], cx);

    let banners = banners(&rig, cx);
    assert_eq!(banners.len(), 1);
    assert_eq!(
        banners[0].text,
        "The head moved from a1b2c3d to c1b2c3d: 2 files changed. The diff updates when you close the editor."
    );
    let changed: Vec<String> = rows_changed(&rig, cx)
        .into_iter()
        .filter(|(_, changed, _)| *changed)
        .map(|(path, _, _)| path)
        .collect();
    assert_eq!(changed, ["a.rs", "b.rs"]);
}

#[gpui::test]
async fn a_head_move_after_a_rebuild_replaces_the_marks_and_the_old_sha(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;
    install_source(
        &rig.diff,
        vec![("a.rs", pair(BASE_TEXT, HEAD_TEXT))],
        &[],
        cx,
    );
    let third = "c1b2c3d4e5f60718293a4b5c6d7e8f9012345678";
    let mut data = moved_data();
    data.files.push(modified("b.rs"));

    // No editor is open, so the first move is rebuilt at once.
    head_moves(&rig, cx);
    assert!(!rig.view.read_with(cx, |view, cx| view.rebuild_waiting(cx)));
    rig.view.update(cx, |view, cx| {
        view.file_list()
            .update(cx, |list, cx| list.set_viewed("a.rs", true, cx))
    });
    head_moves_with(&rig, data, NEW_HEAD, third, &["b.rs"], cx);

    let banners = banners(&rig, cx);
    assert_eq!(banners.len(), 1);
    assert_eq!(
        banners[0].text,
        "The head moved from b1b2c3d to c1b2c3d: 1 file changed."
    );
    assert_eq!(
        rows_changed(&rig, cx),
        [("a.rs".into(), false, true), ("b.rs".into(), true, false)],
        "only the second move's file is marked, the viewed mark of the other stays"
    );
}

#[gpui::test]
async fn a_rebuild_without_the_open_file_drops_its_stale_diff(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;
    install_source(
        &rig.diff,
        vec![("a.rs", pair(BASE_TEXT, HEAD_TEXT))],
        &[],
        cx,
    );
    assert_eq!(
        rig.diff
            .read_with(cx, |diff, _| diff.path().map(str::to_string)),
        Some("a.rs".to_string())
    );
    let mut data = moved_data();
    data.files.clear();

    head_moves_with(&rig, data, HEAD, NEW_HEAD, &["a.rs"], cx);

    assert_eq!(
        rig.diff
            .read_with(cx, |diff, _| diff.path().map(str::to_string)),
        None,
        "the file left the list, its diff is gone"
    );
}

#[gpui::test]
async fn without_an_editor_the_diff_is_rebuilt_at_once(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;
    let reads = install_source(
        &rig.diff,
        vec![("a.rs", pair(BASE_TEXT, HEAD_TEXT))],
        &[],
        cx,
    );

    head_moves(&rig, cx);

    assert_eq!(*reads.borrow(), ["a.rs"], "the open file was read again");
    assert!(!rig.view.read_with(cx, |view, cx| view.rebuild_waiting(cx)));
}

#[gpui::test]
async fn an_open_note_editor_defers_the_rebuild_until_it_closes(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;
    let reads = install_source(
        &rig.diff,
        vec![("a.rs", pair(BASE_TEXT, HEAD_TEXT))],
        &[],
        cx,
    );
    select_row(&rig.diff, 3, cx);
    press("ctrl-c r a", cx);
    cx.simulate_input("half-even");

    head_moves(&rig, cx);

    assert!(
        reads.borrow().is_empty(),
        "the diff is not rebuilt under the editor"
    );
    rig.diff.read_with(cx, |diff, cx| {
        let input = diff.note_input().expect("the editor is still open");
        assert_eq!(
            input.read(cx).text(cx),
            "half-even",
            "the typed text is intact"
        );
    });
    assert!(rig.view.read_with(cx, |view, cx| view.rebuild_waiting(cx)));
    let banners = banners(&rig, cx);
    assert_eq!(banners.len(), 1);
    assert!(
        banners[0]
            .text
            .ends_with("The diff updates when you close the editor."),
        "{}",
        banners[0].text
    );

    press("ctrl-c ctrl-k", cx);

    assert_eq!(
        *reads.borrow(),
        ["a.rs"],
        "the rebuild ran once the editor closed"
    );
    assert!(!rig.view.read_with(cx, |view, cx| view.rebuild_waiting(cx)));
    assert!(!banners_text(&rig, cx).contains("close the editor"));
}

fn banners_text(rig: &Rig, cx: &mut VisualTestContext) -> String {
    banners(rig, cx)
        .into_iter()
        .map(|banner| banner.text)
        .collect::<Vec<_>>()
        .join("\n")
}

#[gpui::test]
async fn missing_and_logged_out_show_their_fix_and_notes_still_save(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;

    set_status(GhStatus::Missing, cx);
    let missing = banners(&rig, cx);
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].kind, BannerKind::Cli);
    assert!(
        missing[0]
            .text
            .contains("Install the GitHub CLI, then run `gh auth login`"),
        "{}",
        missing[0].text
    );

    set_status(GhStatus::LoggedOut, cx);
    let logged_out = banners(&rig, cx);
    assert_eq!(logged_out.len(), 1);
    assert_eq!(logged_out[0].kind, BannerKind::Cli);
    assert!(
        logged_out[0].text.contains("Run `gh auth login`"),
        "{}",
        logged_out[0].text
    );
    assert!(
        not_ready_reason(GhStatus::LoggedOut)
            .unwrap()
            .contains("Run `gh auth login`"),
        "a write is refused with the fix"
    );

    // A local note is written all the same.
    select_row(&rig.diff, 3, cx);
    press("ctrl-c r a", cx);
    cx.simulate_input("still saved");
    press("ctrl-c ctrl-c", cx);
    let doc = disk(&rig).await;
    assert_eq!(doc.notes().len(), 1);
    assert_eq!(doc.notes()[0].body(), "still saved");

    set_status(GhStatus::Ready, cx);
    assert!(
        banners(&rig, cx).is_empty(),
        "a working CLI shows no banner"
    );
}

#[gpui::test]
async fn offline_shows_the_time_of_the_cache_and_posting_is_off(cx: &mut TestAppContext) {
    let (rig, cx) = rig(&notes_text(&[]), cx).await;

    set_status(GhStatus::Offline, cx);
    rig.session.update(cx, |session, cx| {
        session.set_problem_for_test(RefreshProblem::Offline, cx)
    });
    cx.run_until_parked();

    let banners = banners(&rig, cx);
    assert_eq!(banners.len(), 1, "one banner for both");
    assert_eq!(banners[0].kind, BannerKind::Offline);
    let as_of = time_of_day(SystemTime::UNIX_EPOCH + Duration::from_secs(FETCHED));
    assert!(
        banners[0].text.contains(&format!("as of {as_of}")),
        "{}",
        banners[0].text
    );
    assert!(
        banners[0].text.contains("Posting is off"),
        "{}",
        banners[0].text
    );
    assert!(
        not_ready_reason(GhStatus::Offline)
            .unwrap()
            .contains("GitHub is unreachable"),
        "a write is refused while offline"
    );
}
