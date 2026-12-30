//! The Language Models section: a row for each visible language model provider, with its icon,
//! its name and whether it is signed in, and the provider's own configuration view, in the row or
//! behind a "Configure" button that opens it as a sub page.
//!
//! Sign-in and keys go through each provider's view, which keeps keys in the system credentials
//! store. Nothing here writes the settings file or stages an edit.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use gpui::{
    AnyElement, App, BorrowAppContext as _, Context, EntityId, FocusHandle, Global, IntoElement,
    ParentElement as _, SharedString, Styled as _, Subscription, Window,
};
use language_model::{
    ConfigurationViewTargetAgent, IconOrSvg, LanguageModelProvider, LanguageModelProviderId,
    LanguageModelRegistry, ProviderConfigurationView,
};
use ui::{Button, Color, Icon, IconSize, Label, LabelCommon as _, LabelSize, prelude::*};

use crate::SettingsEditorView;
use crate::extras::{ExtraRow, Placement, register_extra_source};

/// The title of the section.
pub const SECTION: &str = "Language Models";

/// The anchor of the section's first line; each provider's row is anchored under it.
pub const SECTION_ANCHOR: &str = "language_models";

/// The section's first line.
pub const NOTE: &str = "Provider sign-in and keys take effect at once and are not staged; keys are kept in the system credentials store, not in the settings file.";

/// The line shown when no provider is registered.
pub const EMPTY_TEXT: &str = "No language model providers";

pub const SIGNED_IN: &str = "Signed in";
pub const NOT_SIGNED_IN: &str = "Not signed in";
pub const CONFIGURE_TEXT: &str = "Configure";

const EMPTY_ANCHOR: &str = "language_models.none";

/// Adds the section to the settings editor.
pub(crate) fn init(cx: &mut App) {
    if cx.has_global::<SectionRegistered>() {
        return;
    }
    cx.set_global(SectionRegistered);
    register_extra_source(Rc::new(rows), cx);
}

struct SectionRegistered;

impl Global for SectionRegistered {}

/// What a provider's row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderRowDisplay {
    pub anchor: &'static str,
    pub name: SharedString,
    pub icon: IconOrSvg,
    pub signed_in: bool,
}

impl ProviderRowDisplay {
    fn of(provider: &dyn LanguageModelProvider, cx: &App) -> Self {
        Self {
            anchor: anchor_of(&provider.id()),
            name: provider.name().0,
            icon: provider.icon(),
            signed_in: provider.is_authenticated(cx),
        }
    }

    /// "Signed in" or "Not signed in".
    pub fn state_text(&self) -> &'static str {
        if self.signed_in {
            SIGNED_IN
        } else {
            NOT_SIGNED_IN
        }
    }
}

/// The rows of every visible provider, in the registry's order. Empty when the registry is not
/// set up.
pub fn provider_rows(cx: &App) -> Vec<ProviderRowDisplay> {
    LanguageModelRegistry::try_global(cx)
        .map(|registry| {
            registry
                .read(cx)
                .visible_providers()
                .iter()
                .map(|provider| ProviderRowDisplay::of(provider.as_ref(), cx))
                .collect()
        })
        .unwrap_or_default()
}

/// The anchor of a provider's row, `language_models.<provider id>`. Anchors are `&'static str`
/// so the page model stays plain data; each provider id is leaked once and reused after, so a
/// provider that comes and goes does not leak again.
pub fn anchor_of(id: &LanguageModelProviderId) -> &'static str {
    static ANCHORS: LazyLock<Mutex<HashMap<String, &'static str>>> =
        LazyLock::new(Default::default);
    let text = format!("{SECTION_ANCHOR}.{}", id.0);
    let mut anchors = ANCHORS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(anchor) = anchors.get(&text) {
        return anchor;
    }
    let anchor: &'static str = Box::leak(text.clone().into_boxed_str());
    anchors.insert(text, anchor);
    anchor
}

