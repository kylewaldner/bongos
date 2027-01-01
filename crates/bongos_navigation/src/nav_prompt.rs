//! The builder the navigation prompts share: a completing-read session with a preview driver, the
//! M-o pane choices and an open handler, wired in one order.

use std::rc::Rc;

use bongos_minibuffer::{Outcome, Session, SessionHandle, Source, Value};
use gpui::{App, AppContext as _, Entity, Window};
use workspace::{Pane, Workspace};

use crate::preview::{PreviewSession, PreviewTarget};
use crate::target::add_pane_choices_where;

type MapPreview = Rc<dyn Fn(&Value, &mut App) -> Option<PreviewTarget>>;
type SessionProvider = Rc<dyn Fn(bool, &mut App) -> Option<Entity<PreviewSession>>>;
type OnConfirm = Box<dyn FnOnce(Outcome, &mut Window, &mut App)>;
type OnChoice = Rc<dyn Fn(Value, Entity<Pane>, &mut Window, &mut App)>;
type Configure = Box<dyn FnOnce(Session) -> Session>;

/// A navigation prompt being built.
pub struct NavPrompt {
    workspace: Entity<Workspace>,
    host: &'static str,
    prompt: String,
    source: Source,
    map: Option<MapPreview>,
    provider: Option<SessionProvider>,
    pane_choices: Option<(Rc<dyn Fn(&Value) -> bool>, OnChoice)>,
    on_confirm: Option<OnConfirm>,
    configure: Option<Configure>,
}

/// An opened [`NavPrompt`].
pub struct OpenedNavPrompt {
    pub handle: SessionHandle,
    /// The preview session `open` made; `None` when the prompt supplied its own with
    /// [`NavPrompt::preview_session`].
    pub preview: Option<Entity<PreviewSession>>,
}

impl NavPrompt {
    pub fn new(
        workspace: &Entity<Workspace>,
        host: &'static str,
        prompt: impl Into<String>,
        source: Source,
    ) -> Self {
        Self {
            workspace: workspace.clone(),
            host,
            prompt: prompt.into(),
            source,
            map: None,
            provider: None,
            pane_choices: None,
            on_confirm: None,
            configure: None,
        }
    }

    /// Previews each highlighted row as the target `map` returns for its value, and nothing when
    /// it returns `None`.
    pub fn preview(
        mut self,
        map: impl Fn(&Value, &mut App) -> Option<PreviewTarget> + 'static,
    ) -> Self {
        self.map = Some(Rc::new(map));
        self
    }

    /// Takes the preview session from `provider` (see [`PreviewSession::driver`]) instead of
    /// making one when the prompt opens.
    pub fn preview_session(
        mut self,
        provider: impl Fn(bool, &mut App) -> Option<Entity<PreviewSession>> + 'static,
    ) -> Self {
        self.provider = Some(Rc::new(provider));
        self
    }

    /// Adds the M-o pane entries; `on_choice` opens a row in the pane chosen, and a row for which
    /// `uses_pane` is false opens in the default pane.
    pub fn pane_choices(
        mut self,
        uses_pane: impl Fn(&Value) -> bool + 'static,
        on_choice: impl Fn(Value, Entity<Pane>, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.pane_choices = Some((Rc::new(uses_pane), Rc::new(on_choice)));
        self
    }

    pub fn on_confirm(
        mut self,
        open: impl FnOnce(Outcome, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_confirm = Some(Box::new(open));
        self
    }

    /// Adjusts the session after the preview is wired and before the confirm handler and the pane
    /// choices are added (key context, free input, initial input).
    pub fn configure(mut self, configure: impl FnOnce(Session) -> Session + 'static) -> Self {
        self.configure = Some(Box::new(configure));
        self
    }

    pub fn open(self, window: &mut Window, cx: &mut App) -> OpenedNavPrompt {
        let Self {
            workspace,
            host,
            prompt,
            source,
            map,
            provider,
            pane_choices,
            on_confirm,
            configure,
        } = self;
        let mut made = None;
        let provider: Option<SessionProvider> = match provider {
            Some(provider) => Some(provider),
            None => {
                let preview = cx.new(|cx| PreviewSession::new(&workspace, cx));
                made = Some(preview.clone());
                Some(Rc::new(move |_, _| Some(preview.clone())))
            }
        };
        let mut session = Session::completing_read(host, prompt).source(source);
        if let (Some(provider), Some(map)) = (provider, map) {
            session = session.on_preview(PreviewSession::driver(
                move |create, cx| provider(create, cx),
                move |value, cx| map(value, cx),
            ));
        }
        if let Some(configure) = configure {
            session = configure(session);
        }
        if let Some(on_confirm) = on_confirm {
            session = session.on_confirm(on_confirm);
        }
        if let Some((uses_pane, on_choice)) = pane_choices {
            session = add_pane_choices_where(
                session,
                workspace.downgrade(),
                move |value| uses_pane(value),
                move |value, pane, window, cx| on_choice(value, pane, window, cx),
            );
        }
        let handle = workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::open(workspace, session, window, cx)
        });
        OpenedNavPrompt {
            handle,
            preview: made,
        }
    }
}

#[cfg(test)]
#[path = "nav_prompt_tests.rs"]
mod tests;
