//! Tests of re-pulling a note that has local edits: the question, the merge, what the sidecar
//! says afterwards and what a failure or a concurrent save leaves alone.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use bongos_minibuffer::SessionView;
use bongos_notion_model::fake::FakeNotion;
use bongos_notion_model::snapshot::{pending_path, sidecar_path};
use bongos_notion_model::{
    ApiError, BaseBlock, BlockId, Op, PageId, has_local_edits, lossy_ids, match_blocks, parse, plan,
};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;
use zed_actions::minibuffer;

use crate::pull_tests::{Gate, Scene, Wrapped, link_text, paragraph, read, scene, seed, sidecar};

/// A scene with `spec.md` pulled from a page `Spec` holding `Alpha` and `Beta`.
async fn pulled(cx: &mut TestAppContext) -> (Scene, PageId, PathBuf) {
    let fake = FakeNotion::new();
    let page = seed(&fake, "Spec", &["Alpha", "Beta"]);
    let mut scene = scene(
        cx,
        true,
        fake,
        &[(
            "notes/spec.link.toml",
            link_text(&page.url(), "Spec", "page", false),
        )],
    )
    .await;
    scene.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![
                    crate::PULL_HOST.to_string(),
                    crate::CONFIRM_HOST.to_string(),
                ]);
            });
        });
    });
    let link = scene.notes().join("spec.link.toml");
    assert_eq!(
        scene.pull_and_say(&link).await,
        "Pulled \"Spec\" into spec.md"
    );
    let note = scene.notes().join("spec.md");
    (scene, page, note)
}

fn edit_remote(scene: &Scene, page: &PageId, index: usize, text: &str) {
    let id = scene.fake.child_ids(&BlockId::from(page))[index].clone();
    // The fake applies the change when the request is made.
    drop(bongos_notion_model::NotionApi::update(
        &scene.fake,
        &id,
        paragraph(text),
    ));
}

impl Scene {
    /// Pulls `note`, waits for the merge question and checks its words.
    async fn pull_until_asked(&mut self, note: &std::path::Path) {
        self.pull(note);
        self.wait_prompt().await;
        let prompt = self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .active_modal::<SessionView>(cx)
                .map(|view| view.read(cx).prompt_text().to_string())
        });
        let prompt = prompt.expect("the question is open");
        assert!(
            prompt.contains("Merge the Notion changes into your edits of \"Spec\"?"),
            "{prompt:?}"
        );
    }

    fn answer(&mut self, text: &str) {
        self.cx.simulate_input(text);
        self.cx.dispatch_action(minibuffer::Confirm);
        self.cx.run_until_parked();
    }

    async fn merge_and_say(&mut self, note: &std::path::Path) -> String {
        let seen = self.messages().len();
        self.pull_until_asked(note).await;
        self.answer("yes");
        self.wait_message_after(seen).await
    }
}

#[gpui::test]
async fn answering_no_writes_nothing_and_asks_notion_nothing(cx: &mut TestAppContext) {
    let (mut scene, page, note) = pulled(cx).await;
    edit_remote(&scene, &page, 1, "Beta remote");
    fs::write(&note, "# Spec\n\nAlpha local\n\nBeta\n").unwrap();
    let (file, side) = (
        fs::read(&note).unwrap(),
        fs::read(sidecar_path(&note)).unwrap(),
    );
    let calls = scene.fake.calls().len();

    let seen = scene.messages().len();
    scene.pull_until_asked(&note).await;
    scene.answer("no");
    let message = scene.wait_message_after(seen).await;

    assert_eq!(message, "Not pulling; \"Spec\" is unchanged.");
    assert_eq!(fs::read(&note).unwrap(), file);
    assert_eq!(fs::read(sidecar_path(&note)).unwrap(), side);
    assert!(!pending_path(&sidecar_path(&note)).exists());
    assert_eq!(scene.fake.calls().len(), calls, "nothing was requested");
}