/// Logs the providers the Language Models section lists, in one line.
pub(crate) fn log_shown(cx: &App) {
    let names: Vec<_> = provider_rows(cx)
        .into_iter()
        .map(|row| row.name.to_string())
        .collect();
    log::info!("settings editor: language models: {}", names.join(", "));
}

/// The section's rows: its note, then a row per provider or the empty line.
fn rows(cx: &App) -> Vec<ExtraRow> {
    let Some(registry) = LanguageModelRegistry::try_global(cx) else {
        return Vec::new();
    };
    let providers = registry.read(cx).visible_providers();
    let mut rows = vec![text_row(SECTION_ANCHOR, NOTE)];
    if providers.is_empty() {
        rows.push(text_row(EMPTY_ANCHOR, EMPTY_TEXT));
    }
    rows.extend(providers.into_iter().map(|provider| {
        let anchor = anchor_of(&provider.id());
        ExtraRow {
            anchor,
            placement: Placement::Section(SECTION),
            label: provider.name().0,
            render: Rc::new(move |window, cx| render_provider(&provider, anchor, window, cx)),
        }
    }));
    rows
}

fn text_row(anchor: &'static str, text: &'static str) -> ExtraRow {
    ExtraRow {
        anchor,
        placement: Placement::Section(SECTION),
        label: text.into(),
        render: Rc::new(move |_, _| {
            Label::new(text)
                .size(LabelSize::Small)
                .color(Color::Muted)
                .into_any_element()
        }),
    }
}

/// A provider's configuration view and the focus handle of its "Configure" button, made once
/// for each editor.
#[derive(Clone)]
struct CachedView {
    view: ProviderConfigurationView,
    configure_focus: FocusHandle,
}

/// The cached views of every open editor, by the editor's entity. An editor's entry goes when
/// the editor is released, and a provider's when it is removed from the registry.
#[derive(Default)]
struct ProviderViews {
    by_editor: HashMap<EntityId, BTreeMap<LanguageModelProviderId, CachedView>>,
}

impl Global for ProviderViews {}

/// The number of providers whose views `editor` holds.
#[cfg(test)]
pub(crate) fn cached_view_count(editor: EntityId, cx: &App) -> usize {
    cx.try_global::<ProviderViews>()
        .and_then(|views| views.by_editor.get(&editor))
        .map_or(0, BTreeMap::len)
}

/// Keeps an editor drawing the providers as they change, and drops its views with it.
pub(crate) fn subscribe(cx: &mut Context<SettingsEditorView>) -> Vec<Subscription> {
    let editor = cx.entity_id();
    let mut subscriptions = vec![cx.on_release(move |_, cx| {
        if cx.has_global::<ProviderViews>() {
            cx.update_global::<ProviderViews, _>(|views, _| {
                views.by_editor.remove(&editor);
            });
        }
    })];
    if let Some(registry) = LanguageModelRegistry::try_global(cx) {
        subscriptions.push(cx.subscribe(&registry, move |view, _, event, cx| {
            use language_model::Event;
            match event {
                Event::ProviderStateChanged(_) => cx.notify(),
                Event::RemovedProvider(id) => {
                    if cx.has_global::<ProviderViews>() {
                        cx.update_global::<ProviderViews, _>(|views, _| {
                            if let Some(cached) = views.by_editor.get_mut(&editor) {
                                cached.remove(id);
                            }
                        });
                    }
                    view.extras_changed(cx);
                }
                Event::AddedProvider(_) | Event::ProvidersChanged => view.extras_changed(cx),
                Event::DefaultModelChanged | Event::CommitMessageModelChanged => {}
            }
        }));
    }
    subscriptions
}

