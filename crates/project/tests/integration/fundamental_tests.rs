//! Tests of fundamental mode: a buffer made plain text that leaves its language
//! servers, keeps plain text through detection, and is saved as typed.

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use collections::HashSet;
use fs::{FakeFs, Fs as _};
use futures::StreamExt as _;
use gpui::{Entity, TestAppContext};
use language::{
    Buffer, FakeLspAdapter, Language, LanguageConfig, LanguageMatcher, LanguageName,
    LanguageRegistry,
};
use lsp::FakeLanguageServer;
use project::{
    Project,
    lsp_store::{FormatTrigger, LspFormatTarget, OpenLspBufferHandle},
};
use serde_json::json;
use util::path;

use crate::init_test;

fn kotlin_lang() -> Arc<Language> {
    Arc::new(Language::new(
        LanguageConfig {
            name: "Kotlin".into(),
            matcher: LanguageMatcher {
                path_suffixes: vec!["kt".to_string()],
                ..Default::default()
            },
            ..Default::default()
        },
        None,
    ))
}

struct Env {
    fs: Arc<FakeFs>,
    project: Entity<Project>,
    registry: Arc<LanguageRegistry>,
    buffer: Entity<Buffer>,
    _handle: OpenLspBufferHandle,
    server: FakeLanguageServer,
    format_calls: Arc<AtomicUsize>,
}

/// A project with `/dir/main.kt` (and `/dir/other.kt`) holding `text`, its
/// buffer open with a fake Kotlin server that formats and counts the calls.
async fn setup(text: &str, cx: &mut TestAppContext) -> Env {
    init_test(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/dir"), json!({ "main.kt": text, "other.kt": text }))
        .await;
    let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;
    let registry = project.read_with(cx, |project, _| project.languages().clone());
    registry.add(kotlin_lang());
    let mut fake_servers = registry.register_fake_lsp(
        "Kotlin",
        FakeLspAdapter {
            name: "fake-kotlin",
            capabilities: lsp::ServerCapabilities {
                document_formatting_provider: Some(lsp::OneOf::Left(true)),
                ..Default::default()
            },
            ..Default::default()
        },
    );
    let (buffer, handle) = project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/dir/main.kt"), cx)
        })
        .await
        .unwrap();
    let mut server = fake_servers.next().await.unwrap();
    let opened = server
        .receive_notification::<lsp::notification::DidOpenTextDocument>()
        .await;
    assert_eq!(opened.text_document.uri, main_uri());
    let format_calls = Arc::new(AtomicUsize::new(0));
    server.set_request_handler::<lsp::request::Formatting, _, _>({
        let format_calls = format_calls.clone();
        move |_, _| {
            format_calls.fetch_add(1, Ordering::SeqCst);
            async move { Ok(None) }
        }
    });
    cx.run_until_parked();
    Env {
        fs,
        project,
        registry,
        buffer,
        _handle: handle,
        server,
        format_calls,
    }
}

fn main_uri() -> lsp::Uri {
    lsp::Uri::from_file_path(path!("/dir/main.kt")).unwrap()
}

