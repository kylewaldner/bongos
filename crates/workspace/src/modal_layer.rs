use gpui::{
    AnyView, DismissEvent, Entity, EntityId, EventEmitter, FocusHandle, Focusable as _, Global,
    ManagedView, MouseButton, Subscription, WeakEntity,
};
use std::rc::Rc;
use ui::prelude::*;

use crate::{
    Pane, Toast, Workspace,
    modal_dialog::{ModalPreview, render_dialog},
};

#[derive(Debug)]
pub enum DismissDecision {
    Dismiss(bool),
    Pending,
}

pub trait ModalView: ManagedView {
    fn on_before_dismiss(
        &mut self,
        _window: &mut Window,
        _: &mut Context<Self>,
    ) -> DismissDecision {
        DismissDecision::Dismiss(true)
    }

    fn fade_out_background(&self) -> bool {
        false
    }

    /// A color laid over the window behind this modal, in place of `fade_out_background`; `None`
    /// for none. A translucent black dims the window in light and dark themes alike.
    fn scrim(&self) -> Option<gpui::Hsla> {
        None
    }

    fn render_bare(&self) -> bool {
        false
    }

    /// The name this modal is routed by, matched against `minibuffer.enabled_for`; `None` for
    /// modals that never move to the minibuffer.
    fn minibuffer_name(&self) -> Option<&'static str> {
        None
    }

    /// Whether this prompt is a picker (a list of candidates) or an inline question; see
    /// [`host_for`].
    fn prompt_placement(&self) -> PromptPlacement {
        PromptPlacement::Picker
    }

    /// Whether this prompt shows a preview of its selection, which makes its dialog the large
    /// one in the `modal` minibuffer style.
    fn dialog_has_preview(&self) -> bool {
        false
    }

    /// The title of this prompt's dialog in the `modal` minibuffer style; `None` for none.
    fn dialog_title(&self) -> Option<SharedString> {
        None
    }

    /// The style this prompt opens in, in place of the `minibuffer.style` setting; `None` follows
    /// the setting. Fixed at open: changing the setting later does not move an open prompt.
    fn minibuffer_style(&self) -> Option<MinibufferStyle> {
        None
    }
}

/// The size of a prompt's dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DialogSize {
    /// With room for a preview.
    Large,
    /// A list of candidates alone.
    Compact,
}

/// The shape of a prompt's dialog, fixed when it opens.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogShape {
    pub size: DialogSize,
    pub title: Option<SharedString>,
}

/// The kind of a prompt, which decides where it opens in the `modal` minibuffer style.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PromptPlacement {
    /// A list of candidates.
    #[default]
    Picker,
    /// A short question answered in place.
    Inline,
}

/// The `minibuffer.style` setting.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MinibufferStyle {
    /// Routed pickers open in a centered dialog; inline questions use the strip.
    Modal,
    /// Routed prompts open in the strip.
    #[default]
    Minibuffer,
}

/// Where a routed prompt opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinibufferHost {
    /// The strip at the bottom of the window.
    Strip,
    /// A centered dialog.
    Dialog,
}

/// Where a prompt opens: `None` when it is not routed to the minibuffer at all.
pub fn host_for(
    style: MinibufferStyle,
    placement: PromptPlacement,
    routed: bool,
) -> Option<MinibufferHost> {
    match (style, placement, routed) {
        (_, _, false) => None,
        (MinibufferStyle::Minibuffer, _, true) => Some(MinibufferHost::Strip),
        (MinibufferStyle::Modal, PromptPlacement::Inline, true) => Some(MinibufferHost::Strip),
        (MinibufferStyle::Modal, PromptPlacement::Picker, true) => Some(MinibufferHost::Dialog),
    }
}

/// [`host_for`] with the style from the [`MinibufferRouting`] global and whether `name` is routed.
pub fn minibuffer_host(name: &str, placement: PromptPlacement, cx: &App) -> Option<MinibufferHost> {
    minibuffer_host_styled(name, placement, None, cx)
}

