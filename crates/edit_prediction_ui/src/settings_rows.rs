//! Edit prediction provider rows of the settings editor: GitHub Copilot sign-in and one API key
//! row for each provider that takes a key. They share the key state entities the provider setup
//! page uses, and write through the credentials provider, never into the settings file.

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_settings_editor::{ExtraRow, Placement, register_extra};
use codestral::{codestral_api_key_state, codestral_api_url};
use credentials_provider::CredentialsProvider;
use edit_prediction::{
    ApiKeyState,
    mercury::{MERCURY_CREDENTIALS_URL, mercury_api_token},
    open_ai_compatible::{open_ai_compatible_api_token, open_ai_compatible_api_url},
};
use editor::Editor;
use gpui::{
    AnyElement, App, AsyncApp, Context, Entity, IntoElement, ParentElement as _, Render,
    SharedString, Styled as _, Subscription, Task, Window, div,
};
use ui::{ConfiguredApiCard, prelude::*};
use workspace::AppState;

/// The path of the setting of the active provider. Every row of this page follows its row.
const PROVIDER_ROW: &str = "edit_predictions.provider";
/// The anchor the toolbar button opens the editor at: the first row of the group.
pub(crate) const FIRST_ANCHOR: &str = "edit_predictions.providers";
pub(crate) const MERCURY_ANCHOR: &str = "edit_predictions.providers.mercury";
pub(crate) const CODESTRAL_ANCHOR: &str = "edit_predictions.providers.codestral";
pub(crate) const OPEN_AI_COMPATIBLE_ANCHOR: &str = "edit_predictions.providers.open_ai_compatible";

/// Placeholder of an empty key field.
pub(crate) const NO_KEY_TEXT: &str = "No key";

pub(crate) fn register(cx: &mut App) {
    register_extra(
        ExtraRow {
            anchor: FIRST_ANCHOR,
            placement: Placement::AfterRow(PROVIDER_ROW),
            label: "GitHub Copilot".into(),
            render: Rc::new(|window, cx| render_copilot(window, cx)),
        },
        cx,
    );
    register_key_row(
        MERCURY_ANCHOR,
        "Mercury",
        |cx| mercury_api_token(cx),
        |_| MERCURY_CREDENTIALS_URL,
        cx,
    );
    register_key_row(
        CODESTRAL_ANCHOR,
        "Codestral",
        |cx| codestral_api_key_state(cx),
        |cx| codestral_api_url(cx),
        cx,
    );
    register_key_row(
        OPEN_AI_COMPATIBLE_ANCHOR,
        "OpenAI Compatible",
        |cx| open_ai_compatible_api_token(cx),
        |cx| open_ai_compatible_api_url(cx),
        cx,
    );
}

fn register_key_row(
    anchor: &'static str,
    title: &'static str,
    key_state: fn(&mut App) -> Entity<ApiKeyState>,
    current_url: fn(&mut App) -> SharedString,
    cx: &mut App,
) {
    register_extra(
        ExtraRow {
            anchor,
            placement: Placement::AfterRow(PROVIDER_ROW),
            label: format!("{title} API key").into(),
            render: Rc::new(move |window, cx| {
                let row = window.use_keyed_state(anchor, cx, |window, cx| {
                    let credentials = zed_credentials_provider::global(cx);
                    let key_state = key_state(cx);
                    KeyRow::new(title, key_state, current_url, credentials, window, cx)
                });
                row.into_any_element()
            }),
        },
        cx,
    );
}

fn render_copilot(window: &mut Window, cx: &mut App) -> AnyElement {
    let view = window.use_keyed_state("edit-prediction-copilot-row", cx, |_, cx| {
        copilot_ui::ConfigurationView::new(
            move |cx| {
                let app_state = AppState::global(cx);
                copilot::GlobalCopilotAuth::try_get_or_init(app_state, cx)
                    .is_some_and(|copilot| copilot.0.read(cx).is_authenticated())
            },
            copilot_ui::ConfigurationMode::EditPrediction,
            cx,
        )
    });
    v_flex()
        .id("edit-prediction-copilot")
        .min_w_0()
        .gap_1p5()
        .child(Label::new("GitHub Copilot"))
        .child(view)
        .into_any_element()
}

/// What a key row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum RowState {
    /// The key comes from this environment variable; there is no field.
    FromEnv(SharedString),
    /// A key is stored, and a Reset Key action is shown.
    Configured,
    /// No key (or the last write failed): the field is shown.
    Missing,
}

/// One API key row.
pub(crate) struct KeyRow {
    title: &'static str,
    key_state: Entity<ApiKeyState>,
    current_url: fn(&mut App) -> SharedString,
    credentials: Arc<dyn CredentialsProvider>,
    field: Entity<Editor>,
    error: Option<SharedString>,
    _load: Task<()>,
    _key_changed: Subscription,
}

impl KeyRow {
    /// The focus handle of the key field as a Tab stop, so the keyboard reaches it.
    pub(crate) fn field_handle(&self, cx: &App) -> gpui::FocusHandle {
        gpui::Focusable::focus_handle(self.field.read(cx), cx)
            .tab_index(0)
            .tab_stop(true)
    }