fn language_name(buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> Option<LanguageName> {
    buffer.read_with(cx, |buffer, _| {
        buffer.language().map(|language| language.name())
    })
}

fn is_fundamental(buffer: &Entity<Buffer>, cx: &mut TestAppContext) -> bool {
    buffer.read_with(cx, |buffer, _| buffer.is_fundamental())
}

fn server_count(env: &Env, cx: &mut TestAppContext) -> usize {
    let lsp_store = env.project.read_with(cx, |project, _| project.lsp_store());
    lsp_store.update(cx, |lsp_store, cx| {
        env.buffer.update(cx, |buffer, cx| {
            lsp_store
                .language_servers_for_local_buffer(buffer, cx)
                .len()
        })
    })
}

fn set_fundamental(env: &Env, on: bool, cx: &mut TestAppContext) {
    env.project.update(cx, |project, cx| {
        project.set_fundamental(&env.buffer, on, cx)
    });
    cx.run_until_parked();
}

async fn format(
    env: &Env,
    buffer: &Entity<Buffer>,
    trigger: FormatTrigger,
    cx: &mut TestAppContext,
) {
    env.project
        .update(cx, |project, cx| {
            project.format(
                HashSet::from_iter([buffer.clone()]),
                LspFormatTarget::Buffers,
                true,
                trigger,
                cx,
            )
        })
        .await
        .unwrap();
}

#[gpui::test]
async fn test_fundamental_sets_plain_text_and_closes_in_servers(cx: &mut TestAppContext) {
    let mut env = setup("fun main() {}\n", cx).await;
    assert_eq!(language_name(&env.buffer, cx), Some("Kotlin".into()));
    assert_eq!(server_count(&env, cx), 1);

    set_fundamental(&env, true, cx);
    let closed = env
        .server
        .receive_notification::<lsp::notification::DidCloseTextDocument>()
        .await;
    assert_eq!(closed.text_document.uri, main_uri());
    assert!(is_fundamental(&env.buffer, cx));
    assert_eq!(language_name(&env.buffer, cx), Some("Plain Text".into()));
    assert_eq!(server_count(&env, cx), 0);
}

#[gpui::test]
async fn test_detection_keeps_plain_text_while_fundamental(cx: &mut TestAppContext) {
    let env = setup("fun main() {}\n", cx).await;
    set_fundamental(&env, true, cx);

    // A file change detects the language again.
    env.fs
        .rename(
            path!("/dir/main.kt").as_ref(),
            path!("/dir/renamed.kt").as_ref(),
            Default::default(),
        )
        .await
        .unwrap();
    cx.run_until_parked();
    let path = env
        .buffer
        .read_with(cx, |buffer, cx| buffer.file().unwrap().full_path(cx));
    assert!(
        path.ends_with("renamed.kt"),
        "the rename reached the buffer: {path:?}"
    );
    assert!(is_fundamental(&env.buffer, cx));
    assert_eq!(language_name(&env.buffer, cx), Some("Plain Text".into()));
    assert_eq!(server_count(&env, cx), 0);

    // So does a new language in the registry, for every plain text buffer.
    env.registry.add(Arc::new(Language::new(
        LanguageConfig {
            name: "Other".into(),
            ..Default::default()
        },
        None,
    )));
    cx.run_until_parked();
    assert!(is_fundamental(&env.buffer, cx));
    assert_eq!(language_name(&env.buffer, cx), Some("Plain Text".into()));
    assert_eq!(server_count(&env, cx), 0);
}

#[gpui::test]
async fn test_registry_reload_keeps_plain_text_while_fundamental(cx: &mut TestAppContext) {
    let env = setup("fun main() {}\n", cx).await;
    set_fundamental(&env, true, cx);

    let before = env.registry.reload_count();
    env.registry.reload();
    cx.run_until_parked();
    assert!(env.registry.reload_count() > before);

    assert!(is_fundamental(&env.buffer, cx));
    assert_eq!(language_name(&env.buffer, cx), Some("Plain Text".into()));
    assert_eq!(server_count(&env, cx), 0);
}

#[gpui::test]
async fn test_save_of_fundamental_buffer_is_not_formatted(cx: &mut TestAppContext) {
    let env = setup("fun main() {}   ", cx).await;

    // A Kotlin buffer is formatted on save: trimmed, a final newline, the server asked.
    let (other, _other_handle) = env
        .project
        .update(cx, |project, cx| {
            project.open_local_buffer_with_lsp(path!("/dir/other.kt"), cx)
        })
        .await
        .unwrap();
    cx.run_until_parked();
    format(&env, &other, FormatTrigger::Save, cx).await;
    assert_eq!(
        other.read_with(cx, |buffer, _| buffer.text()),
        "fun main() {}\n"
    );
    assert_eq!(env.format_calls.load(Ordering::SeqCst), 1);

    // A fundamental buffer is saved as typed.
    set_fundamental(&env, true, cx);
    format(&env, &env.buffer, FormatTrigger::Save, cx).await;
    assert_eq!(
        env.buffer.read_with(cx, |buffer, _| buffer.text()),
        "fun main() {}   "
    );
    assert_eq!(env.format_calls.load(Ordering::SeqCst), 1);
    env.project
        .update(cx, |project, cx| {
            project.save_buffer(env.buffer.clone(), cx)
        })
        .await
        .unwrap();
    assert_eq!(
        env.fs.load(path!("/dir/main.kt").as_ref()).await.unwrap(),
        "fun main() {}   "
    );
}

#[gpui::test]
async fn test_manual_format_of_fundamental_buffer_still_formats(cx: &mut TestAppContext) {
    let env = setup("fun main() {}   ", cx).await;
    set_fundamental(&env, true, cx);

    format(&env, &env.buffer, FormatTrigger::Manual, cx).await;
    assert_eq!(
        env.buffer.read_with(cx, |buffer, _| buffer.text()),
        "fun main() {}\n"
    );
    assert!(is_fundamental(&env.buffer, cx));
}

#[gpui::test]
async fn test_fundamental_off_redetects_and_reregisters(cx: &mut TestAppContext) {
    let mut env = setup("fun main() {}\n", cx).await;
    set_fundamental(&env, true, cx);
    env.server
        .receive_notification::<lsp::notification::DidCloseTextDocument>()
        .await;

    set_fundamental(&env, false, cx);
    let opened = env
        .server
        .receive_notification::<lsp::notification::DidOpenTextDocument>()
        .await;
    assert_eq!(opened.text_document.uri, main_uri());
    assert!(!is_fundamental(&env.buffer, cx));
    assert_eq!(language_name(&env.buffer, cx), Some("Kotlin".into()));
    assert_eq!(server_count(&env, cx), 1);
}

#[gpui::test]
async fn test_set_language_for_buffer_clears_fundamental(cx: &mut TestAppContext) {
    let mut env = setup("fun main() {}\n", cx).await;
    set_fundamental(&env, true, cx);
    env.server
        .receive_notification::<lsp::notification::DidCloseTextDocument>()
        .await;

    // The language selector's call.
    let kotlin = kotlin_lang_from(&env).await;
    env.project.update(cx, |project, cx| {
        project.set_language_for_buffer(&env.buffer, kotlin, cx)
    });
    cx.run_until_parked();
    assert!(!is_fundamental(&env.buffer, cx));
    assert_eq!(language_name(&env.buffer, cx), Some("Kotlin".into()));
    let opened = env
        .server
        .receive_notification::<lsp::notification::DidOpenTextDocument>()
        .await;
    assert_eq!(opened.text_document.uri, main_uri());
    assert_eq!(server_count(&env, cx), 1);
}

/// The registry's loaded Kotlin language, as the language selector passes it.
async fn kotlin_lang_from(env: &Env) -> Arc<Language> {
    env.registry.language_for_name("Kotlin").await.unwrap()
}
