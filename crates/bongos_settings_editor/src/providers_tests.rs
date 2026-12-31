use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use credentials_provider::CredentialsProvider;
use gpui::{
    AnyView, App, AppContext as _, AsyncApp, Entity, FocusHandle, Modifiers, ParentElement as _,
    Render, Task, TestAppContext, VisualTestContext, Window,
};
use language_model::{
    ApiKeyState, AuthenticateError, ConfigurationViewTargetAgent, EnvVar, IconOrSvg, LanguageModel,
    LanguageModelProvider, LanguageModelProviderId, LanguageModelProviderName,
    LanguageModelProviderState, LanguageModelRegistry, ProviderConfigurationView,
};
use language_models::provider::api_compatible::{
    ApiCompatibleProviderConfigurationView, ApiCompatibleProviderSettings,
    ApiCompatibleProviderState,
};
use serde_json::Value;
use settings::KeymapFile;
use ui::{IconName, prelude::*};
use workspace::Workspace;

use crate::providers::{
    EMPTY_TEXT, NOT_SIGNED_IN, NOTE, SECTION, SIGNED_IN, anchor_of, cached_view_count,
    configure_focus, configure_selector, icon_selector, inline_selector, provider_rows,
    row_selector, state_selector,
};
use crate::view::Entry;
use crate::{HeaderModel, SettingsEditorView, open_at_path};

/// The settings file the editor starts from.
const SETTINGS_TEXT: &str = "{\n  // kept as written\n  \"ui_font_size\": 15\n}\n";

/// Keys kept in memory in place of the system credentials store.
#[derive(Default)]
struct MemoryCredentials(Mutex<HashMap<String, Vec<u8>>>, AtomicBool);

impl CredentialsProvider for MemoryCredentials {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        let found = self.0.lock().unwrap().get(url).cloned();
        Box::pin(async move { Ok(found.map(|key| ("Bearer".to_string(), key))) })
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a str,
        password: &'a [u8],
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        if self.1.load(Ordering::SeqCst) {
            return Box::pin(async move { Err(anyhow::anyhow!("the store is locked")) });
        }
        self.0
            .lock()
            .unwrap()
            .insert(url.to_string(), password.to_vec());
        Box::pin(async move { Ok(()) })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        _: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        if self.1.load(Ordering::SeqCst) {
            return Box::pin(async move { Err(anyhow::anyhow!("the store is locked")) });
        }
        self.0.lock().unwrap().remove(url);
        Box::pin(async move { Ok(()) })
    }
}

struct KeyState {
    api_key: ApiKeyState,
}

/// The view a test provider shows: a field that takes the focus by tab.
struct KeyView {
    anchor: &'static str,
    focus: FocusHandle,
    state: Entity<KeyState>,
}

impl Render for KeyView {
    fn render(&mut self, _: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
        let anchor = self.anchor;
        let text = if self.state.read(cx).api_key.has_key() {
            "key stored"
        } else {
            "no key"
        };
        div()
            .debug_selector(|| field_selector(anchor))
            .track_focus(&self.focus)
            .child(text)
    }
}

fn field_selector(anchor: &str) -> String {
    format!("TEST-KEY-FIELD:{anchor}")
}

/// A provider with one key, shown inline or behind "Configure".
struct TestProvider {
    id: LanguageModelProviderId,
    name: &'static str,
    sub_page: bool,
    state: Entity<KeyState>,
    credentials: Arc<MemoryCredentials>,
    views_made: AtomicUsize,
    fields: Mutex<Vec<FocusHandle>>,
    /// Shows the real OpenAI-compatible provider view instead of `KeyView`.
    real_view: bool,
    compatible: Mutex<Option<CompatibleParts>>,
}

/// What a test needs of the real compatible view: its state, and a handle around its page.
struct CompatibleParts {
    state: Entity<ApiCompatibleProviderState<CompatibleSettings>>,
    page: FocusHandle,
}

#[derive(Clone, Default, PartialEq)]
struct CompatibleSettings;

impl ApiCompatibleProviderSettings for CompatibleSettings {
    fn api_url(&self) -> &str {
        "https://compatible.test/v1?token=secret"
    }
}

