//! One runners buffer per project, by slug: its kind, its registration and its removal on kill.

use std::collections::HashMap;
use std::rc::Rc;

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferKind, LiveBuffers};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, RestoreRecord, ShowRule};
use gpui::{App, AppContext as _, Entity, Global, SharedString, Task, Window};
use workspace::Workspace;
use workspace::item::ItemHandle;

use crate::RUNNERS_MODE;
use crate::clock::Clock;
use crate::model::RunnersModel;
use crate::view::RunnersView;

/// The one buffer of each project, by slug, with its model.
#[derive(Default)]
pub struct RunnersBuffers(HashMap<String, (BufferId, Entity<RunnersModel>)>);

impl Global for RunnersBuffers {}

impl RunnersBuffers {
    /// The buffer and model of `slug`, when it has a live one.
    pub fn get(slug: &str, cx: &App) -> Option<(BufferId, Entity<RunnersModel>)> {
        let (id, model) = cx.try_global::<Self>()?.0.get(slug)?.clone();
        LiveBuffers::global(cx)?.read(cx).kind(id)?;
        Some((id, model))
    }

    /// The models of every project with a live buffer.
    pub(crate) fn live_models(cx: &App) -> Vec<Entity<RunnersModel>> {
        let Some(buffers) = cx.try_global::<Self>() else {
            return Vec::new();
        };
        let Some(registry) = LiveBuffers::global(cx) else {
            return Vec::new();
        };
        buffers
            .0
            .values()
            .filter(|(id, _)| registry.read(cx).kind(*id).is_some())
            .map(|(_, model)| model.clone())
            .collect()
    }

    /// How many projects have an entry, live or stale.
    pub fn len(cx: &App) -> usize {
        cx.try_global::<Self>().map_or(0, |buffers| buffers.0.len())
    }
}

struct RunnersKind {
    slug: String,
    model: Entity<RunnersModel>,
}

impl BufferKind for RunnersKind {
    fn kind_name(&self) -> &'static str {
        "runners"
    }

    fn name(&self, _: &App) -> SharedString {
        buffer_name(&self.slug)
    }

    fn major_mode(&self, _: &App) -> ModeName {
        ModeName::new(RUNNERS_MODE)
    }

    fn show_rule(&self) -> ShowRule {
        ShowRule::Twice
    }

    fn new_view(
        &self,
        _: &Entity<Workspace>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Box<dyn ItemHandle>> {
        let model = self.model.clone();
        let view = cx.new(|cx| RunnersView::new(model, window, cx));
        Some(Box::new(view))
    }

    fn kill_check(&self, _: &App) -> KillCheck {
        KillCheck::Clean
    }

    fn kill(&self, _: &mut Window, cx: &mut App) -> Task<Result<()>> {
        // Drop the slug's entry, and with it the model and every task it owns, when it is still
        // this buffer's.
        let buffers = cx.default_global::<RunnersBuffers>();
        if buffers
            .0
            .get(&self.slug)
            .is_some_and(|(_, model)| *model == self.model)
        {
            buffers.0.remove(&self.slug);
        }
        Task::ready(Ok(()))
    }

    fn has_live_process(&self, _: &App) -> bool {
        false
    }

    fn restore_record(&self, _: &App) -> Option<RestoreRecord> {
        None
    }
}

/// The buffer name of the project `slug`.
pub fn buffer_name(slug: &str) -> SharedString {
    SharedString::from(format!("*runners: {slug}*"))
}

/// The clock new models read; tests install a fixed one.
struct ClockFactory(Rc<dyn Fn(&App) -> Clock>);

impl Global for ClockFactory {}

/// Makes `clock` the clock of every model made from now on.
#[doc(hidden)]
pub fn set_clock(clock: impl Fn(&App) -> Clock + 'static, cx: &mut App) {
    cx.set_global(ClockFactory(Rc::new(clock)));
}

fn new_clock(cx: &App) -> Clock {
    match cx.try_global::<ClockFactory>() {
        Some(factory) => (factory.0.clone())(cx),
        None => Clock::system(cx.background_executor().clone()),
    }
}

/// Why the project `slug` has no buffer here.
pub fn not_open_message(slug: &str) -> String {
    format!("project {slug} is not open here")
}

/// The id and model of the buffer of `slug`, registered on first use, after a kill, or when the
/// entry's buffer went without one. `Err` when the project is not open in this process.
pub(crate) fn runners_buffer(
    slug: &str,
    cx: &mut App,
) -> Result<(BufferId, Entity<RunnersModel>), String> {
    let Some(source) = crate::source::source_of(slug, cx) else {
        return Err(not_open_message(slug));
    };
    let registry = LiveBuffers::global(cx).ok_or_else(|| "buffers are not ready".to_string())?;
    if let Some((id, model)) = cx.default_global::<RunnersBuffers>().0.get(slug).cloned() {
        if registry.read(cx).kind(id).is_some() {
            return Ok((id, model));
        }
        // The buffer went without a kill: drop the stale entry.
        cx.global_mut::<RunnersBuffers>().0.remove(slug);
    }
    let clock = new_clock(cx);
    let model = cx.new(|cx| RunnersModel::new(slug, source, clock, cx));
    let kind: Rc<dyn BufferKind> = Rc::new(RunnersKind {
        slug: slug.to_string(),
        model: model.clone(),
    });
    let id = live::register(kind, None, cx).ok_or_else(|| "buffers are not ready".to_string())?;
    cx.global_mut::<RunnersBuffers>()
        .0
        .insert(slug.to_string(), (id, model.clone()));
    Ok((id, model))
}

/// Shows the runners buffer of `slug` in the active pane of `workspace`, making it on first use;
/// says why when the project is not open here.
pub fn open_runners(slug: &str, workspace: &Entity<Workspace>, window: &mut Window, cx: &mut App) {
    match runners_buffer(slug, cx) {
        Ok((id, _)) => {
            let pane = workspace.read(cx).active_pane().clone();
            live::show(id, workspace, &pane, window, cx);
        }
        Err(message) => bongos_minibuffer::message(window, cx, message),
    }
}
