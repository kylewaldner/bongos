//! The handlers of `project: authority`, `project: refresh from remote`,
//! `project: hand over authority` and `project: break lock`. The four actions are hidden from
//! the command palette and refuse while `project_authority.enabled` is off. The text and the
//! decisions of the last two are in `bongos_authority::commands`; a prefix argument makes
//! `hand over authority` a dry run and makes `break lock` offer every lock, not only the
//! expired ones.

use std::any::TypeId;
use std::sync::Arc;

use bongos_authority::commands::{
    self, Broke, Executed, Handoffs, LockSource, Prepared, RealHandoffs,
};
use bongos_authority::engine_id;
use bongos_authority::github::GithubAuthority;
use bongos_authority::handoff::HandoffConfig;
use bongos_authority::locks::{LockView, RemoteLocks};
use bongos_authority::view::{
    self, AttentionSink, Facts, LOCAL, OpenedView, ViewSystem as _, post_needs_you,
};
use bongos_emacs::prefix_arg::{self, Meaning};
use bongos_project_repo::{AuthoritySettings, AuthoritySystem, ProjectRepo};
use bongos_work_model::PersonAtKeyboard;
use bongos_workflow_model::Attention;
use gpui::{Action as _, App, AppContext as _, Context, Window};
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
        .register_action(|w, _: &project::HandOverAuthority, window, cx| {
            let dry_run = prefix_arg::take(window, cx).is_some();
            if guarded(w, cx) {
                hand_over_authority(dry_run, w, window, cx)
            }
        })
        .register_action(|w, _: &project::BreakLock, window, cx| {
            let all = prefix_arg::take(window, cx).is_some();
            if guarded(w, cx) {
                break_lock(all, w, window, cx)
            }
        });
}

/// Declares that the handlers of `project: hand over authority` and `project: break lock` read
/// the prefix argument.
pub fn init(cx: &mut App) {
    for name in [
        project::HandOverAuthority::name_for_type(),
        project::BreakLock::name_for_type(),
    ] {
        prefix_arg::declare(cx, name, Meaning::Reads);
    }
}