/// [`minibuffer_host`] with `style` in place of the setting when it is `Some`. An unrouted name
/// is not hosted by the minibuffer whatever the style.
pub fn minibuffer_host_styled(
    name: &str,
    placement: PromptPlacement,
    style: Option<MinibufferStyle>,
    cx: &App,
) -> Option<MinibufferHost> {
    let style = style.unwrap_or_else(|| {
        cx.try_global::<MinibufferRouting>()
            .map(|routing| routing.style())
            .unwrap_or_default()
    });
    host_for(style, placement, routes_to_minibuffer(name, cx))
}

/// How a message sent to the echo area is shown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinibufferMessageKind {
    /// Fades after `minibuffer.message_timeout`.
    Message,
    /// Stays until the next keystroke.
    Error,
}

/// Where a message sent through [`MinibufferRouting::message`] ended up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MinibufferMessageOutcome {
    /// The echo area showed it.
    Echoed,
    /// There is no echo area; it went to the log.
    Logged,
}

/// Shows a message in the echo area of the window; returns whether it did.
pub type MinibufferMessageHook =
    Rc<dyn Fn(&mut Window, &mut App, &str, MinibufferMessageKind) -> bool>;

/// Shows a toast in the echo area of the workspace's window; returns whether it did. It runs while
/// the workspace is being updated, so it gets the workspace by reference.
pub type MinibufferToastHook = Rc<dyn Fn(&Toast, &Workspace, &mut Context<Workspace>) -> bool>;

/// The settings of the minibuffer that `workspace` and `picker` read, and the hooks the
/// minibuffer crate installs. `bongos_minibuffer::init` installs it and mirrors the settings into
/// it. Nothing in it does anything while `routes` is empty and no hook is installed.
pub struct MinibufferRouting {
    routes: Vec<String>,
    max_rows: usize,
    show_count: bool,
    style: MinibufferStyle,
    toast_hook: Option<MinibufferToastHook>,
    message_hook: Option<MinibufferMessageHook>,
}

impl Global for MinibufferRouting {}

impl Default for MinibufferRouting {
    fn default() -> Self {
        Self {
            routes: Vec::new(),
            max_rows: 15,
            show_count: true,
            style: MinibufferStyle::default(),
            toast_hook: None,
            message_hook: None,
        }
    }
}

impl MinibufferRouting {
    /// The names routed to the minibuffer (`minibuffer.enabled_for`).
    pub fn routes(&self) -> &[String] {
        &self.routes
    }

    /// Replaces the routed names.
    pub fn set_routes(&mut self, routes: Vec<String>) {
        self.routes = routes;
    }

    /// Whether `name` is routed to the minibuffer.
    pub fn is_routed(&self, name: &str) -> bool {
        self.routes.iter().any(|route| route == name)
    }

    /// The most candidate rows to show at once.
    pub fn max_rows(&self) -> usize {
        self.max_rows
    }

    /// Whether to show the match count in front of the prompt.
    pub fn show_count(&self) -> bool {
        self.show_count
    }

    /// Sets the row limit and whether the count is shown.
    pub fn set_display(&mut self, max_rows: usize, show_count: bool) {
        self.max_rows = max_rows;
        self.show_count = show_count;
    }

    /// The `minibuffer.style` setting.
    pub fn style(&self) -> MinibufferStyle {
        self.style
    }

    /// Sets the style.
    pub fn set_style(&mut self, style: MinibufferStyle) {
        self.style = style;
    }

    /// The hook that sends toasts to the echo area, if one is installed.
    pub fn toast_hook(&self) -> Option<MinibufferToastHook> {
        self.toast_hook.clone()
    }

    /// Installs (or removes) the hook that sends toasts to the echo area.
    pub fn set_toast_hook(&mut self, hook: Option<MinibufferToastHook>) {
        self.toast_hook = hook;
    }

    /// Installs (or removes) the hook that shows messages in the echo area.
    pub fn set_message_hook(&mut self, hook: Option<MinibufferMessageHook>) {
        self.message_hook = hook;
    }

    /// Sends `text` to the echo area of `window`. Without an echo area (no hook installed, or
    /// the hook declines) it goes to the log instead.
    pub fn message(
        window: &mut Window,
        cx: &mut App,
        text: &str,
        kind: MinibufferMessageKind,
    ) -> MinibufferMessageOutcome {
        let hook = cx
            .try_global::<MinibufferRouting>()
            .and_then(|routing| routing.message_hook.clone());
        if let Some(hook) = hook
            && hook(window, cx, text, kind)
        {
            return MinibufferMessageOutcome::Echoed;
        }
        Self::log_message(text, kind);
        MinibufferMessageOutcome::Logged
    }