fn compatible_settings<'a>(_: &'a str, _: &'a App) -> Option<&'a CompatibleSettings> {
    Some(&CompatibleSettings)
}

/// Holds the real view under a handle that is not a tab stop, so a test can ask whether the
/// focus is somewhere inside the page.
struct CompatiblePage {
    page: FocusHandle,
    inner: AnyView,
}

impl Render for CompatiblePage {
    fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div().track_focus(&self.page).child(self.inner.clone())
    }
}

impl TestProvider {
    fn new(id: &'static str, name: &'static str, sub_page: bool, cx: &mut App) -> Arc<Self> {
        Self::build(id, name, sub_page, false, cx)
    }

    /// A sub page provider whose page is the real OpenAI-compatible provider view.
    fn compatible(id: &'static str, name: &'static str, cx: &mut App) -> Arc<Self> {
        Self::build(id, name, true, true, cx)
    }

    fn build(
        id: &'static str,
        name: &'static str,
        sub_page: bool,
        real_view: bool,
        cx: &mut App,
    ) -> Arc<Self> {
        let url: SharedString = format!("https://keys.test/{id}").into();
        let env_var = EnvVar {
            name: "SETTINGS_EDITOR_TEST_KEY".into(),
            value: None,
        };
        let state = cx.new(|_| KeyState {
            api_key: ApiKeyState::new(url, env_var),
        });
        Arc::new(Self {
            id: LanguageModelProviderId(id.into()),
            name,
            sub_page,
            state,
            credentials: Arc::new(MemoryCredentials::default()),
            views_made: AtomicUsize::new(0),
            fields: Mutex::new(Vec::new()),
            real_view,
            compatible: Mutex::new(None),
        })
    }

    fn url(&self) -> SharedString {
        format!("https://keys.test/{}", self.id.0).into()
    }

    /// What the provider's view does when the user saves or clears a key.
    fn store_key(&self, key: Option<&str>, cx: &mut App) -> Task<Result<()>> {
        let credentials: Arc<dyn CredentialsProvider> = self.credentials.clone();
        let url = self.url();
        let key = key.map(str::to_string);
        self.state.update(cx, |state, cx| {
            state.api_key.store(
                url,
                key,
                |state: &mut KeyState| &mut state.api_key,
                credentials,
                cx,
            )
        })
    }

    fn make_view(&self, window: &mut Window, cx: &mut App) -> AnyView {
        self.views_made.fetch_add(1, Ordering::SeqCst);
        if self.real_view {
            let credentials: Arc<dyn CredentialsProvider> = self.credentials.clone();
            let state = ApiCompatibleProviderState::new(
                Arc::from(self.id.0.as_ref()),
                credentials,
                compatible_settings,
                cx,
            );
            let inner = cx.new(|cx| {
                ApiCompatibleProviderConfigurationView::new(
                    state.clone(),
                    "OpenAI",
                    "sk-compatible",
                    window,
                    cx,
                )
            });
            let page = cx.focus_handle();
            *self.compatible.lock().unwrap() = Some(CompatibleParts {
                state,
                page: page.clone(),
            });
            return cx
                .new(|_| CompatiblePage {
                    page,
                    inner: inner.into(),
                })
                .into();
        }
        let state = self.state.clone();
        let anchor = anchor_of(&self.id);
        let view = cx.new(|cx| KeyView {
            anchor,
            focus: cx.focus_handle().tab_stop(true),
            state,
        });
        self.fields
            .lock()
            .unwrap()
            .push(view.read(cx).focus.clone());
        view.into()
    }
}

impl LanguageModelProviderState for TestProvider {
    type ObservableEntity = KeyState;

    fn observable_entity(&self) -> Option<Entity<KeyState>> {
        Some(self.state.clone())
    }
}

impl LanguageModelProvider for TestProvider {
    fn id(&self) -> LanguageModelProviderId {
        self.id.clone()
    }

    fn name(&self) -> LanguageModelProviderName {
        LanguageModelProviderName(self.name.into())
    }

    fn icon(&self) -> IconOrSvg {
        IconOrSvg::Icon(IconName::Check)
    }

    fn default_model(&self, _: &App) -> Option<Arc<dyn LanguageModel>> {
        None
    }

