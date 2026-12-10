//! The handlers the publish actions route to while `diagram.publish` is true. Each acts on the
//! diagram tab open now: `diagram: publish` runs the publish flow ([`super::flow`]),
//! `diagram: open published` opens the recorded page and `diagram: unpublish` takes it down.

use std::any::Any;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram_share::result::UrlPolicy;
use bongos_diagram_share::summary::SummaryMode;
use bongos_review_model::clock::SystemClock;
use bongos_work::WorkStore;
use bongos_work_model::Visibility;
use futures::channel::oneshot;
use gpui::{
    AnyWindowHandle, App, AppContext as _, ClipboardItem, Context, Entity, Task, WeakEntity, Window,
};
use settings::Settings as _;
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::publish::{OpenPublished, Publish, Unpublish};
use crate::actions::{NO_DIAGRAM_MESSAGE, show_toast};
use crate::publish::flow::{
    self, DELETE_CHOICE, KEEP_CHOICE, PublishEnv, PublishPorts, PublishTarget, StoreRecord,
};
use crate::publish::html_export::{self, BuiltHtml};
use crate::publish::skill_run::ChatSkillRunner;
use crate::publish::snapshot::ShareRules;
use crate::store::DiagramStore;
use crate::view::DiagramView;

/// Runs the handler of the publish action `action`; other actions are left alone.
pub(crate) fn handle(
    workspace: &mut Workspace,
    action: &dyn Any,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if action.is::<Publish>() {
        publish(workspace, window, cx);
    } else if action.is::<OpenPublished>() {
        open_published(workspace, window, cx);
    } else if action.is::<Unpublish>() {
        unpublish(workspace, window, cx);
    }
}

/// The diagram of the tab open now and what a flow on it runs with; `None` (after a toast) when no
/// diagram tab is open.
fn diagram_env(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<(PublishTarget, PublishEnv)> {
    let (Some(view), Some(store)) = (
        workspace.active_item_as::<DiagramView>(cx),
        DiagramStore::global(cx),
    ) else {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return None;
    };
    let (row, task_dir, title) = view.read_with(cx, |view, _| {
        let row = view.row();
        let title = view
            .diagram()
            .and_then(|diagram| diagram.bongos.as_ref()?.title.clone())
            .filter(|title| !title.trim().is_empty())
            .unwrap_or_else(|| row.slug.clone());
        (row, view.task_dir().clone(), title)
    });
    let settings = DiagramSettings::get_global(cx);
    let timeout = Duration::from_secs(settings.publish_timeout_secs.max(1).into());
    let policy = UrlPolicy {
        hosts: settings.publish_hosts.clone(),
    };
    let target = PublishTarget {
        task_dir: task_dir.clone(),
        task_id: row.task_id.clone(),
        slug: row.slug.clone(),
        title,
    };
    let ports = AppPorts {
        workspace: cx.entity().downgrade(),
        window: window.window_handle(),
        view,
        task_id: row.task_id,
        slug: row.slug.clone(),
    };
    let env = PublishEnv {
        ports: Rc::new(ports),
        record: Rc::new(StoreRecord {
            store,
            task_dir,
            slug: row.slug,
        }),
        runner: Rc::new(ChatSkillRunner::app(cx.entity().downgrade())),
        clock: Arc::new(SystemClock),
        timeout,
        policy,
    };
    Some((target, env))
}

/// `diagram: publish`: publishes the diagram of the tab open now.
pub fn publish(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some((target, env)) = diagram_env(workspace, window, cx) {
        flow::publish(target, env, cx).detach();
    }
}

/// `diagram: open published`: opens the page of the diagram of the tab open now.
pub fn open_published(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some((target, env)) = diagram_env(workspace, window, cx) {
        flow::open_published(&target, env.ports.as_ref(), env.record.as_ref(), cx);
    }
}

/// `diagram: unpublish`: takes down the page of the diagram of the tab open now.
pub fn unpublish(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if let Some((target, env)) = diagram_env(workspace, window, cx) {
        flow::unpublish(target, env, cx).detach();
    }
}

/// The app around a publish started from a diagram tab of a workspace.
struct AppPorts {
    workspace: WeakEntity<Workspace>,
    window: AnyWindowHandle,
    view: Entity<DiagramView>,
    task_id: String,
    slug: String,
}

impl AppPorts {
    /// Opens a pick of `choices` titled `prompt` on the workspace; resolves to the index chosen,
    /// `None` for Escape or a closed window, which drop the continuation.
    fn pick(&self, prompt: String, choices: Vec<String>, cx: &mut App) -> Task<Option<usize>> {
        let (sender, receiver) = oneshot::channel();
        let workspace = self.workspace.clone();
        self.window
            .update(cx, |_, window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        bongos_work::pick(
                            workspace,
                            prompt,
                            choices,
                            0,
                            Box::new(move |index, _, _, _| {
                                sender.send(index).ok();
                            }),
                            window,
                            cx,
                        )
                    })
                    .ok();
            })
            .ok();
        cx.background_spawn(async move { receiver.await.ok() })
    }
}

impl PublishPorts for AppPorts {
    fn human_only(&self, cx: &App) -> bool {
        let task = WorkStore::global(cx)
            .and_then(|work| work.read(cx).snapshot())
            .and_then(|tree| tree.task_by_id(&self.task_id).cloned());
        task.is_none_or(|task| {
            ShareRules::of_task(&task, &self.slug).diagram_visibility() == Visibility::HumanOnly
        })
    }

    fn build(&self, cx: &mut App) -> Task<Result<BuiltHtml, String>> {
        let probe = html_export::repo_probe(cx);
        html_export::build_html(&self.view, probe, cx)
    }

    fn confirm(&self, summary: String, mode: SummaryMode, cx: &mut App) -> Task<bool> {
        let (sender, receiver) = oneshot::channel();
        let (workspace, slug) = (self.workspace.clone(), self.slug.clone());
        // A Cancel, an Escape or a closed window drops the sender, which reads as Cancel.
        self.window
            .update(cx, |_, window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        html_export::confirm(
                            workspace,
                            &slug,
                            mode,
                            summary,
                            Box::new(move |(), _, _, _| {
                                sender.send(()).ok();
                            }),
                            window,
                            cx,
                        )
                    })
                    .ok();
            })
            .ok();
        cx.background_spawn(async move { receiver.await.is_ok() })
    }

    fn message(&self, text: String, cx: &mut App) {
        // Deferred: a refusal is shown while the handler still updates the workspace.
        let workspace = self.workspace.clone();
        cx.defer(move |cx| {
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, text, cx))
                .ok();
        });
    }

    fn copy(&self, text: String, cx: &mut App) {
        cx.write_to_clipboard(ClipboardItem::new_string(text));
    }

    fn choose_delete(&self, title: String, url: String, cx: &mut App) -> Task<bool> {
        let choices = vec![DELETE_CHOICE.to_string(), KEEP_CHOICE.to_string()];
        let picked = self.pick(format!("Unpublished {title}: {url}"), choices, cx);
        cx.background_spawn(async move { picked.await == Some(0) })
    }

    fn open_url(&self, url: &str, cx: &mut App) {
        cx.open_url(url);
    }
}

#[cfg(test)]
#[path = "commands_tests.rs"]
mod tests;