    /// The fallback of [`Self::message`] while no echo area exists.
    pub fn log_message(text: &str, kind: MinibufferMessageKind) {
        match kind {
            MinibufferMessageKind::Message => log::info!("minibuffer: {text}"),
            MinibufferMessageKind::Error => log::error!("minibuffer: {text}"),
        }
    }
}

/// Whether the prompt called `name` (see [`ModalView::minibuffer_name`]) is routed to the
/// minibuffer. False before the minibuffer is initialized and while `minibuffer.enabled_for` is
/// empty.
pub fn routes_to_minibuffer(name: &str, cx: &App) -> bool {
    cx.try_global::<MinibufferRouting>()
        .is_some_and(|routing| routing.is_routed(name))
}

/// Where focus was when a prompt opened in the minibuffer strip: the focused handle, the pane it
/// was in and that pane's active item. Hiding the prompt puts focus back from it even when the
/// pane or the item changed meanwhile (see
/// [`Workspace::restore_modal_origin`]). Only prompts the minibuffer hosts (in the strip or a
/// dialog) record one, and only while something is routed to the minibuffer.
#[derive(Clone)]
pub struct ModalOrigin {
    pub focus: FocusHandle,
    /// `None` when focus was in no pane (the workspace itself).
    pub pane: Option<WeakEntity<Pane>>,
    pub item: Option<EntityId>,
    pub(crate) workspace: WeakEntity<Workspace>,
}

impl ModalOrigin {
    /// Puts focus back through the workspace's fallbacks. The workspace must not be in an
    /// update; inside one, use [`Workspace::restore_modal_origin`].
    fn restore(self, window: &mut Window, cx: &mut App) {
        match self.workspace.upgrade() {
            Some(workspace) => workspace.update(cx, |workspace, cx| {
                workspace.restore_modal_origin(self, window, cx)
            }),
            None => window.focus(&self.focus, cx),
        }
    }
}

/// Where an active modal is drawn, fixed when it opens.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Placement {
    /// By the layer, over the window.
    Centered,
    /// By the minibuffer strip, which asks for it through [`ModalLayer::bottom_modal`].
    Bottom,
    /// By the layer, as the minibuffer's centered dialog of the given shape.
    Dialog(DialogShape),
}

impl Placement {
    /// Where `view` opens now, from its [`ModalView::minibuffer_name`] and placement.
    fn for_modal<V: ModalView>(view: &V, cx: &App) -> Self {
        let host = view.minibuffer_name().and_then(|name| {
            minibuffer_host_styled(name, view.prompt_placement(), view.minibuffer_style(), cx)
        });
        match host {
            None => Placement::Centered,
            Some(MinibufferHost::Strip) => Placement::Bottom,
            Some(MinibufferHost::Dialog) => Placement::Dialog(DialogShape {
                size: if view.dialog_has_preview() {
                    DialogSize::Large
                } else {
                    DialogSize::Compact
                },
                title: view.dialog_title(),
            }),
        }
    }

    fn host(&self) -> Option<MinibufferHost> {
        match self {
            Placement::Centered => None,
            Placement::Bottom => Some(MinibufferHost::Strip),
            Placement::Dialog(_) => Some(MinibufferHost::Dialog),
        }
    }
}

trait ModalViewHandle {
    fn on_before_dismiss(&mut self, window: &mut Window, cx: &mut App) -> DismissDecision;
    fn view(&self) -> AnyView;
    fn fade_out_background(&self, cx: &mut App) -> bool;
    fn scrim(&self, cx: &mut App) -> Option<gpui::Hsla>;
    fn render_bare(&self, cx: &mut App) -> bool;
    fn focus(&self, window: &mut Window, cx: &mut App);
    fn contains_focused(&self, window: &Window, cx: &App) -> bool;
}

impl<V: ModalView> ModalViewHandle for Entity<V> {
    fn on_before_dismiss(&mut self, window: &mut Window, cx: &mut App) -> DismissDecision {
        self.update(cx, |this, cx| this.on_before_dismiss(window, cx))
    }