    fn default_fast_model(&self, _: &App) -> Option<Arc<dyn LanguageModel>> {
        None
    }

    fn provided_models(&self, _: &App) -> Vec<Arc<dyn LanguageModel>> {
        Vec::new()
    }

    fn is_authenticated(&self, cx: &App) -> bool {
        self.state.read(cx).api_key.has_key()
    }

    fn authenticate(&self, _: &mut App) -> Task<Result<(), AuthenticateError>> {
        Task::ready(Ok(()))
    }

    fn configuration_view(
        &self,
        _: ConfigurationViewTargetAgent,
        window: &mut Window,
        cx: &mut App,
    ) -> AnyView {
        self.make_view(window, cx)
    }

    fn configuration_view_v2(
        &self,
        target_agent: ConfigurationViewTargetAgent,
        window: &mut Window,
        cx: &mut App,
    ) -> ProviderConfigurationView {
        assert!(target_agent == ConfigurationViewTargetAgent::ZedAgent);
        let view = self.make_view(window, cx);
        if self.sub_page {
            ProviderConfigurationView::SubPage(view)
        } else {
            ProviderConfigurationView::Inline(view)
        }
    }

    fn reset_credentials(&self, cx: &mut App) -> Task<Result<()>> {
        self.store_key(None, cx)
    }
}

/// Opens the editor over the small test schema, with a settings file on a `FakeFs` and the
/// registry holding `providers`, and draws it once.
async fn open_editor<'a>(
    providers: &[(&'static str, &'static str, bool)],
    cx: &'a mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<SettingsEditorView>,
    Vec<Arc<TestProvider>>,
    &'a mut VisualTestContext,
) {
    let (workspace, cx) = crate::tests::workspace_with_actions(cx).await;
    let fs = workspace.read_with(cx, |workspace, cx| {
        workspace.project().read(cx).fs().as_fake()
    });
    let path = paths::settings_file().clone();
    fs::Fs::create_dir(fs.as_ref(), path.parent().unwrap())
        .await
        .unwrap();
    fs.insert_file(&path, SETTINGS_TEXT.as_bytes().to_vec())
        .await;
    let providers = cx.update(|_, cx| {
        language_model::init(cx);
        // Registers the editor factory the real key field's input needs.
        editor::init(cx);
        let providers: Vec<Arc<TestProvider>> = providers
            .iter()
            .map(|(id, name, sub_page)| TestProvider::new(id, name, *sub_page, cx))
            .collect();
        for provider in &providers {
            register(provider, cx);
        }
        providers
    });
    workspace.update_in(cx, |workspace, window, cx| {
        crate::view::open_or_focus(workspace, window, cx);
    });
    cx.run_until_parked();
    draw(cx);
    let view = workspace.read_with(cx, |workspace, cx| {
        workspace
            .item_of_type::<SettingsEditorView>(cx)
            .expect("the editor is open")
    });
    (workspace, view, providers, cx)
}

fn register(provider: &Arc<TestProvider>, cx: &mut App) {
    LanguageModelRegistry::global(cx).update(cx, |registry, cx| {
        registry.register_provider(provider.clone(), cx)
    });
}

fn unregister(provider: &Arc<TestProvider>, cx: &mut App) {
    LanguageModelRegistry::global(cx).update(cx, |registry, cx| {
        registry.unregister_provider(provider.id.clone(), cx)
    });
}

/// Draws every view of the window again, as a real frame does.
fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, _| window.refresh());
    cx.run_until_parked();
}

