//! Tests of the Notion token row of the settings editor. The token is never printed.

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use bongos_notion_model::NotionApi;
use bongos_notion_model::fake::FakeNotion;
use bongos_settings_editor::EditorFile;
use credentials_provider::CredentialsProvider;
use fs::{FakeFs, Fs as _};
use gpui::{
    AppContext as _, AsyncApp, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext,
};
use serde_json::json;
use settings::SettingsStore;
use workspace::Workspace;

use crate::actions_tests::workspace_with_actions;
use crate::settings_rows::{TOKEN_NOT_SET, TOKEN_SET, TokenRow};
use crate::token::{
    CREDENTIAL_URL, SetTokenModal, Token, install_client_factory, install_credentials_provider,
};

const SETTINGS: &str = "// my settings\n{\n  \"ui_font_size\": 15,\n}\n";
const SECRET: &str = "ntn_TESTSECRET0123456789abcdef";

#[derive(Default)]
struct TestCredentials {
    stored: Mutex<HashMap<String, Vec<u8>>>,
    fail_writes: AtomicBool,
}

impl TestCredentials {
    fn is_stored(&self) -> bool {
        self.stored.lock().unwrap().contains_key(CREDENTIAL_URL)
    }
}

type Local<'a, T> = Pin<Box<dyn Future<Output = anyhow::Result<T>> + 'a>>;

impl CredentialsProvider for TestCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Local<'a, Option<(String, Vec<u8>)>> {
        Box::pin(async move {
            Ok(self
                .stored
                .lock()
                .unwrap()
                .get(url)
                .map(|bytes| ("bongos".to_string(), bytes.clone())))
        })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Local<'a, ()> {
        Box::pin(async move {
            if self.fail_writes.load(Ordering::SeqCst) {
                anyhow::bail!("the keychain is locked");
            }
            self.stored
                .lock()
                .unwrap()
                .insert(url.to_string(), password.to_vec());
            Ok(())
        })
    }

    fn delete_credentials<'a>(&'a self, url: &'a str, _: &'a AsyncApp) -> Local<'a, ()> {
        Box::pin(async move {
            self.stored.lock().unwrap().remove(url);
            Ok(())
        })
    }
}

struct Fixture {
    workspace: Entity<Workspace>,
    credentials: Arc<TestCredentials>,
}

async fn fixture(cx: &mut TestAppContext) -> (Fixture, &mut VisualTestContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    let credentials = Arc::new(TestCredentials::default());
    let fake = FakeNotion::new();
    cx.update(|_, cx| {
        install_credentials_provider(credentials.clone(), cx);
        install_client_factory(
            Arc::new(move |_: &Token| Arc::new(fake.clone()) as Arc<dyn NotionApi>),
            cx,
        );
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notion.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    (
        Fixture {
            workspace,
            credentials,
        },
        cx,
    )
}

fn open_row(fixture: &Fixture, cx: &mut VisualTestContext) -> Entity<TokenRow> {
    fixture
        .workspace
        .update_in(cx, |_, window, cx| cx.new(|cx| TokenRow::new(window, cx)))
}

fn lines(row: &Entity<TokenRow>, cx: &mut VisualTestContext) -> Vec<String> {
    row.read_with(cx, |row, cx| {
        row.lines(cx).iter().map(|line| line.to_string()).collect()
    })
}

fn status(row: &Entity<TokenRow>, cx: &mut VisualTestContext) -> String {
    lines(row, cx)[1].clone()
}

/// Presses "Set token", types `text` into the modal and confirms it.
fn set_token(fixture: &Fixture, row: &Entity<TokenRow>, text: &str, cx: &mut VisualTestContext) {
    row.update_in(cx, |row, window, cx| row.set_token(window, cx));
    cx.run_until_parked();
    let modal = fixture
        .workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<SetTokenModal>(cx)
        })
        .expect("the token modal is open");
    let editor = modal.read_with(cx, |modal, _| modal.editor().clone());
    editor.update_in(cx, |editor, window, cx| editor.set_text(text, window, cx));
    cx.dispatch_action(menu::Confirm);
    cx.run_until_parked();
}

fn clear_token(row: &Entity<TokenRow>, cx: &mut VisualTestContext) {
    row.update_in(cx, |row, window, cx| row.clear_token(window, cx));
    cx.run_until_parked();
}