    fn view(&self) -> AnyView {
        self.clone().into()
    }

    fn fade_out_background(&self, cx: &mut App) -> bool {
        self.read(cx).fade_out_background()
    }

    fn scrim(&self, cx: &mut App) -> Option<gpui::Hsla> {
        self.read(cx).scrim()
    }

    fn render_bare(&self, cx: &mut App) -> bool {
        self.read(cx).render_bare()
    }

    fn focus(&self, window: &mut Window, cx: &mut App) {
        let focus_handle = self.focus_handle(cx);
        window.focus(&focus_handle, cx);
    }

    fn contains_focused(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle(cx).contains_focused(window, cx)
    }
}

pub struct ActiveModal {
    modal: Box<dyn ModalViewHandle>,
    _subscriptions: [Subscription; 2],
    previous_focus_handle: Option<FocusHandle>,
    focus_handle: FocusHandle,
    placement: Placement,
    /// The modal's [`ModalView::minibuffer_name`].
    name: Option<&'static str>,
    /// Recorded for `Bottom` and `Dialog` modals only; it takes the place of
    /// `previous_focus_handle`.
    origin: Option<ModalOrigin>,
    /// What the dialog's preview column shows; only a large dialog keeps one (see
    /// [`ModalLayer::offer_modal_preview`]).
    dialog_preview: Option<ModalPreview>,
}

pub struct ModalLayer {
    active_modal: Option<ActiveModal>,
    dismiss_on_focus_lost: bool,
}

pub(crate) struct ModalOpenedEvent;

impl EventEmitter<ModalOpenedEvent> for ModalLayer {}

impl Default for ModalLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl ModalLayer {
    pub fn new() -> Self {
        Self {
            active_modal: None,
            dismiss_on_focus_lost: false,
        }
    }

    /// Toggles a modal of type `V`. If a modal of the same type is currently active,
    /// it will be hidden. If a different modal is active, it will be replaced with the new one.
    /// If no modal is active, the new modal will be shown.
    ///
    /// If closing the current modal fails (e.g., due to `on_before_dismiss` returning
    /// `DismissDecision::Dismiss(false)` or `DismissDecision::Pending`), the new modal
    /// will not be shown.
    pub fn toggle_modal<V, B>(&mut self, window: &mut Window, cx: &mut Context<Self>, build_view: B)
    where
        V: ModalView,
        B: FnOnce(&mut Window, &mut Context<V>) -> V,
    {
        self.toggle_modal_with_origin(None, window, cx, build_view)
    }

    /// [`Self::toggle_modal`], with the origin the workspace recorded for the new modal, which
    /// is kept only when the modal is placed in the minibuffer strip.
    pub(crate) fn toggle_modal_with_origin<V, B>(
        &mut self,
        origin: Option<ModalOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
        build_view: B,
    ) where
        V: ModalView,
        B: FnOnce(&mut Window, &mut Context<V>) -> V,
    {
        if let Some(active_modal) = &self.active_modal {
            let should_close = active_modal.modal.view().downcast::<V>().is_ok();
            // The workspace hides a modal with an origin itself before it gets here, so this
            // one has none; should one slip through, its handle is all that can be restored
            // while the workspace is being updated.
            let (did_close, origin) = self.hide_modal_keeping_origin(window, cx);
            if let Some(origin) = origin {
                window.focus(&origin.focus, cx);
            }
            if should_close || !did_close {
                return;
            }
        }
        let new_modal = cx.new(|cx| build_view(window, cx));
        self.show_modal(new_modal, origin, window, cx);
        cx.emit(ModalOpenedEvent);
    }