fn disk(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> String {
    let fs = workspace.read_with(cx, |workspace, cx| {
        workspace.project().read(cx).fs().as_fake()
    });
    String::from_utf8(fs.read_file_sync(paths::settings_file()).unwrap()).unwrap()
}

/// The anchors and labels of the rows of the Language Models section, in order.
fn section_rows(
    view: &Entity<SettingsEditorView>,
    cx: &mut VisualTestContext,
) -> Vec<(String, String)> {
    view.read_with(cx, |view, _| {
        let model = view.drawn_model();
        let section = model
            .extra_sections
            .iter()
            .position(|title| title == SECTION)
            .expect("the Language Models section is on the page");
        model
            .extras
            .iter()
            .filter(|extra| extra.place == crate::ExtraPlace::Section(section))
            .map(|extra| (extra.anchor.clone(), extra.label.clone()))
            .collect()
    })
}

/// The list index of the extra row anchored at `anchor`.
fn extra_index(
    view: &Entity<SettingsEditorView>,
    anchor: &str,
    cx: &mut VisualTestContext,
) -> usize {
    view.read_with(cx, |view, _| {
        view.entries_now()
            .iter()
            .position(|entry| match *entry {
                Entry::Extra(extra) => view.drawn_model().extras[extra].anchor == anchor,
                _ => false,
            })
            .unwrap_or_else(|| panic!("no extra row {anchor}"))
    })
}

fn row_focus(
    view: &Entity<SettingsEditorView>,
    anchor: &str,
    cx: &mut VisualTestContext,
) -> FocusHandle {
    let index = extra_index(view, anchor, cx);
    view.read_with(cx, |view, _| view.entry_focus(index))
        .expect("the row has a focus handle")
}

fn open_at(workspace: &Entity<Workspace>, path: &str, cx: &mut VisualTestContext) {
    workspace.update_in(cx, |workspace, window, cx| {
        open_at_path(workspace, path, window, cx)
    });
    draw(cx);
}

fn drawn(selector: &str, cx: &mut VisualTestContext) -> bool {
    cx.debug_bounds(Box::leak(selector.to_string().into_boxed_str()))
        .is_some()
}

fn bounds(selector: &str, cx: &mut VisualTestContext) -> gpui::Bounds<gpui::Pixels> {
    cx.debug_bounds(Box::leak(selector.to_string().into_boxed_str()))
        .unwrap_or_else(|| panic!("{selector} is drawn"))
}

#[gpui::test]
async fn each_visible_provider_has_a_row_with_its_icon_name_and_state(cx: &mut TestAppContext) {
    let (workspace, view, _providers, cx) = open_editor(
        &[("alpha", "Alpha AI", false), ("beta", "Beta AI", true)],
        cx,
    )
    .await;
    let alpha = anchor_of(&LanguageModelProviderId("alpha".into()));
    let beta = anchor_of(&LanguageModelProviderId("beta".into()));
    assert_eq!(alpha, "language_models.alpha");
    assert_eq!(
        section_rows(&view, cx),
        vec![
            ("language_models".to_string(), NOTE.to_string()),
            (alpha.to_string(), "Alpha AI".to_string()),
            (beta.to_string(), "Beta AI".to_string()),
        ]
    );
    let rows = cx.update(|_, cx| provider_rows(cx));
    assert_eq!(rows.len(), 2);
    for (row, name) in rows.iter().zip(["Alpha AI", "Beta AI"]) {
        assert_eq!(row.name.as_ref(), name);
        assert_eq!(row.icon, IconOrSvg::Icon(IconName::Check));
        assert_eq!(row.state_text(), NOT_SIGNED_IN);
    }
    for anchor in [alpha, beta] {
        // `OpenSettingsAt language_models.<id>` lands on the row.
        open_at(&workspace, anchor, cx);
        let handle = row_focus(&view, anchor, cx);
        assert!(
            cx.update(|window, _| handle.is_focused(window)),
            "{anchor} has the focus"
        );
        assert!(drawn(&row_selector(anchor), cx));
        assert!(drawn(&icon_selector(anchor), cx));
        assert!(drawn(&state_selector(anchor, NOT_SIGNED_IN), cx));
    }
    assert_eq!(
        view.read_with(cx, |view, _| view.missing_path().map(str::to_string)),
        None
    );
}

#[gpui::test]
async fn an_inline_view_renders_in_its_row_and_is_made_once(cx: &mut TestAppContext) {
    let (workspace, view, providers, cx) = open_editor(
        &[("alpha", "Alpha AI", false), ("beta", "Beta AI", true)],
        cx,
    )
    .await;
    let alpha = anchor_of(&providers[0].id);
    let beta = anchor_of(&providers[1].id);
    open_at(&workspace, alpha, cx);
    draw(cx);
    draw(cx);
    let row = bounds(&row_selector(alpha), cx);
    let inline = bounds(&inline_selector(alpha), cx);
    let field = bounds(&field_selector(alpha), cx);
    assert!(row.contains(&inline.center()), "{row:?} holds {inline:?}");
    assert!(row.contains(&field.center()), "{row:?} holds {field:?}");
    assert!(!drawn(&configure_selector(alpha), cx));
    open_at(&workspace, beta, cx);
    assert!(drawn(&configure_selector(beta), cx));
    assert!(!drawn(&inline_selector(beta), cx));
    for provider in &providers {
        assert_eq!(
            provider.views_made.load(Ordering::SeqCst),
            1,
            "one view for {}",
            provider.name
        );
    }
    let editor = view.entity_id();
    assert_eq!(cx.update(|_, cx| cached_view_count(editor, cx)), 2);
}

gpui::actions!(providers_tests, [QuitStandIn]);

/// Binds ctrl-g as the emacs keymap does, with the editor's own ctrl-g action replaced by one
/// this crate links.
fn bind_ctrl_g(cx: &mut App) {
    let keymap = if cfg!(target_os = "macos") {
        "keymaps/macos/emacs.json"
    } else {
        "keymaps/linux/emacs.json"
    };
    let sections: Vec<Value> = KeymapFile::asset_sections(keymap)
        .unwrap()
        .into_iter()
        .filter_map(|mut section| {
            let bindings = section.get_mut("bindings")?.as_object_mut()?;
            bindings.retain(|key, _| key == "ctrl-g");
            if bindings.is_empty() {
                return None;
            }
            let text = section
                .to_string()
                .replace("emacs::KeyboardQuit", "providers_tests::QuitStandIn");
            let section: Value = serde_json::from_str(&text).unwrap();
            let context = section.get("context").and_then(Value::as_str);
            matches!(
                context,
                None | Some("Editor") | Some("SettingsEditorSubPage > Editor")
            )
            .then_some(section)
        })
        .collect();
    let bindings = KeymapFile::load_asset_sections(keymap, sections, None, cx).unwrap();
    cx.bind_keys(bindings);
}

#[gpui::test]
async fn configure_opens_the_sub_page_and_ctrl_g_closes_it(cx: &mut TestAppContext) {
    let (workspace, view, providers, cx) = open_editor(&[("beta", "Beta AI", true)], cx).await;
    cx.update(|_, cx| bind_ctrl_g(cx));
    let beta = anchor_of(&providers[0].id);
    open_at(&workspace, beta, cx);
    let configure = bounds(&configure_selector(beta), cx);
    cx.simulate_click(configure.center(), Modifiers::none());
    cx.run_until_parked();
    draw(cx);
    assert!(view.read_with(cx, |view, _| view.has_sub_page()));
    assert!(
        drawn(&field_selector(beta), cx),
        "the provider's view is the page"
    );
    assert_eq!(providers[0].views_made.load(Ordering::SeqCst), 1);
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
    draw(cx);
    assert!(!view.read_with(cx, |view, _| view.has_sub_page()));
    let handle = row_focus(&view, beta, cx);
    assert!(
        cx.update(|window, cx| handle.contains_focused(window, cx)),
        "the provider's row has the focus again"
    );
}

#[gpui::test]
async fn tab_reaches_configure_and_the_inline_field(cx: &mut TestAppContext) {
    let (workspace, view, providers, cx) = open_editor(
        &[("alpha", "Alpha AI", false), ("beta", "Beta AI", true)],
        cx,
    )
    .await;
    let alpha = anchor_of(&providers[0].id);
    let beta = anchor_of(&providers[1].id);
    open_at(&workspace, alpha, cx);
    let editor = view.entity_id();
    let configure = cx
        .update(|_, cx| configure_focus(editor, beta, cx))
        .expect("the Configure button has a handle");
    let field = providers[0].fields.lock().unwrap()[0].clone();
    let (mut reached_configure, mut reached_field) = (false, false);
    for _ in 0..20 {
        cx.update(|window, cx| window.focus_next(cx));
        draw(cx);
        cx.update(|window, _| {
            reached_configure |= configure.is_focused(window);
            reached_field |= field.is_focused(window);
        });
    }
    assert!(reached_configure, "tab reached Configure");
    assert!(reached_field, "tab reached the inline field");
}

#[gpui::test]
async fn storing_a_key_signs_the_row_in_without_staging(cx: &mut TestAppContext) {
    let (workspace, view, providers, cx) = open_editor(&[("alpha", "Alpha AI", false)], cx).await;
    let alpha = anchor_of(&providers[0].id);
    open_at(&workspace, alpha, cx);
    assert!(drawn(&state_selector(alpha, NOT_SIGNED_IN), cx));
    let store = cx.update(|_, cx| providers[0].store_key(Some("secret"), cx));
    cx.run_until_parked();
    store.await.unwrap();
    draw(cx);
    assert!(drawn(&state_selector(alpha, SIGNED_IN), cx));
    assert!(!drawn(&state_selector(alpha, NOT_SIGNED_IN), cx));
    assert!(cx.update(|_, cx| provider_rows(cx))[0].signed_in);
    let file = view.read_with(cx, |view, _| view.file().clone());
    assert!(file.read_with(cx, |file, _| file.draft.staged.is_empty()));
    let header = cx.update(|_, cx| HeaderModel::of(file.read(cx), cx));
    assert_eq!(header, HeaderModel::default(), "no unsaved changes");
}

#[gpui::test]
async fn storing_and_resetting_a_key_leaves_the_settings_file_unchanged(cx: &mut TestAppContext) {
    let (workspace, view, providers, cx) = open_editor(&[("alpha", "Alpha AI", false)], cx).await;
    assert_eq!(disk(&workspace, cx), SETTINGS_TEXT);
    let file = view.read_with(cx, |view, _| view.file().clone());
    let base = file.read_with(cx, |file, _| file.draft.base.clone());
    let store = cx.update(|_, cx| providers[0].store_key(Some("secret"), cx));
    cx.run_until_parked();
    store.await.unwrap();
    draw(cx);
    assert!(
        providers[0]
            .credentials
            .0
            .lock()
            .unwrap()
            .contains_key(providers[0].url().as_ref()),
        "the key is in the credentials store"
    );
    let reset = cx.update(|_, cx| providers[0].reset_credentials(cx));
    cx.run_until_parked();
    reset.await.unwrap();
    draw(cx);
    assert!(!cx.update(|_, cx| provider_rows(cx))[0].signed_in);
    assert!(providers[0].credentials.0.lock().unwrap().is_empty());
    assert_eq!(disk(&workspace, cx), SETTINGS_TEXT);
    assert_eq!(file.read_with(cx, |file, _| file.draft.base.clone()), base);
    assert!(file.read_with(cx, |file, _| file.draft.staged.is_empty()));
}

#[gpui::test]
async fn a_failing_credentials_store_leaves_the_settings_file_and_the_draft_alone(
    cx: &mut TestAppContext,
) {
    let (workspace, view, providers, cx) = open_editor(&[("alpha", "Alpha AI", false)], cx).await;
    providers[0].credentials.1.store(true, Ordering::SeqCst);
    let file = view.read_with(cx, |view, _| view.file().clone());
    let base = file.read_with(cx, |file, _| file.draft.base.clone());
    let store = cx.update(|_, cx| providers[0].store_key(Some("secret"), cx));
    cx.run_until_parked();
    store.await.unwrap();
    draw(cx);
    assert!(
        providers[0].credentials.0.lock().unwrap().is_empty(),
        "nothing reached the credentials store"
    );
    assert_eq!(disk(&workspace, cx), SETTINGS_TEXT);
    assert_eq!(file.read_with(cx, |file, _| file.draft.base.clone()), base);
    assert!(file.read_with(cx, |file, _| file.draft.staged.is_empty()));
    let header = cx.update(|_, cx| HeaderModel::of(file.read(cx), cx));
    assert_eq!(header, HeaderModel::default(), "no unsaved changes");
    let reset = cx.update(|_, cx| providers[0].reset_credentials(cx));
    cx.run_until_parked();
    reset.await.unwrap();
    draw(cx);
    assert!(!cx.update(|_, cx| provider_rows(cx))[0].signed_in);
    assert_eq!(disk(&workspace, cx), SETTINGS_TEXT);
}

#[gpui::test]
async fn tab_reaches_the_real_key_field_and_then_the_reset_button(cx: &mut TestAppContext) {
    let (workspace, _view, _providers, cx) = open_editor(&[], cx).await;
    let compatible = cx.update(|_, cx| {
        let provider = TestProvider::compatible("compat", "Compat AI", cx);
        register(&provider, cx);
        provider
    });
    cx.run_until_parked();
    draw(cx);
    let anchor = anchor_of(&compatible.id);
    open_at(&workspace, anchor, cx);
    let configure = bounds(&configure_selector(anchor), cx);
    cx.simulate_click(configure.center(), Modifiers::none());
    cx.run_until_parked();
    draw(cx);
    let (state, page) = {
        let parts = compatible.compatible.lock().unwrap();
        let parts = parts.as_ref().expect("the real view was made");
        (parts.state.clone(), parts.page.clone())
    };
    let tab_into_page = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.blur());
        draw(cx);
        assert!(!cx.update(|window, cx| page.contains_focused(window, cx)));
        let mut reached = false;
        for _ in 0..20 {
            cx.update(|window, cx| window.focus_next(cx));
            draw(cx);
            reached |= cx.update(|window, cx| page.contains_focused(window, cx));
        }
        reached
    };
    assert!(tab_into_page(cx), "tab reached the key field");
    let stored =
        cx.update(|_, cx| state.update(cx, |state, cx| state.set_api_key(Some("k".into()), cx)));
    stored.await.unwrap();
    draw(cx);
    assert!(state.read_with(cx, |state, _| state.is_authenticated()));
    assert!(tab_into_page(cx), "tab reached the Reset API Key button");
}