#[gpui::test]
async fn the_row_follows_set_token_and_clear_token(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let row = open_row(&fixture, cx);
    let redraws = Arc::new(AtomicUsize::new(0));
    let counter = redraws.clone();
    let _redraw = cx.update(|_, cx| {
        cx.observe(&row, move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    });
    assert_eq!(status(&row, cx), TOKEN_NOT_SET);

    // Clearing with no token stored does nothing harmful.
    clear_token(&row, cx);
    assert_eq!(status(&row, cx), TOKEN_NOT_SET);
    assert!(!fixture.credentials.is_stored());

    let before = redraws.load(Ordering::SeqCst);
    set_token(&fixture, &row, SECRET, cx);
    assert!(fixture.credentials.is_stored());
    assert_eq!(status(&row, cx), TOKEN_SET);
    assert!(
        redraws.load(Ordering::SeqCst) > before,
        "the row redraws when the action finishes"
    );

    let before = redraws.load(Ordering::SeqCst);
    clear_token(&row, cx);
    assert!(!fixture.credentials.is_stored());
    assert_eq!(status(&row, cx), TOKEN_NOT_SET);
    assert!(redraws.load(Ordering::SeqCst) > before);
}

#[gpui::test]
async fn the_token_never_appears_in_the_row(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    let row = open_row(&fixture, cx);
    let shown = |cx: &mut VisualTestContext| lines(&row, cx).join("\n");
    assert!(!shown(cx).contains(SECRET));
    set_token(&fixture, &row, SECRET, cx);
    assert!(fixture.credentials.is_stored());
    let text = shown(cx);
    assert!(!text.contains(SECRET), "the row shows the token");
    assert!(text.contains(TOKEN_SET));
    clear_token(&row, cx);
    assert!(!shown(cx).contains(SECRET));
}

#[gpui::test]
async fn setting_and_clearing_leave_the_settings_file_and_the_editor_untouched(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(cx.executor());
    let path = Path::new("/config/settings.json");
    fs.insert_tree("/config", json!({ "settings.json": SETTINGS }))
        .await;
    let (fixture, cx) = fixture(cx).await;
    let file = cx.update(|_, cx| EditorFile::shared(path, cx));
    let load = file.update(cx, |file, cx| file.reload(fs.clone(), cx));
    load.await;
    cx.run_until_parked();

    let row = open_row(&fixture, cx);
    set_token(&fixture, &row, SECRET, cx);
    assert_eq!(status(&row, cx), TOKEN_SET);
    clear_token(&row, cx);
    assert_eq!(status(&row, cx), TOKEN_NOT_SET);

    assert_eq!(fs.load(path).await.unwrap(), SETTINGS);
    file.read_with(cx, |file, _| {
        assert!(file.loaded);
        assert_eq!(file.draft.base, SETTINGS);
        assert!(file.draft.staged.is_empty(), "no unsaved changes");
    });
}

#[gpui::test]
async fn a_failing_credentials_store_keeps_the_row_unset_and_the_settings_file_untouched(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(cx.executor());
    let path = Path::new("/config/settings.json");
    fs.insert_tree("/config", json!({ "settings.json": SETTINGS }))
        .await;
    let (fixture, cx) = fixture(cx).await;
    let file = cx.update(|_, cx| EditorFile::shared(path, cx));
    let load = file.update(cx, |file, cx| file.reload(fs.clone(), cx));
    load.await;
    cx.run_until_parked();
    fixture
        .credentials
        .fail_writes
        .store(true, Ordering::SeqCst);

    let row = open_row(&fixture, cx);
    set_token(&fixture, &row, SECRET, cx);

    assert_eq!(status(&row, cx), TOKEN_NOT_SET);
    assert!(!fixture.credentials.is_stored());
    assert!(!lines(&row, cx).join("\n").contains(SECRET));
    assert_eq!(fs.load(path).await.unwrap(), SETTINGS);
    file.read_with(cx, |file, _| {
        assert!(file.loaded);
        assert_eq!(file.draft.base, SETTINGS);
        assert!(file.draft.staged.is_empty(), "no unsaved changes");
    });
}

#[gpui::test]
async fn the_row_redraws_when_a_toast_hook_consumes_the_toasts(cx: &mut TestAppContext) {
    let (fixture, cx) = fixture(cx).await;
    // The minibuffer takes every toast, so the workspace never redraws for one.
    cx.update(|_, cx| {
        cx.default_global::<workspace::MinibufferRouting>()
            .set_toast_hook(Some(std::rc::Rc::new(|_, _, _| true)));
    });
    let row = open_row(&fixture, cx);
    let redraws = Arc::new(AtomicUsize::new(0));
    let counter = redraws.clone();
    let _redraw = cx.update(|_, cx| {
        cx.observe(&row, move |_, _| {
            counter.fetch_add(1, Ordering::SeqCst);
        })
    });
    assert_eq!(status(&row, cx), TOKEN_NOT_SET);

    let before = redraws.load(Ordering::SeqCst);
    set_token(&fixture, &row, SECRET, cx);
    assert!(fixture.credentials.is_stored());
    assert_eq!(status(&row, cx), TOKEN_SET);
    assert!(redraws.load(Ordering::SeqCst) > before, "redraws after set");

    let before = redraws.load(Ordering::SeqCst);
    clear_token(&row, cx);
    assert_eq!(status(&row, cx), TOKEN_NOT_SET);
    assert!(
        redraws.load(Ordering::SeqCst) > before,
        "redraws after clear"
    );
}