    /// Shows a modal and sets up subscriptions for dismiss events and focus tracking.
    /// The modal is automatically focused after being shown.
    fn show_modal<V>(
        &mut self,
        new_modal: Entity<V>,
        origin: Option<ModalOrigin>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        V: ModalView,
    {
        let focus_handle = cx.focus_handle();
        // Computed once: the modal stays where it opened, whatever the settings do meanwhile.
        let placement = Placement::for_modal(new_modal.read(cx), cx);
        let name = new_modal.read(cx).minibuffer_name();
        let origin = origin.filter(|_| placement.host().is_some());
        self.active_modal = Some(ActiveModal {
            modal: Box::new(new_modal.clone()),
            _subscriptions: [
                cx.subscribe_in(
                    &new_modal,
                    window,
                    |this, _, _: &DismissEvent, window, cx| {
                        this.hide_modal(window, cx);
                    },
                ),
                cx.on_focus_out(&focus_handle, window, |this, _event, window, cx| {
                    // A prompt the minibuffer hosts (strip or dialog) stays open when focus
                    // leaves it, so that `minibuffer::Focus` can bring it back.
                    let hosted = this
                        .active_modal
                        .as_ref()
                        .is_some_and(|active_modal| active_modal.placement.host().is_some());
                    if this.dismiss_on_focus_lost && !hosted {
                        this.hide_modal(window, cx);
                    }
                }),
            ],
            previous_focus_handle: window.focused(cx),
            focus_handle,
            placement,
            name,
            origin,
            dialog_preview: None,
        });
        self.record_hosted(cx);
        cx.defer_in(window, move |_, window, cx| {
            window.focus(&new_modal.focus_handle(cx), cx);
        });
        cx.notify();
    }

    /// Attempts to hide the currently active modal.
    ///
    /// The modal's `on_before_dismiss` method is called to determine if dismissal should proceed.
    /// If dismissal is allowed, the modal is removed and focus is restored to the previously
    /// focused element.
    ///
    /// Returns `true` if the modal was successfully hidden, `false` otherwise.
    pub fn hide_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let (hidden, origin) = self.hide_modal_keeping_origin(window, cx);
        if let Some(origin) = origin {
            origin.restore(window, cx);
        }
        hidden
    }

    /// The origin the active modal restores when it hides, if it recorded one.
    pub fn modal_origin(&self) -> Option<ModalOrigin> {
        self.active_modal.as_ref()?.origin.clone()
    }

    /// Whether the active modal has an origin to restore when it hides.
    pub(crate) fn has_origin(&self) -> bool {
        self.active_modal
            .as_ref()
            .is_some_and(|active_modal| active_modal.origin.is_some())
    }

    /// [`Self::hide_modal`], except that the origin of a `Bottom` modal is handed back to the
    /// caller to restore instead of restored, so that a caller inside an update of the workspace
    /// can restore it. It is handed back only when focus is still inside the modal: a click
    /// outside the strip cancels it and leaves focus where the click put it.
    pub(crate) fn hide_modal_keeping_origin(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (bool, Option<ModalOrigin>) {
        let Some(active_modal) = self.active_modal.as_mut() else {
            self.dismiss_on_focus_lost = false;
            return (false, None);
        };

        match active_modal.modal.on_before_dismiss(window, cx) {
            DismissDecision::Dismiss(should_dismiss) => {
                if !should_dismiss {
                    self.dismiss_on_focus_lost = !should_dismiss;
                    return (false, None);
                }
            }
            DismissDecision::Pending => {
                self.dismiss_on_focus_lost = false;
                return (false, None);
            }
        }

        let mut restore = None;
        if let Some(active_modal) = self.active_modal.take() {
            if active_modal.focus_handle.contains_focused(window, cx) {
                if let Some(origin) = active_modal.origin {
                    restore = Some(origin);
                } else if let Some(previous_focus) = active_modal.previous_focus_handle {
                    previous_focus.focus(window, cx);
                }
            }
            self.record_hosted(cx);
            cx.notify();
        }
        self.dismiss_on_focus_lost = false;
        (true, restore)
    }

    /// Returns the currently active modal if it is of type `V`.
    pub fn active_modal<V>(&self) -> Option<Entity<V>>
    where
        V: 'static,
    {
        let active_modal = self.active_modal.as_ref()?;
        active_modal.modal.view().downcast::<V>().ok()
    }

    pub fn has_active_modal(&self) -> bool {
        self.active_modal.is_some()
    }

    /// Whether focus is inside the active modal; false when there is none.
    pub fn focus_in_active_modal(&self, window: &Window, cx: &App) -> bool {
        self.active_modal
            .as_ref()
            .is_some_and(|active| active.modal.contains_focused(window, cx))
    }

    /// The active modal and the layer's focus handle when it is placed in the minibuffer strip,
    /// which draws it inside an element that tracks the handle (so that [`Self::hide_modal`]
    /// can tell whether focus is inside the modal). `None` for a centered modal.
    pub fn bottom_modal(&self) -> Option<(AnyView, FocusHandle)> {
        let active_modal = self.active_modal.as_ref()?;
        (active_modal.placement == Placement::Bottom)
            .then(|| (active_modal.modal.view(), active_modal.focus_handle.clone()))
    }

    /// Where the minibuffer hosts the active modal, as fixed when it opened: the strip or a
    /// dialog. `None` without an active modal or for a plain centered one.
    pub fn minibuffer_modal(&self) -> Option<MinibufferHost> {
        self.active_modal.as_ref()?.placement.host()
    }

    /// The shape of the active modal's dialog, when the minibuffer hosts it in one.
    pub fn dialog_shape(&self) -> Option<DialogShape> {
        match &self.active_modal.as_ref()?.placement {
            Placement::Dialog(shape) => Some(shape.clone()),
            _ => None,
        }
    }

    /// What the active modal's preview column holds (drawn only while the window is large
    /// enough; see [`Self::offer_modal_preview`]).
    pub fn dialog_preview(&self) -> Option<&ModalPreview> {
        self.active_modal.as_ref()?.dialog_preview.as_ref()
    }

    /// Offers `preview` to the active modal's preview column. It is kept, and this returns
    /// true, only while the active modal is a large dialog (the column is drawn, empty until
    /// something is offered); otherwise it is refused and the caller shows the preview elsewhere.
    pub fn offer_modal_preview(
        &mut self,
        preview: Option<ModalPreview>,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(active_modal) = self.active_modal.as_mut() else {
            return false;
        };
        let large = matches!(
            &active_modal.placement,
            Placement::Dialog(shape) if shape.size == DialogSize::Large
        );
        if large {
            active_modal.dialog_preview = preview;
            cx.notify();
        }
        large
    }

    /// Hides the active modal if it is placed in the minibuffer strip. Returns whether it did.
    pub fn hide_bottom_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.bottom_modal().is_some() && self.hide_modal(window, cx)
    }