#[gpui::test]
async fn a_provider_added_or_removed_updates_the_rows(cx: &mut TestAppContext) {
    let (_workspace, view, providers, cx) = open_editor(&[("alpha", "Alpha AI", false)], cx).await;
    let editor = view.entity_id();
    let gamma = cx.update(|_, cx| {
        let gamma = TestProvider::new("gamma", "Gamma AI", true, cx);
        register(&gamma, cx);
        gamma
    });
    cx.run_until_parked();
    draw(cx);
    let labels = |view: &Entity<SettingsEditorView>, cx: &mut VisualTestContext| {
        section_rows(view, cx)
            .into_iter()
            .map(|(_, label)| label)
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(&view, cx), vec![NOTE, "Alpha AI", "Gamma AI"]);
    cx.update(|_, cx| unregister(&providers[0], cx));
    cx.run_until_parked();
    draw(cx);
    assert_eq!(labels(&view, cx), vec![NOTE, "Gamma AI"]);
    assert_eq!(
        cx.update(|_, cx| cached_view_count(editor, cx)),
        1,
        "the removed provider's view is dropped"
    );
    cx.update(|_, cx| unregister(&gamma, cx));
    cx.run_until_parked();
    draw(cx);
    assert_eq!(labels(&view, cx), vec![NOTE, EMPTY_TEXT]);
}

#[gpui::test]
async fn the_section_opens_with_its_note_and_shows_the_empty_state(cx: &mut TestAppContext) {
    let (workspace, view, _providers, cx) = open_editor(&[], cx).await;
    assert_eq!(
        section_rows(&view, cx),
        vec![
            ("language_models".to_string(), NOTE.to_string()),
            ("language_models.none".to_string(), EMPTY_TEXT.to_string()),
        ]
    );
    open_at(&workspace, "language_models", cx);
    let note = extra_index(&view, "language_models", cx);
    let empty = extra_index(&view, "language_models.none", cx);
    let title = view.read_with(cx, |view, _| {
        view.entries_now()
            .iter()
            .position(|entry| matches!(entry, Entry::ExtraSectionTitle(_)))
            .expect("the section has a title")
    });
    assert_eq!(
        (note, empty),
        (title + 1, title + 2),
        "the note is the first line"
    );
    let drawn_items = view.read_with(cx, |view, _| view.drawn_items().to_vec());
    assert!(drawn_items.contains(&note) && drawn_items.contains(&empty));
    assert_eq!(
        NOTE,
        "Provider sign-in and keys take effect at once and are not staged; keys are kept in the system credentials store, not in the settings file."
    );
}