/// Whether the action may go on; otherwise a toast says why.
fn guarded(workspace: &mut Workspace, cx: &mut Context<Workspace>) -> bool {
    if authority_enabled(cx) {
        return true;
    }
    show_toast(workspace, OFF.to_string(), cx);
    false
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

/// Opens `text` in a read-only buffer and says its first line in a toast.
fn show_text(
    workspace: &mut Workspace,
    title: &'static str,
    text: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let first = text.lines().next().unwrap_or_default().to_string();
    open_read_only(workspace, title, text, window, cx);
    show_toast(workspace, first, cx);
}

/// What a background step says in the workspace when it is done.
fn say(
    workspace: &gpui::WeakEntity<Workspace>,
    message: String,
    cx: &mut gpui::AsyncWindowContext,
) {
    workspace
        .update(cx, |workspace, cx| show_toast(workspace, message, cx))
        .log_err();
}

fn hand_over_authority(
    dry_run: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_repo(workspace, window, cx, move |repo, _, window, cx| {
        let settings = AuthoritySettings::get_global(cx).clone();
        let executor = cx.background_executor().clone();
        let opening = {
            let repo = repo.clone();
            let settings = settings.clone();
            cx.background_spawn(async move {
                let system = open_system(&repo, &settings)?;
                let record = system.record();
                anyhow::Ok((record.system.clone(), record.remote.clone()))
            })
        };
        cx.spawn_in(window, async move |workspace, cx| {
            let (system, remote) = match opening.await {
                Ok(opened) => opened,
                Err(error) => {
                    say(&workspace, format!("Hand over authority: {error:#}"), cx);
                    return;
                }
            };
            let Some(direction) = commands::Direction::from_system(&system) else {
                say(
                    &workspace,
                    format!("Hand over authority: the authority `{system}` has no handoff"),
                    cx,
                );
                return;
            };
            let remote = remote
                .filter(|remote| !remote.trim().is_empty())
                .or_else(|| repo.location().remote.clone())
                .unwrap_or_else(|| "origin".to_string());
            let engine = match this_engine() {
                Ok(engine) => engine,
                Err(error) => {
                    say(&workspace, format!("Hand over authority: {error:#}"), cx);
                    return;
                }
            };
            workspace
                .update_in(cx, |workspace, window, cx| {
                    let label = format!("Hand over authority to {}", direction.target_system());
                    modals::pick(
                        workspace,
                        "Hand over authority to",
                        vec![direction.target_system().to_string()],
                        0,
                        Box::new(move |_, _, window, cx| {
                            let config =
                                HandoffConfig::new(repo, engine, remote, executor, settings);
                            let person = PersonAtKeyboard::from_action(window, cx);
                            let handoffs: Arc<dyn Handoffs> =
                                Arc::new(RealHandoffs::new(config, system, now(), Some(person)));
                            plan_hand_over(handoffs, dry_run, label, window, cx);
                        }),
                        window,
                        cx,
                    );
                })
                .log_err();
        })
        .detach();
    });
}

/// Plans the handoff, shows the plan or the refusal, and for a real run asks to confirm.
fn plan_hand_over(
    handoffs: Arc<dyn Handoffs>,
    dry_run: bool,
    label: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let planning = {
        let handoffs = handoffs.clone();
        cx.background_spawn(async move { commands::prepare(handoffs.as_ref(), dry_run).await })
    };
    cx.spawn_in(window, async move |workspace, cx| {
        let prepared = planning.await;
        workspace
            .update_in(cx, |workspace, window, cx| match prepared {
                Prepared::Stopped(text) | Prepared::DryRun(text) => {
                    show_text(workspace, "Hand over authority", text, window, cx)
                }
                Prepared::Confirm { plan, .. } => {
                    open_read_only(workspace, "Hand over authority", plan, window, cx);
                    modals::pick(
                        workspace,
                        format!("{label}?"),
                        vec!["Confirm".to_string(), "Cancel".to_string()],
                        1,
                        Box::new(move |choice, _, window, cx| {
                            run_hand_over(handoffs, choice == 0, window, cx)
                        }),
                        window,
                        cx,
                    );
                }
            })
            .log_err();
    })
    .detach();
}

/// Runs the handoff once confirmed and shows the progress list or why it stopped.
fn run_hand_over(
    handoffs: Arc<dyn Handoffs>,
    confirmed: bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !confirmed {
        return;
    }
    let running =
        cx.background_spawn(async move { commands::execute(handoffs.as_ref(), confirmed).await });
    cx.spawn_in(window, async move |workspace, cx| {
        let text = match running.await {
            Executed::Declined => return,
            Executed::Stopped(text) | Executed::Done(text) => text,
        };
        workspace
            .update_in(cx, |workspace, window, cx| {
                show_text(workspace, "Hand over authority", text, window, cx)
            })
            .log_err();
    })
    .detach();
}

fn break_lock(
    all: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    with_repo(workspace, window, cx, move |repo, _, window, cx| {
        let settings = AuthoritySettings::get_global(cx).clone();
        let listing = cx.background_spawn(async move {
            let system = open_system(&repo, &settings)?;
            let Some(github) = system
                .as_any()
                .and_then(|any| any.downcast_ref::<GithubAuthority>())
            else {
                anyhow::bail!(
                    "there are no locks under the {} authority",
                    system.record().system
                );
            };
            let locks = github.remote_locks().clone();
            let views = LockSource::views(&locks).await?;
            anyhow::Ok((locks, views))
        });
        cx.spawn_in(window, async move |workspace, cx| {
            let (locks, views) = match listing.await {
                Ok(listed) => listed,
                Err(error) => {
                    say(&workspace, format!("Break lock: {error:#}"), cx);
                    return;
                }
            };
            let held = views.len();
            let offered = commands::offered(views, all);
            if offered.is_empty() {
                say(&workspace, commands::no_locks_text(all, held), cx);
                return;
            }
            workspace
                .update_in(cx, |workspace, window, cx| {
                    choose_lock(locks, offered, workspace, window, cx)
                })
                .log_err();
        })
        .detach();
    });
}

fn choose_lock(
    locks: RemoteLocks,
    offered: Vec<LockView>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let labels = offered.iter().map(commands::lock_label).collect();
    modals::pick(
        workspace,
        "Break lock",
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            let Some(view) = offered.into_iter().nth(index) else {
                return;
            };
            let question = format!("Break lock? {}", commands::lock_label(&view));
            modals::pick(
                workspace,
                question,
                vec!["Break it".to_string(), "Cancel".to_string()],
                1,
                Box::new(move |choice, _, window, cx| {
                    let broken = cx.background_spawn(async move {
                        commands::break_confirmed(&locks, &view, choice == 0).await
                    });
                    cx.spawn_in(window, async move |workspace, cx| match broken.await {
                        Broke::Declined => {}
                        Broke::Broken(text) | Broke::Contention(text) | Broke::Failed(text) => {
                            say(&workspace, text, cx)
                        }
                    })
                    .detach();
                }),
                window,
                cx,
            );
        }),
        window,
        cx,
    );
}