    /// Hides the active modal if the minibuffer hosts it (in the strip or a dialog). Returns
    /// whether it did.
    pub fn hide_minibuffer_modal(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.minibuffer_modal().is_some() && self.hide_modal(window, cx)
    }

    /// Moves focus into the active modal if it is placed in the minibuffer strip. Returns
    /// whether there was one.
    pub fn focus_bottom_modal(&self, window: &mut Window, cx: &mut App) -> bool {
        self.focus_modal_where(window, cx, |placement| *placement == Placement::Bottom)
    }

    /// Moves focus into the active modal if the minibuffer hosts it (in the strip or a dialog).
    /// Returns whether there was one.
    pub fn focus_minibuffer_modal(&self, window: &mut Window, cx: &mut App) -> bool {
        self.focus_modal_where(window, cx, |placement| placement.host().is_some())
    }

    fn focus_modal_where(
        &self,
        window: &mut Window,
        cx: &mut App,
        placed: impl FnOnce(&Placement) -> bool,
    ) -> bool {
        match &self.active_modal {
            Some(active_modal) if placed(&active_modal.placement) => {
                active_modal.modal.focus(window, cx);
                true
            }
            _ => false,
        }
    }

    /// Records in [`HostedPrompts`] whether the minibuffer hosts this layer's active modal.
    fn record_hosted(&self, cx: &mut Context<Self>) {
        let hosted = self.active_modal.as_ref().and_then(|active_modal| {
            active_modal.placement.host()?;
            active_modal.name
        });
        if hosted.is_none() && !cx.has_global::<HostedPrompts>() {
            return;
        }
        let layer = cx.entity().downgrade();
        let prompts = &mut cx.default_global::<HostedPrompts>().0;
        prompts.retain(|(other, _)| *other != layer && other.upgrade().is_some());
        if let Some(name) = hosted {
            prompts.push((layer, name));
        }
    }
}