fn cached_view(
    provider: &Arc<dyn LanguageModelProvider>,
    window: &mut Window,
    cx: &mut Context<SettingsEditorView>,
) -> CachedView {
    let editor = cx.entity_id();
    let id = provider.id();
    if let Some(cached) = cx
        .try_global::<ProviderViews>()
        .and_then(|views| views.by_editor.get(&editor))
        .and_then(|cached| cached.get(&id))
    {
        return cached.clone();
    }
    let view = provider.configuration_view_v2(ConfigurationViewTargetAgent::ZedAgent, window, cx);
    let cached = CachedView {
        view,
        configure_focus: cx.focus_handle().tab_index(0).tab_stop(true),
    };
    cx.default_global::<ProviderViews>()
        .by_editor
        .entry(editor)
        .or_default()
        .insert(id, cached.clone());
    cached
}

pub(crate) fn row_selector(anchor: &str) -> String {
    format!("SETTINGS-PROVIDER-ROW:{anchor}")
}

pub(crate) fn icon_selector(anchor: &str) -> String {
    format!("SETTINGS-PROVIDER-ICON:{anchor}")
}

pub(crate) fn state_selector(anchor: &str, state: &str) -> String {
    format!("SETTINGS-PROVIDER-STATE:{anchor}:{state}")
}

pub(crate) fn inline_selector(anchor: &str) -> String {
    format!("SETTINGS-PROVIDER-INLINE:{anchor}")
}

pub(crate) fn configure_selector(anchor: &str) -> String {
    format!("SETTINGS-PROVIDER-CONFIGURE:{anchor}")
}

fn render_provider(
    provider: &Arc<dyn LanguageModelProvider>,
    anchor: &'static str,
    window: &mut Window,
    cx: &mut Context<SettingsEditorView>,
) -> AnyElement {
    let row = ProviderRowDisplay::of(provider.as_ref(), cx);
    let cached = cached_view(provider, window, cx);
    let icon = match row.icon.clone() {
        IconOrSvg::Svg(path) => Icon::from_external_svg(path),
        IconOrSvg::Icon(name) => Icon::new(name),
    }
    .size(IconSize::Small)
    .color(Color::Muted);
    let state = row.state_text();
    let line = h_flex()
        .gap_1p5()
        .child(div().debug_selector(|| icon_selector(anchor)).child(icon))
        .child(Label::new(row.name.clone()))
        .child(
            div()
                .debug_selector(|| state_selector(anchor, state))
                .child(
                    Label::new(state)
                        .size(LabelSize::Small)
                        .color(if row.signed_in {
                            Color::Success
                        } else {
                            Color::Muted
                        }),
                ),
        );
    let control = match cached.view {
        ProviderConfigurationView::Inline(view) => div()
            .debug_selector(|| inline_selector(anchor))
            .min_w_0()
            .w_full()
            .max_w(rems(24.))
            .child(view)
            .into_any_element(),
        ProviderConfigurationView::SubPage(view) => {
            let title = row.name.clone();
            div()
                .debug_selector(|| configure_selector(anchor))
                .child(
                    Button::new(
                        SharedString::from(format!("configure-{anchor}")),
                        CONFIGURE_TEXT,
                    )
                    .label_size(LabelSize::Small)
                    .track_focus(&cached.configure_focus)
                    .on_click(cx.listener(move |editor, _, window, cx| {
                        editor.focus_extra(anchor, window, cx);
                        editor.open_sub_page(title.clone(), view.clone(), window, cx);
                    })),
                )
                .into_any_element()
        }
    };
    v_flex()
        .debug_selector(|| row_selector(anchor))
        .gap_1()
        .child(line)
        .child(control)
        .into_any_element()
}

/// The focus handle of the "Configure" button of the provider anchored at `anchor` in `editor`.
#[cfg(test)]
pub(crate) fn configure_focus(editor: EntityId, anchor: &str, cx: &App) -> Option<FocusHandle> {
    let views = cx.try_global::<ProviderViews>()?;
    views
        .by_editor
        .get(&editor)?
        .iter()
        .find(|(id, _)| anchor_of(id) == anchor)
        .map(|(_, cached)| cached.configure_focus.clone())
}