#[gpui::test]
async fn a_remote_edit_of_another_block_merges_and_the_next_push_sends_only_the_local_edit(
    cx: &mut TestAppContext,
) {
    let (mut scene, page, note) = pulled(cx).await;
    edit_remote(&scene, &page, 1, "Beta remote");
    fs::write(&note, "# Spec\n\nAlpha local\n\nBeta\n").unwrap();

    let message = scene.merge_and_say(&note).await;

    assert_eq!(
        message,
        "Merged \"Spec\" into spec.md: 1 block merged, 0 conflicts"
    );
    let merged = read(&note);
    assert_eq!(merged, "# Spec\n\nAlpha local\n\nBeta remote\n");
    let snapshot = sidecar(&note);
    assert!(
        has_local_edits(&merged, &snapshot),
        "the local edit is unpushed"
    );
    let base = BaseBlock::tree(&snapshot);
    let local = parse::document(&merged).blocks;
    let alignment = match_blocks(&base, &local);
    let push = plan(None, &base, &local, &alignment, &lossy_ids(&snapshot)).unwrap();
    let alpha = scene.fake.child_ids(&BlockId::from(&page))[0].clone();
    assert_eq!(push.ops.len(), 1, "{:?}", push.ops);
    assert!(matches!(&push.ops[0], Op::Update(id, _) if *id == alpha));
    assert!(!pending_path(&sidecar_path(&note)).exists());
}

#[gpui::test]
async fn the_same_block_edited_both_ways_is_a_conflict_between_markers(cx: &mut TestAppContext) {
    let (mut scene, page, note) = pulled(cx).await;
    edit_remote(&scene, &page, 0, "Alpha remote");
    fs::write(&note, "# Spec\n\nAlpha local\n\nBeta\n").unwrap();

    let message = scene.merge_and_say(&note).await;

    assert_eq!(
        message,
        "Merged \"Spec\" into spec.md: 0 blocks merged, 1 conflict; resolve the <<<<<<< local \
         markers before pushing"
    );
    assert_eq!(
        read(&note),
        "# Spec\n\n<<<<<<< local\nAlpha local\n=======\nAlpha remote\n>>>>>>> notion\n\nBeta\n"
    );
}

#[gpui::test]
async fn a_local_edit_notion_already_has_merges_without_a_conflict(cx: &mut TestAppContext) {
    let (mut scene, page, note) = pulled(cx).await;
    // A push sent the edit but died before it recorded it: the sidecar is the old one.
    edit_remote(&scene, &page, 0, "Alpha edited");
    fs::write(&note, "# Spec\n\nAlpha edited\n\nBeta\n").unwrap();

    let message = scene.merge_and_say(&note).await;

    assert_eq!(
        message,
        "Merged \"Spec\" into spec.md: 1 block merged, 0 conflicts"
    );
    assert_eq!(read(&note), "# Spec\n\nAlpha edited\n\nBeta\n");
}

#[gpui::test]
async fn a_fetch_failure_after_yes_writes_nothing(cx: &mut TestAppContext) {
    let (mut scene, _page, note) = pulled(cx).await;
    fs::write(&note, "# Spec\n\nAlpha local\n\nBeta\n").unwrap();
    let (file, side) = (
        fs::read(&note).unwrap(),
        fs::read(sidecar_path(&note)).unwrap(),
    );
    scene
        .fake
        .fail_next(ApiError::Network("connection reset".into()));

    let message = scene.merge_and_say(&note).await;

    assert!(!message.starts_with("Merged"), "{message}");
    assert_eq!(fs::read(&note).unwrap(), file);
    assert_eq!(fs::read(sidecar_path(&note)).unwrap(), side);
    assert!(!pending_path(&sidecar_path(&note)).exists());
}

#[gpui::test]
async fn a_note_saved_during_the_fetch_is_not_overwritten(cx: &mut TestAppContext) {
    let (mut scene, page, note) = pulled(cx).await;
    edit_remote(&scene, &page, 1, "Beta remote");
    fs::write(&note, "# Spec\n\nAlpha local\n\nBeta\n").unwrap();
    let side = fs::read(sidecar_path(&note)).unwrap();
    let (gate, opener) = Gate::new();
    scene.use_api(Arc::new(Wrapped::gated(scene.fake.clone(), gate.clone())));

    let seen = scene.messages().len();
    scene.pull_until_asked(&note).await;
    scene.answer("yes");
    crate::pull_tests::wait_until(&mut scene.cx, "the fetch to start", move |_| gate.waiting())
        .await;
    fs::write(&note, "# Spec\n\nAlpha local\n\nBeta saved meanwhile\n").unwrap();
    opener.send(()).unwrap();

    assert_eq!(
        scene.wait_message_after(seen).await,
        "\"Spec\" was edited while the page was being fetched; nothing was written. Pull again."
    );
    assert_eq!(
        read(&note),
        "# Spec\n\nAlpha local\n\nBeta saved meanwhile\n"
    );
    assert_eq!(fs::read(sidecar_path(&note)).unwrap(), side);
    assert!(!pending_path(&sidecar_path(&note)).exists());
}
