use editor::Editor;
use gpui::{
    App, Context, Entity, InteractiveElement as _, IntoElement, ParentElement, Render, Styled,
    Subscription, WeakEntity, Window, div,
};
use language::LanguageName;
use settings::Settings as _;
use ui::{ButtonCommon, Clickable, FluentBuilder, Tooltip};
use workspace::{
    HideStatusItem, StatusBarSettings, StatusItemView, StatusText, StatusTone, Workspace,
    item::ItemHandle, status_button,
};

use crate::{LanguageSelector, Toggle};

pub struct ActiveBufferLanguage {
    active_language: Option<Option<LanguageName>>,
    workspace: WeakEntity<Workspace>,
    _observe_active_editor: Option<Subscription>,
}

impl ActiveBufferLanguage {
    pub fn new(workspace: &Workspace) -> Self {
        Self {
            active_language: None,
            workspace: workspace.weak_handle(),
            _observe_active_editor: None,
        }
    }

    fn update_language(&mut self, editor: Entity<Editor>, _: &mut Window, cx: &mut Context<Self>) {
        self.active_language = Some(None);

        let editor = editor.read(cx);
        if let Some(buffer) = editor.active_buffer(cx)
            && let Some(language) = buffer.read(cx).language()
        {
            self.active_language = Some(Some(language.name()));
        }

        cx.notify();
    }
}

impl Render for ActiveBufferLanguage {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !StatusBarSettings::get_global(cx).active_language_button {
            return div().hidden();
        }

        div().debug_selector(|| "change-language".into()).when_some(
            self.active_language.as_ref(),
            |el, active_language| {
                let active_language_text = if let Some(active_language_text) = active_language {
                    active_language_text.to_string()
                } else {
                    "Unknown".to_string()
                };

                el.child(
                    status_button(
                        "change-language",
                        StatusText::new(active_language_text, StatusTone::Muted),
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(workspace) = this.workspace.upgrade() {
                            workspace.update(cx, |workspace, cx| {
                                LanguageSelector::toggle(workspace, window, cx)
                            });
                        }
                    }))
                    .tooltip(|_window, cx| Tooltip::for_action("Select Language", &Toggle, cx)),
                )
            },
        )
    }
}

impl StatusItemView for ActiveBufferLanguage {
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(editor) = active_pane_item.and_then(|item| item.downcast::<Editor>()) {
            self._observe_active_editor =
                Some(cx.observe_in(&editor, window, Self::update_language));
            self.update_language(editor, window, cx);
        } else {
            self.active_language = None;
            self._observe_active_editor = None;
        }

        cx.notify();
    }

    fn is_shown(&self, cx: &App) -> bool {
        StatusBarSettings::get_global(cx).active_language_button && self.active_language.is_some()
    }

    fn hide_setting(&self, _: &App) -> Option<HideStatusItem> {
        Some(HideStatusItem::new(|settings| {
            settings
                .status_bar
                .get_or_insert_default()
                .active_language_button = Some(false);
        }))
    }
}
