//! The handlers of `project: authority` and `project: refresh from remote`, and the stubs of
//! `project: hand over authority` and `project: break lock`. The four actions are hidden from
//! the command palette and refuse while `project_authority.enabled` is off.

use std::any::TypeId;
use std::sync::Arc;

use bongos_authority::engine_id;
use bongos_authority::view::{
    self, AttentionSink, Facts, LOCAL, OpenedView, ViewSystem as _, post_needs_you,
};
use bongos_project_repo::{AuthoritySettings, AuthoritySystem, ProjectRepo};
use bongos_work_model::PersonAtKeyboard;
use bongos_workflow_model::Attention;
use gpui::{AppContext as _, Context, Window};
use parking_lot::Mutex;
use settings::Settings as _;
use util::ResultExt as _;
use workspace::Workspace;

use crate::actions::project;
use crate::backup_commands::open_read_only;
use crate::commands::show_toast;
use crate::modals;
use crate::working_copy_commands::{now, with_repo};

/// Every action type this module registers.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<project::ShowAuthority>(),
        TypeId::of::<project::HandOverAuthority>(),
        TypeId::of::<project::RefreshFromRemote>(),
        TypeId::of::<project::BreakLock>(),
    ]
}

/// What the actions say while project authority is off.
pub const OFF: &str = "Project authority is off (project_authority.enabled)";

/// Whether project authority is on.
pub fn authority_enabled(cx: &gpui::App) -> bool {
    AuthoritySettings::try_get(cx).is_some_and(|settings| settings.enabled)
}

pub fn register(workspace: &mut Workspace) {
    workspace
        .register_action(|w, _: &project::ShowAuthority, window, cx| {
            if guarded(w, cx) {
                show_authority(w, window, cx)
            }
        })
        .register_action(|w, _: &project::RefreshFromRemote, window, cx| {
            if guarded(w, cx) {
                refresh_from_remote(w, window, cx)
            }
        })
        .register_action(|w, _: &project::HandOverAuthority, _, cx| {
            if guarded(w, cx) {
                not_yet(w, "Hand over authority", cx)
            }
        })
        .register_action(|w, _: &project::BreakLock, _, cx| {
            if guarded(w, cx) {
                not_yet(w, "Break lock", cx)
            }
        });
}

/// Whether the action may go on; otherwise a toast says why.
fn guarded(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    if authority_enabled(cx) {
        return true;
    }
    show_toast(workspace, OFF.to_string(), cx);
    false
}

fn not_yet(workspace: &mut Workspace, name: &str, cx: &mut Context<Workspace>) {
    show_toast(
        workspace,
        format!("{name} is not available in this build yet"),
        cx,
    );
}

/// The authority system of `repo`, opened now when it is not yet.
fn open_system(
    repo: &ProjectRepo,
    settings: &AuthoritySettings,
) -> anyhow::Result<Arc<dyn AuthoritySystem>> {
    if let Some(opened) = repo.opened_authority() {
        return Ok(opened);
    }
    repo.authority(this_engine()?, settings)
}

/// This machine's engine id, kept in the state directory (made there the first time).
pub fn this_engine() -> anyhow::Result<bongos_project_repo_model::authority::EngineId> {
    engine_id::load_or_create(paths::state_dir(), |name| std::env::var(name).ok())
}

/// Collects the attention items posted, to show where a person looks.
#[derive(Default)]
struct Collected(Mutex<Vec<Attention>>);

impl AttentionSink for Collected {
    fn post(&self, _project_id: &str, attention: Attention) {
        self.0.lock().push(attention);
    }
}

/// The text of the attention items `system` has now.
fn attention_text(system: &dyn view::ViewSystem, project_id: &str) -> Vec<String> {
    let sink = Collected::default();
    post_needs_you(system, project_id, &sink);
    let items = sink.0.lock();
    items.iter().map(|item| item.text().to_string()).collect()
}

fn show_authority(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    with_repo(workspace, window, cx, |repo, _, window, cx| {
        let settings = AuthoritySettings::get_global(cx).clone();
        let project_id = repo.location().id.clone();
        let collected = cx.background_spawn(async move {
            let system = open_system(&repo, &settings)?;
            let facts = view::collect(&OpenedView(system.clone())).await;
            let attention = attention_text(&OpenedView(system.clone()), &project_id);
            anyhow::Ok((system, facts, attention))
        });
        cx.spawn_in(window, async move |workspace, cx| {
            let (system, facts, attention) = match collected.await {
                Ok(collected) => collected,
                Err(error) => {
                    workspace
                        .update(cx, |workspace, cx| {
                            show_toast(workspace, format!("Authority: {error:#}"), cx)
                        })
                        .log_err();
                    return;
                }
            };
            workspace
                .update_in(cx, |workspace, window, cx| {
                    present(system, &facts, attention, workspace, window, cx)
                })
                .log_err();
        })
        .detach();
    });
}

/// Opens the authority view and, for a stopped flip, tells the person and asks to confirm it.
fn present(
    system: Arc<dyn AuthoritySystem>,
    facts: &Facts,
    attention: Vec<String>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let rows = view::render(facts, now().timestamp().max(0) as u64);
    open_read_only(workspace, "Authority", rows.text(), window, cx);
    if let Some(text) = attention.first() {
        show_toast(workspace, text.clone(), cx);
    }
    let Some(button) = rows.confirm else {
        return;
    };
    modals::pick(
        workspace,
        button.label.clone(),
        vec!["Confirm".to_string(), "Cancel".to_string()],
        1,
        Box::new(move |choice, _, window, cx| {
            if choice != 0 {
                return;
            }
            let person = PersonAtKeyboard::from_action(window, cx);
            let confirming = OpenedView(system).confirm_flip(person, button.commit);
            let confirmed = cx.background_spawn(confirming);
            cx.spawn(async move |workspace, cx| {
                let message = match confirmed.await {
                    Ok(_) => "Confirmed the handoff; writes can go on".to_string(),
                    Err(error) => format!("Confirm handoff: {error:#}"),
                };
                workspace
                    .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                    .log_err();
            })
            .detach();
        }),
        window,
        cx,
    );
}

fn refresh_from_remote(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_repo(workspace, window, cx, |repo, _, window, cx| {
        let settings = AuthoritySettings::get_global(cx).clone();
        let project_id = repo.location().id.clone();
        let refreshed = cx.background_spawn(async move {
            let view = OpenedView(open_system(&repo, &settings)?);
            let system = view.system();
            if system == LOCAL {
                return anyhow::Ok(view::refresh_text(&system, &Ok(Default::default())));
            }
            let outcome = view.refresh().await;
            let mut text = view::refresh_text(&system, &outcome);
            for item in attention_text(&view, &project_id) {
                text.push_str(&format!("; {item}"));
            }
            Ok(text)
        });
        cx.spawn_in(window, async move |workspace, cx| {
            let message = match refreshed.await {
                Ok(text) => text,
                Err(error) => format!("Refresh from remote: {error:#}"),
            };
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                .log_err();
        })
        .detach();
    });
}