/// The names of the active modals the minibuffer hosts (in the strip or a dialog), one per
/// modal layer, as fixed when each opened.
#[derive(Default)]
struct HostedPrompts(Vec<(WeakEntity<ModalLayer>, &'static str)>);

impl Global for HostedPrompts {}

/// Whether the minibuffer draws the prompt called `name` (see [`ModalView::minibuffer_name`]), in
/// the strip or in a dialog: true while an active modal of that name opened hosted by it, false
/// for a plain centered modal and when no such modal is open. It answers from where the modal
/// opened, so a style or routing change while it is open does not change the answer.
///
/// It is app-wide: it is true when the modal layer of any window hosts such a prompt, because
/// it takes no window. A caller that must tell windows apart asks its own workspace's layer
/// (`ModalLayer::minibuffer_modal`).
pub fn drawn_by_minibuffer(name: &str, cx: &App) -> bool {
    cx.try_global::<HostedPrompts>().is_some_and(|prompts| {
        prompts
            .0
            .iter()
            .any(|(layer, hosted)| *hosted == name && layer.upgrade().is_some())
    })
}

impl Render for ModalLayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(active_modal) = &self.active_modal else {
            return div().into_any_element();
        };

        match &active_modal.placement {
            Placement::Bottom => return div().into_any_element(),
            // `fade_out_background` and `render_bare` do not apply to a dialog.
            Placement::Dialog(shape) => {
                return render_dialog(
                    shape,
                    active_modal.modal.view(),
                    &active_modal.focus_handle,
                    active_modal.dialog_preview.as_ref(),
                    window,
                    cx.listener(|this, _, window, cx| {
                        this.hide_modal(window, cx);
                    }),
                    cx,
                );
            }
            Placement::Centered => {}
        }

        if active_modal.modal.render_bare(cx) {
            return active_modal.modal.view().into_any_element();
        }

        let scrim = active_modal.modal.scrim(cx);
        div()
            .absolute()
            .size_full()
            .inset_0()
            .occlude()
            .when_some(scrim, |this, scrim| this.bg(scrim))
            .when(
                scrim.is_none() && active_modal.modal.fade_out_background(cx),
                |this| {
                    let mut background = cx.theme().colors().elevated_surface_background;
                    background.fade_out(0.2);
                    this.bg(background)
                },
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.hide_modal(window, cx);
                }),
            )
            .child(
                v_flex()
                    .h(px(0.0))
                    .top_20()
                    .items_center()
                    .track_focus(&active_modal.focus_handle)
                    .child(
                        h_flex()
                            .occlude()
                            .child(active_modal.modal.view())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            }),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_for_follows_the_style_placement_and_routing_table() {
        use MinibufferHost::{Dialog, Strip};
        use MinibufferStyle::{Minibuffer, Modal};
        use PromptPlacement::{Inline, Picker};

        let table = [
            (Minibuffer, Picker, true, Some(Strip)),
            (Minibuffer, Inline, true, Some(Strip)),
            (Minibuffer, Picker, false, None),
            (Minibuffer, Inline, false, None),
            (Modal, Inline, true, Some(Strip)),
            (Modal, Picker, true, Some(Dialog)),
            (Modal, Picker, false, None),
            (Modal, Inline, false, None),
        ];
        for (style, placement, routed, expected) in table {
            assert_eq!(
                host_for(style, placement, routed),
                expected,
                "{style:?} {placement:?} routed={routed}"
            );
        }
        assert_eq!(MinibufferStyle::default(), Minibuffer);
        assert_eq!(MinibufferRouting::default().style(), Minibuffer);
    }

    struct TestPrompt {
        name: &'static str,
        placement: PromptPlacement,
        focus: FocusHandle,
    }

    impl EventEmitter<DismissEvent> for TestPrompt {}

    impl gpui::Focusable for TestPrompt {
        fn focus_handle(&self, _: &App) -> FocusHandle {
            self.focus.clone()
        }
    }

    impl Render for TestPrompt {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.focus)
        }
    }

    impl ModalView for TestPrompt {
        fn minibuffer_name(&self) -> Option<&'static str> {
            Some(self.name)
        }

        fn prompt_placement(&self) -> PromptPlacement {
            self.placement
        }
    }

    /// A window whose root is a modal layer.
    fn layer_window(
        cx: &mut gpui::TestAppContext,
    ) -> (Entity<ModalLayer>, gpui::VisualTestContext) {
        // A dialog draws its frame from the theme.
        crate::tests::init_test(cx);
        let window = cx.add_window(|_, _| ModalLayer::new());
        let layer = window.root(cx).unwrap();
        (
            layer,
            gpui::VisualTestContext::from_window(window.into(), cx),
        )
    }

    fn open_prompt(
        layer: &Entity<ModalLayer>,
        name: &'static str,
        placement: PromptPlacement,
        cx: &mut gpui::VisualTestContext,
    ) {
        layer.update_in(cx, |layer, window, cx| {
            layer.toggle_modal(window, cx, |_, cx| TestPrompt {
                name,
                placement,
                focus: cx.focus_handle(),
            })
        });
        cx.run_until_parked();
    }

    fn placement(
        layer: &Entity<ModalLayer>,
        cx: &mut gpui::VisualTestContext,
    ) -> Option<Placement> {
        layer.read_with(cx, |layer, _| {
            layer
                .active_modal
                .as_ref()
                .map(|active| active.placement.clone())
        })
    }

    #[gpui::test]
    async fn without_routing_global_a_named_prompt_opens_centered(cx: &mut gpui::TestAppContext) {
        let (layer, mut cx) = layer_window(cx);
        cx.update(|_, cx| {
            assert!(!cx.has_global::<MinibufferRouting>());
            assert_eq!(minibuffer_host("prompt", PromptPlacement::Picker, cx), None);
            assert_eq!(minibuffer_host("prompt", PromptPlacement::Inline, cx), None);
        });
        open_prompt(&layer, "prompt", PromptPlacement::Picker, &mut cx);
        assert_eq!(placement(&layer, &mut cx), Some(Placement::Centered));
        layer.read_with(&cx, |layer, _| {
            assert_eq!(layer.minibuffer_modal(), None);
            assert!(layer.bottom_modal().is_none());
        });
        cx.update(|_, cx| assert!(!drawn_by_minibuffer("prompt", cx)));
    }

    #[gpui::test]
    async fn drawn_by_minibuffer_is_true_for_strip_and_dialog_false_for_plain(
        cx: &mut gpui::TestAppContext,
    ) {
        let (layer, mut cx) = layer_window(cx);
        cx.update(|_, cx| {
            let routing = cx.default_global::<MinibufferRouting>();
            routing.set_routes(vec!["routed".into()]);
            routing.set_style(MinibufferStyle::Modal);
        });

        open_prompt(&layer, "routed", PromptPlacement::Inline, &mut cx);
        assert_eq!(placement(&layer, &mut cx), Some(Placement::Bottom));
        cx.update(|_, cx| {
            assert!(drawn_by_minibuffer("routed", cx));
            assert!(!drawn_by_minibuffer("plain", cx));
        });
        layer.update_in(&mut cx, |layer, window, cx| {
            assert!(layer.hide_minibuffer_modal(window, cx))
        });
        cx.update(|_, cx| assert!(!drawn_by_minibuffer("routed", cx)));

        open_prompt(&layer, "routed", PromptPlacement::Picker, &mut cx);
        assert_eq!(
            placement(&layer, &mut cx),
            Some(Placement::Dialog(DialogShape {
                size: DialogSize::Compact,
                title: None,
            }))
        );
        cx.update(|_, cx| assert!(drawn_by_minibuffer("routed", cx)));
        // The answer comes from where it opened: unrouting the name leaves it drawn there.
        cx.update(|_, cx| cx.global_mut::<MinibufferRouting>().set_routes(Vec::new()));
        cx.update(|_, cx| assert!(drawn_by_minibuffer("routed", cx)));
        layer.update_in(&mut cx, |layer, window, cx| {
            assert!(layer.hide_minibuffer_modal(window, cx))
        });

        open_prompt(&layer, "plain", PromptPlacement::Picker, &mut cx);
        assert_eq!(placement(&layer, &mut cx), Some(Placement::Centered));
        cx.update(|_, cx| {
            assert!(!drawn_by_minibuffer("plain", cx));
            assert!(!drawn_by_minibuffer("routed", cx));
        });
        layer.update_in(&mut cx, |layer, window, cx| {
            assert!(!layer.hide_minibuffer_modal(window, cx));
            assert!(!layer.focus_minibuffer_modal(window, cx));
        });
        assert_eq!(placement(&layer, &mut cx), Some(Placement::Centered));
    }
}