    pub(crate) fn new(
        title: &'static str,
        key_state: Entity<ApiKeyState>,
        current_url: fn(&mut App) -> SharedString,
        credentials: Arc<dyn CredentialsProvider>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_masked(true, cx);
            editor.set_placeholder_text(NO_KEY_TEXT, window, cx);
            editor
        });
        let url = current_url(cx);
        let task = key_state.update(cx, |state, cx| {
            state.load_if_needed(url, |state| state, credentials.clone(), cx)
        });
        let load = cx.spawn(async move |this, cx| {
            task.await.ok();
            this.update(cx, |_, cx| cx.notify()).ok();
        });
        let key_changed = cx.observe(&key_state, |_, _, cx| cx.notify());
        Self {
            title,
            key_state,
            current_url,
            credentials,
            field,
            error: None,
            _load: load,
            _key_changed: key_changed,
        }
    }

    pub(crate) fn state(&self, cx: &App) -> RowState {
        let state = self.key_state.read(cx);
        if state.is_from_env_var() {
            RowState::FromEnv(state.env_var_name().clone())
        } else if state.has_key() && self.error.is_none() {
            RowState::Configured
        } else {
            RowState::Missing
        }
    }

    #[cfg(test)]
    pub(crate) fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn field(&self) -> &Entity<Editor> {
        &self.field
    }

    /// Stores the text of the field as the key. An empty field stores nothing.
    pub(crate) fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        let text = self.field.read(cx).text(cx);
        if text.is_empty() {
            return Task::ready(());
        }
        self.write(Some(text), window, cx)
    }

    /// Deletes the stored key.
    pub(crate) fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        self.write(None, window, cx)
    }

    fn write(
        &mut self,
        key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let failure = Arc::new(Mutex::new(None));
        let credentials: Arc<dyn CredentialsProvider> = Arc::new(Recording {
            inner: self.credentials.clone(),
            failure: failure.clone(),
        });
        let url = (self.current_url)(cx);
        let stored = key.is_some();
        let task = self.key_state.update(cx, |state, cx| {
            state.store(url, key, |state| state, credentials, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let message = match result {
                Err(error) => Some(error.to_string()),
                Ok(()) => failure.lock().ok().and_then(|mut failure| failure.take()),
            };
            this.update_in(cx, |this, window, cx| {
                match message {
                    Some(message) => {
                        this.error = Some(format!("Could not save the key: {message}").into())
                    }
                    None => {
                        this.error = None;
                        if stored {
                            this.field
                                .update(cx, |field, cx| field.set_text("", window, cx));
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
    }
}

impl Render for KeyRow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let title = self.title;
        let env_name = self.key_state.read(cx).env_var_name().clone();
        let body = match self.state(cx) {
            RowState::FromEnv(name) => {
                Label::new(format!("API key set in the {name} environment variable"))
                    .color(Color::Muted)
                    .into_any_element()
            }
            RowState::Configured => ConfiguredApiCard::new("API key configured")
                .button_tab_index(0)
                .button_label("Reset Key")
                .on_click(cx.listener(|this, _, window, cx| {
                    this.reset(window, cx).detach();
                }))
                .into_any_element(),
            RowState::Missing => v_flex()
                .gap_1()
                .child(
                    div()
                        .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                            this.confirm(window, cx).detach();
                        }))
                        .child(
                            div()
                                .track_focus(&self.field_handle(cx))
                                .child(self.field.clone()),
                        ),
                )
                .child(
                    Label::new(format!("Or set the {env_name} env var and restart bongos."))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .into_any_element(),
        };
        v_flex()
            .id(title)
            .min_w_0()
            .gap_1p5()
            .child(Label::new(format!("{title} API key")))
            .child(body)
            .children(
                self.error
                    .clone()
                    .map(|error| Label::new(error).size(LabelSize::Small).color(Color::Error)),
            )
    }
}

/// Wraps a credentials provider and remembers the first error of a write, which the key state
/// itself only logs.
struct Recording {
    inner: Arc<dyn CredentialsProvider>,
    failure: Arc<Mutex<Option<String>>>,
}

impl Recording {
    fn note(&self, result: &Result<()>) {
        if let Err(error) = result
            && let Ok(mut failure) = self.failure.lock()
        {
            failure.get_or_insert_with(|| error.to_string());
        }
    }
}

impl CredentialsProvider for Recording {
    fn read_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        self.inner.read_credentials(url, cx)
    }

    fn write_credentials<'a>(
        &'a self,
        url: &'a str,
        username: &'a str,
        password: &'a [u8],
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            let result = self
                .inner
                .write_credentials(url, username, password, cx)
                .await;
            self.note(&result);
            result
        })
    }

    fn delete_credentials<'a>(
        &'a self,
        url: &'a str,
        cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async move {
            let result = self.inner.delete_credentials(url, cx).await;
            self.note(&result);
            result
        })
    }
}
