//! The actions of pools, queues, triggers and hooks, hidden from the command palette while
//! `pools.enabled` is false (and showing a toast that pools are off when dispatched by name).
//!
//! - `queue: show` opens the [`QueueView`] of a queue (asking which in the minibuffer when
//!   several exist), `queue: push`, `queue: requeue` and `queue: close` ask for what the writer
//!   needs and send the host command of the `queue` namespace.
//! - `trigger: show` opens a read-only buffer with each trigger, `hook: show` one with each lane
//!   kind's hooks and their last runs, `trigger: fire` asks for the trigger and fires it.
//! - `pool: release` frees a hold by hand through the `pool` host command, after asking
//!   "Release <pool> held by <holder> for <time>? The holder keeps running." It offers the holds
//!   in a picker unless the Lanes view's Pools section named the one at point.
//! - `pool: dump` writes the pools' state to `pools.txt` in the logs folder.
//!
//! The writer holds the project's pools, queues and triggers, so every change goes through
//! `EngineAccess::extension`; the texts the buffers show are read from the project's store, as the
//! Lanes view's sections do.

use std::any::TypeId;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_engine_host::{EngineAccess, EngineAccesses};
use bongos_lanes_ui::{SectionActions, open_text_buffer};
use bongos_pools_model::{Item, ItemState};
use bongos_project_repo::ProjectRepo;
use bongos_work::Then;
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use chrono::{DateTime, Utc};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Context, Entity, Global, Window};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{MultiWorkspace, Toast, Workspace};

use crate::queue_view::{HostQueueSource, QueueSource, QueueView, QueueViewEvent, show_queue_view};
use bongos_pools::hooks::{HOOKS_NAMESPACE, HookRecord};
use bongos_pools::lanes_sections::{
    POOL_RELEASE, PoolsViewSource, QUEUE_SHOW, TRIGGER_SHOW, queue_names,
};
use bongos_pools::triggers::TRIGGERS_COMMANDS;
use bongos_pools::{
    HoldFacts, holds_of, hook_show_text, next_slots, pools_dump_text, release_question,
    trigger_show_text,
};
use bongos_pools::{PoolsSettings, QueuesSettings};

pub mod pool {
    use gpui::actions;

    actions!(
        pool,
        [
            /// Releases a pool's hold by hand; the holder keeps running.
            Release,
            /// Writes the pools' state to a file in the logs folder, for debugging.
            Dump,
        ]
    );
}

pub mod queue {
    use gpui::actions;

    actions!(
        queue,
        [
            /// Shows the items of a queue, by state.
            Show,
            /// Makes an exhausted or closed item open again.
            Requeue,
            /// Pushes an item onto a queue.
            Push,
            /// Closes an open or exhausted item with a reason.
            Close,
            /// Opens the run of the claim of the item at point.
            OpenRun,
            /// Reads the queue again.
            Refresh,
            /// Shows or hides the failures of the item at point.
            ToggleItem,
        ]
    );
}

pub mod trigger {
    use gpui::actions;

    actions!(
        trigger,
        [
            /// Shows each trigger, its next and last firing and its history.
            Show,
            /// Fires a trigger by hand.
            Fire,
        ]
    );
}

pub mod hook {
    use gpui::actions;

    actions!(
        hook,
        [
            /// Shows the hooks of each lane kind and their last runs.
            Show,
        ]
    );
}

/// The toast an action shows while `pools.enabled` is false.
pub const OFF_MESSAGE: &str = "Pools are off (pools.enabled)";

/// The toast of an action with no single project repository open in the window.
pub const ONE_PROJECT_MESSAGE: &str = "Open one project repository to use pools";

/// The file `pool: dump` writes in the logs folder.
pub const DUMP_FILE: &str = "pools.txt";

/// The choices of the release confirmation; the first releases.
pub const RELEASE_CHOICES: [&str; 2] = ["Release", "Keep holding"];

/// Every action of this feature, for hiding them from the command palette.
pub fn action_types() -> Vec<TypeId> {
    vec![
        TypeId::of::<pool::Release>(),
        TypeId::of::<pool::Dump>(),
        TypeId::of::<queue::Show>(),
        TypeId::of::<queue::Requeue>(),
        TypeId::of::<queue::Push>(),
        TypeId::of::<queue::Close>(),
        TypeId::of::<queue::OpenRun>(),
        TypeId::of::<queue::Refresh>(),
        TypeId::of::<queue::ToggleItem>(),
        TypeId::of::<trigger::Show>(),
        TypeId::of::<trigger::Fire>(),
        TypeId::of::<hook::Show>(),
    ]
}

/// Hides the actions from the command palette while `pools.enabled` is false and shows them while
/// it is true. Call after `command_palette_hooks::init` and [`crate::init`].
pub fn init_palette(cx: &mut App) {
    sync_palette(cx);
    cx.observe_global::<SettingsStore>(sync_palette).detach();
}

fn sync_palette(cx: &mut App) {
    let enabled = PoolsSettings::get_global(cx).enabled;
    let types = action_types();
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if enabled {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}

/// The message of the last toast, for tests.
#[cfg(test)]
pub(crate) struct LastToast(pub String);

#[cfg(test)]
impl Global for LastToast {}

/// The choices of the list opened last, for tests.
#[cfg(test)]
pub(crate) struct LastChoices(pub Vec<String>);

#[cfg(test)]
impl Global for LastChoices {}

/// The placeholder (the question) of the list opened last, for tests.
#[cfg(test)]
pub(crate) struct LastPrompt(pub String);

#[cfg(test)]
impl Global for LastPrompt {}

/// The time the actions measure to; the clock of the machine unless a test sets one.
#[derive(Clone)]
pub struct ActionsClock(pub Rc<dyn Fn() -> DateTime<Utc>>);

impl Global for ActionsClock {}

fn clock(cx: &App) -> Rc<dyn Fn() -> DateTime<Utc>> {
    cx.try_global::<ActionsClock>()
        .map_or_else(|| Rc::new(Utc::now) as _, |clock| clock.0.clone())
}

/// A toast of the actions.
pub struct PoolsToast;

pub(crate) fn show_toast(workspace: &mut Workspace, message: &str, cx: &mut Context<Workspace>) {
    #[cfg(test)]
    cx.set_global(LastToast(message.to_string()));
    workspace.show_toast(
        Toast::new(NotificationId::unique::<PoolsToast>(), message.to_string()),
        cx,
    );
}

/// The only project repository open and the way to reach its writer.
fn sole_project(cx: &App) -> Option<(ProjectRepo, EngineAccess)> {
    let repos = bongos_work::OpenProjectRepos::listed(cx);
    let [project] = repos.as_slice() else {
        return None;
    };
    let repo = project.repo().clone();
    let access = EngineAccesses::get(&repo.location().id, cx)?;
    Some((repo, access))
}

/// The project's repository and writer access, or a toast saying why an action cannot go on.
fn gate(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<(ProjectRepo, EngineAccess)> {
    if !PoolsSettings::get_global(cx).enabled {
        show_toast(workspace, OFF_MESSAGE, cx);
        return None;
    }
    let found = sole_project(cx);
    if found.is_none() {
        show_toast(workspace, ONE_PROJECT_MESSAGE, cx);
    }
    found
}

fn source_of(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<Arc<dyn PoolsViewSource>> {
    let source = bongos_pools::view_source(cx);
    if source.is_none() {
        show_toast(workspace, OFF_MESSAGE, cx);
    }
    source
}

fn person(window: &mut Window, cx: &mut App) -> String {
    WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx))
        .author
        .name
}

fn pick(
    workspace: &mut Workspace,
    placeholder: String,
    choices: Vec<String>,
    then: Then<usize>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    #[cfg(test)]
    {
        cx.set_global(LastChoices(choices.clone()));
        cx.set_global(LastPrompt(placeholder.clone()));
    }
    bongos_work::pick(workspace, placeholder, choices, 0, then, window, cx);
}

/// Sends `payload` to the writer's `namespace` command and hands the answer to `then`; an error is
/// shown as a toast.
fn request(
    access: &EngineAccess,
    namespace: &str,
    payload: Value,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: impl FnOnce(Value, &mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    let sending = access.extension(namespace, payload, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let answer = sending.await;
        workspace
            .update_in(cx, |workspace, window, cx| match answer {
                Ok(answer) => then(answer, workspace, window, cx),
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}

/// Sends a command and shows the message the writer answers with; the open queue views read again.
fn send_and_say(
    access: &EngineAccess,
    namespace: &str,
    payload: Value,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    request(
        access,
        namespace,
        payload,
        window,
        cx,
        |answer, workspace, _, cx| {
            let message = answer["message"].as_str().unwrap_or("done").to_string();
            show_toast(workspace, &message, cx);
            let views: Vec<Entity<QueueView>> = workspace.items_of_type::<QueueView>(cx).collect();
            for view in views {
                view.update(cx, |view, cx| view.refresh(cx));
            }
        },
    );
}

/// Lists `names`: none is a toast, one goes on at once, several are asked for in the minibuffer.
fn choose(
    what: &str,
    names: Vec<String>,
    workspace: &mut Workspace,
    then: Then<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match names.len() {
        0 => show_toast(workspace, &format!("No {what} is declared"), cx),
        1 => then(names[0].clone(), workspace, window, cx),
        _ => {
            let labels = names.clone();
            let then: Then<usize> = Box::new(move |index, workspace, window, cx| {
                if let Some(name) = names.get(index) {
                    then(name.clone(), workspace, window, cx);
                }
            });
            pick(workspace, capitalize(what), labels, then, window, cx);
        }
    }
}

fn capitalize(word: &str) -> String {
    let mut chars = word.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// Runs `then` with the facts of the project, read with its definitions.
fn with_facts(
    source: &Arc<dyn PoolsViewSource>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: impl FnOnce(bongos_pools::ViewFacts, &mut Workspace, &mut Window, &mut Context<Workspace>)
    + 'static,
) {
    let loading = source.load(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let facts = loading.await;
        workspace
            .update_in(cx, |workspace, window, cx| match facts {
                Ok(facts) => then(facts, workspace, window, cx),
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}

// ---- queue ----

/// Opens the queue view of `queue` with the point on the item `seq` (a flaky test's item, for
/// one), as `queue: show` would, once the queue has loaded.
pub fn show_queue_item(
    queue: &str,
    seq: u64,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let Some(facts) = source_of(workspace, cx) else {
        return;
    };
    let reader = Rc::new(HostQueueSource { access, facts });
    show_queue_item_from(queue, seq, reader, clock(cx), workspace, window, cx);
}

/// [`show_queue_item`] reading the queue through `reader`.
pub fn show_queue_item_from(
    queue: &str,
    seq: u64,
    reader: Rc<dyn QueueSource>,
    clock: Rc<dyn Fn() -> DateTime<Utc>>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    show_queue_view(queue, reader, clock, workspace, window, cx);
    let view = workspace
        .items_of_type::<QueueView>(cx)
        .find(|view| view.read(cx).queue() == queue);
    if let Some(view) = view {
        view.update(cx, |view, cx| view.point_at_item(seq, cx));
    }
}

/// `queue: show`, and what the Lanes view's Queues section asks for with a queue's name.
fn show_queue(
    workspace: &mut Workspace,
    queue: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = source_of(workspace, cx) else {
        return;
    };
    let facts = source.clone();
    let open = move |queue: String,
                     workspace: &mut Workspace,
                     window: &mut Window,
                     cx: &mut Context<Workspace>| {
        let reader = Rc::new(HostQueueSource {
            access,
            facts: facts.clone(),
        });
        show_queue_view(&queue, reader, clock(cx), workspace, window, cx);
    };
    if let Some(queue) = queue {
        open(queue, workspace, window, cx);
        return;
    }
    with_facts(&source, window, cx, move |facts, workspace, window, cx| {
        let names = queue_names(&facts).into_iter().collect();
        choose("queue", names, workspace, Box::new(open), window, cx);
    });
}

fn show_queue_action(
    workspace: &mut Workspace,
    _: &queue::Show,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    show_queue(workspace, None, window, cx);
}

/// The text of an item in a picker.
fn item_label(item: &Item) -> String {
    let fields: Vec<&str> = item.fields.values().map(String::as_str).collect();
    let mut fields = fields.join(", ");
    if fields.chars().count() > 40 {
        fields = format!("{}...", fields.chars().take(40).collect::<String>());
    }
    format!(
        "{}#{}  {}  ({})",
        item.queue,
        item.seq,
        fields,
        bongos_pools::queues::state_name(item.state)
    )
}

/// Asks the writer for the items `keep` accepts and offers them; `then` gets the one picked.
fn pick_item(
    access: &EngineAccess,
    what: &str,
    keep: fn(&Item) -> bool,
    window: &mut Window,
    cx: &mut Context<Workspace>,
    then: Then<String>,
) {
    let what = what.to_string();
    request(
        access,
        bongos_pools::host_commands::QUEUE_NAMESPACE,
        json!({ "verb": "list" }),
        window,
        cx,
        move |answer, workspace, window, cx| {
            let items: Vec<Item> =
                serde_json::from_value(answer["items"]["items"].clone()).unwrap_or_default();
            let items: Vec<Item> = items.into_iter().filter(|item| keep(item)).collect();
            if items.is_empty() {
                show_toast(workspace, &format!("No item to {what}"), cx);
                return;
            }
            let labels = items.iter().map(item_label).collect();
            let refs: Vec<String> = items
                .iter()
                .map(|item| format!("{}#{}", item.queue, item.seq))
                .collect();
            let then: Then<usize> = Box::new(move |index, workspace, window, cx| {
                if let Some(item) = refs.get(index) {
                    then(item.clone(), workspace, window, cx);
                }
            });
            pick(
                workspace,
                format!("Item to {what}"),
                labels,
                then,
                window,
                cx,
            );
        },
    );
}

fn requeueable(item: &Item) -> bool {
    matches!(item.state, ItemState::Exhausted | ItemState::Closed)
        || (item.state == ItemState::Open && item.refused.is_some())
}

fn closable(item: &Item) -> bool {
    matches!(item.state, ItemState::Open | ItemState::Exhausted)
}

/// `queue: requeue` of `item` (`<queue>#<seq>`), or of the one picked.
pub(crate) fn requeue_item(
    workspace: &mut Workspace,
    item: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let send = {
        let access = access.clone();
        move |item: String, _: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>| {
            let payload = json!({
                "verb": "requeue",
                "item": item,
                "person": person(window, cx),
            });
            send_and_say(
                &access,
                bongos_pools::host_commands::QUEUE_NAMESPACE,
                payload,
                window,
                cx,
            );
        }
    };
    match item {
        Some(item) => send(item, workspace, window, cx),
        None => pick_item(&access, "requeue", requeueable, window, cx, Box::new(send)),
    }
}

fn requeue_action(
    workspace: &mut Workspace,
    _: &queue::Requeue,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    requeue_item(workspace, None, window, cx);
}

/// `queue: close` of `item`, or of the one picked; asks why.
pub(crate) fn close_item(
    workspace: &mut Workspace,
    item: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let ask_why = {
        let access = access.clone();
        move |item: String,
              workspace: &mut Workspace,
              window: &mut Window,
              cx: &mut Context<Workspace>| {
            let access = access.clone();
            let title = format!("Why close {item} (required)");
            let then: Then<String> = Box::new(move |reason, _, window, cx| {
                let payload = json!({
                    "verb": "close",
                    "item": item,
                    "reason": reason,
                    "person": person(window, cx),
                });
                send_and_say(
                    &access,
                    bongos_pools::host_commands::QUEUE_NAMESPACE,
                    payload,
                    window,
                    cx,
                );
            });
            bongos_work::ask(workspace, title, "", false, then, window, cx);
        }
    };
    match item {
        Some(item) => ask_why(item, workspace, window, cx),
        None => pick_item(&access, "close", closable, window, cx, Box::new(ask_why)),
    }
}

fn close_action(
    workspace: &mut Workspace,
    _: &queue::Close,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    close_item(workspace, None, window, cx);
}

/// `queue: push` onto `queue`, or the one chosen: asks each field the queue declares.
pub(crate) fn push_item(
    workspace: &mut Workspace,
    queue: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = source_of(workspace, cx) else {
        return;
    };
    with_facts(&source, window, cx, move |facts, workspace, window, cx| {
        let decls = facts.queue_decls();
        let go = move |queue: String,
                       workspace: &mut Workspace,
                       window: &mut Window,
                       cx: &mut Context<Workspace>| {
            let fields = decls
                .iter()
                .find(|decl| decl.name == queue)
                .map(|decl| decl.item.clone())
                .unwrap_or_default();
            ask_fields(
                access,
                queue,
                fields,
                BTreeMap::new(),
                workspace,
                window,
                cx,
            );
        };
        match queue {
            Some(queue) => go(queue, workspace, window, cx),
            None => {
                let names = queue_names(&facts).into_iter().collect();
                choose("queue", names, workspace, Box::new(go), window, cx);
            }
        }
    });
}

pub(crate) fn ask_fields(
    access: EngineAccess,
    queue: String,
    mut fields: Vec<bongos_pools_model::ItemField>,
    collected: BTreeMap<String, String>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if fields.is_empty() {
        let links = QueuesSettings::try_get(cx).is_some_and(|settings| settings.links);
        if links {
            ask_links(access, queue, collected, workspace, window, cx);
        } else {
            send_push(&access, &queue, &collected, &[], &[], window, cx);
        }
        return;
    }
    let field = fields.remove(0);
    let title = if field.optional {
        format!("Push to {queue}: {} (optional)", field.name)
    } else {
        format!("Push to {queue}: {}", field.name)
    };
    let optional = field.optional;
    let then: Then<String> = Box::new(move |value, workspace, window, cx| {
        let mut collected = collected;
        if !(optional && value.is_empty()) {
            collected.insert(field.name, value);
        }
        ask_fields(access, queue, fields, collected, workspace, window, cx);
    });
    ask_line(workspace, title, optional, then, window, cx);
}

/// Asks the optional `before` and then `after` links of a push, then sends it.
fn ask_links(
    access: EngineAccess,
    queue: String,
    collected: BTreeMap<String, String>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let title = format!("Push to {queue}: before (optional, comma-separated)");
    let then: Then<String> = Box::new(move |before, workspace, window, cx| {
        let before = split_links(&before);
        let title = format!("Push to {queue}: after (optional, comma-separated)");
        let then: Then<String> = Box::new(move |after, _, window, cx| {
            let after = split_links(&after);
            send_push(&access, &queue, &collected, &before, &after, window, cx);
        });
        ask_line(workspace, title, true, then, window, cx);
    });
    ask_line(workspace, title, true, then, window, cx);
}

/// The non-empty, trimmed entries of a comma-separated answer.
fn split_links(text: &str) -> Vec<String> {
    text.split(',')
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
        .map(str::to_string)
        .collect()
}

fn send_push(
    access: &EngineAccess,
    queue: &str,
    collected: &BTreeMap<String, String>,
    before: &[String],
    after: &[String],
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let mut payload = json!({
        "verb": "push",
        "queue": queue,
        "fields": collected,
        "person": person(window, cx),
    });
    if !before.is_empty() {
        payload["before"] = json!(before);
    }
    if !after.is_empty() {
        payload["after"] = json!(after);
    }
    send_and_say(
        access,
        bongos_pools::host_commands::QUEUE_NAMESPACE,
        payload,
        window,
        cx,
    );
}

/// The question and the continuation of the line asked last, for tests to answer.
#[cfg(test)]
pub(crate) struct LastAsk(pub String, pub Option<Then<String>>);

#[cfg(test)]
impl Global for LastAsk {}

/// Asks one line of text; tests keep the question and answer it themselves.
fn ask_line(
    workspace: &mut Workspace,
    title: String,
    optional: bool,
    then: Then<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    #[cfg(test)]
    {
        let _ = (workspace, window, optional);
        cx.set_global(LastAsk(title, Some(then)));
    }
    #[cfg(not(test))]
    bongos_work::ask(workspace, title, "", optional, then, window, cx);
}

fn push_action(
    workspace: &mut Workspace,
    _: &queue::Push,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    push_item(workspace, None, window, cx);
}

/// What a key of the queue view asked for.
pub(crate) fn carry_out_queue_event(
    workspace: &mut Workspace,
    _view: &Entity<QueueView>,
    event: &QueueViewEvent,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match event {
        QueueViewEvent::OpenRun(run) => open_run(workspace, run, window, cx),
        QueueViewEvent::Push(queue) => push_item(workspace, Some(queue.clone()), window, cx),
        QueueViewEvent::Requeue(item) => requeue_item(workspace, Some(item.clone()), window, cx),
        QueueViewEvent::Close(item) => close_item(workspace, Some(item.clone()), window, cx),
    }
}

fn open_run(
    workspace: &mut Workspace,
    run: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let engine = cx
        .try_global::<bongos_workflow::WorkflowEngine>()
        .filter(|engine| engine.lifecycle().shown_record(run).is_some())
        .cloned();
    match engine {
        Some(engine) => {
            bongos_workflow_ui::run_view::show(engine, run.to_string(), workspace, window, cx)
        }
        None => show_toast(
            workspace,
            &format!("Run {run} is not loaded in this window"),
            cx,
        ),
    }
}

// ---- triggers and hooks ----

fn trigger_show_action(
    workspace: &mut Workspace,
    _: &trigger::Show,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = source_of(workspace, cx) else {
        return;
    };
    // The next slot of a timer is the writer's; without a writer's answer the facts work it out.
    let listing = access.extension(TRIGGERS_COMMANDS, json!({ "verb": "list" }), cx);
    let loading = source.load(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let next = listing
            .await
            .ok()
            .map(|answer| next_slots(&answer["triggers"]));
        let facts = loading.await;
        workspace
            .update_in(cx, |workspace, window, cx| match facts {
                Ok(facts) => {
                    let text = trigger_show_text(&facts, next.as_ref());
                    open_text_buffer("Triggers".to_string(), text, workspace, window, cx);
                }
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}

fn hook_show_action(
    workspace: &mut Workspace,
    _: &hook::Show,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((repo, _)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = source_of(workspace, cx) else {
        return;
    };
    let records = repo
        .state()
        .and_then(|state| state.read(|read| read.kv(HOOKS_NAMESPACE).scan("")).ok())
        .unwrap_or_default();
    let records: BTreeMap<String, HookRecord> = records
        .into_iter()
        .filter_map(|(key, value)| Some((key, value.try_into().ok()?)))
        .collect();
    with_facts(&source, window, cx, move |facts, workspace, window, cx| {
        let text = hook_show_text(&facts, &records);
        open_text_buffer("Hooks".to_string(), text, workspace, window, cx);
    });
}

fn trigger_fire_action(
    workspace: &mut Workspace,
    _: &trigger::Fire,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let Some(source) = source_of(workspace, cx) else {
        return;
    };
    with_facts(&source, window, cx, move |facts, workspace, window, cx| {
        let names = facts
            .trigger_decls()
            .into_iter()
            .map(|decl| decl.name)
            .collect();
        let then: Then<String> = Box::new(move |name, _, window, cx| {
            let payload = json!({
                "verb": "fire",
                "name": name,
                "person": person(window, cx),
            });
            send_and_say(&access, TRIGGERS_COMMANDS, payload, window, cx);
        });
        choose("trigger", names, workspace, then, window, cx);
    });
}

// ---- pools ----

/// `pool: release`: asks which hold (unless `hold` names it), asks to confirm, then sends the
/// release.
fn release_hold(
    workspace: &mut Workspace,
    hold: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some((_, access)) = gate(workspace, cx) else {
        return;
    };
    let status = access.extension(
        bongos_pools::host_commands::POOL_NAMESPACE,
        json!({ "verb": "status" }),
        cx,
    );
    let now = clock(cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let answer = status.await;
        workspace
            .update_in(cx, |workspace, window, cx| match answer {
                Ok(answer) => {
                    let now_ms = u64::try_from(now().timestamp_millis()).unwrap_or(0);
                    let holds = holds_of(&answer["status"], now_ms);
                    offer_holds(workspace, access, holds, hold, window, cx);
                }
                Err(error) => show_toast(workspace, &format!("{error:#}"), cx),
            })
            .ok();
    })
    .detach();
}

fn offer_holds(
    workspace: &mut Workspace,
    access: EngineAccess,
    mut holds: Vec<HoldFacts>,
    wanted: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if let Some(wanted) = &wanted {
        holds.retain(|hold| &hold.id == wanted);
        if holds.is_empty() {
            show_toast(workspace, &format!("{wanted} is not held any more"), cx);
            return;
        }
    }
    match holds.len() {
        0 => show_toast(workspace, "No pool is held", cx),
        1 if wanted.is_some() => {
            let hold = holds.remove(0);
            confirm_release(workspace, access, hold, window, cx);
        }
        _ => {
            let labels = holds.iter().map(HoldFacts::label).collect();
            let then: Then<usize> = Box::new(move |index, workspace, window, cx| {
                if let Some(hold) = holds.get(index).cloned() {
                    confirm_release(workspace, access, hold, window, cx);
                }
            });
            pick(
                workspace,
                "Release hold".to_string(),
                labels,
                then,
                window,
                cx,
            );
        }
    }
}

fn confirm_release(
    workspace: &mut Workspace,
    access: EngineAccess,
    hold: HoldFacts,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let question = release_question(&hold);
    let choices = RELEASE_CHOICES.iter().map(ToString::to_string).collect();
    let then: Then<usize> = Box::new(move |index, _, window, cx| {
        if index != 0 {
            return;
        }
        let payload = json!({
            "verb": "release",
            "hold": hold.id,
            "person": person(window, cx),
        });
        send_and_say(
            &access,
            bongos_pools::host_commands::POOL_NAMESPACE,
            payload,
            window,
            cx,
        );
    });
    pick(workspace, question, choices, then, window, cx);
}

fn release_action(
    workspace: &mut Workspace,
    _: &pool::Release,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    release_hold(workspace, None, window, cx);
}

/// The file `pool: dump` writes in `dir`.
pub fn dump_path(dir: &std::path::Path) -> PathBuf {
    dir.join(DUMP_FILE)
}

fn dump_action(
    workspace: &mut Workspace,
    _: &pool::Dump,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if gate(workspace, cx).is_none() {
        return;
    }
    let Some(source) = source_of(workspace, cx) else {
        return;
    };
    with_facts(&source, window, cx, move |facts, workspace, _, cx| {
        let path = dump_path(paths::logs_dir());
        let text = pools_dump_text(&facts);
        let message = format!("Wrote {}", path.display());
        let writing = cx.background_executor().spawn(async move {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&path, text)
        });
        cx.spawn(async move |workspace, cx| {
            let message = match writing.await {
                Ok(()) => message,
                Err(error) => format!("Could not write the pools: {error}"),
            };
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, &message, cx))
                .ok();
        })
        .detach();
        let _ = workspace;
    });
}

// ---- registration ----

/// Registers the handlers of the actions on `workspace`. Only the Lanes view's keys and the
/// `C-c f L` table bind them.
pub fn register(workspace: &mut Workspace) {
    workspace.register_action(show_queue_action);
    workspace.register_action(requeue_action);
    workspace.register_action(push_action);
    workspace.register_action(close_action);
    workspace.register_action(trigger_show_action);
    workspace.register_action(trigger_fire_action);
    workspace.register_action(hook_show_action);
    workspace.register_action(release_action);
    workspace.register_action(dump_action);
}

/// Runs `run` on the window's workspace once the action in progress is done.
fn with_workspace(
    window: &mut Window,
    cx: &mut App,
    run: impl FnOnce(&mut Workspace, &mut Window, &mut Context<Workspace>) + 'static,
) {
    window.defer(cx, move |window, cx| {
        let Some(Some(multi)) = window.root::<MultiWorkspace>() else {
            return;
        };
        let workspace = multi.read(cx).workspace().clone();
        workspace.update(cx, |workspace, cx| run(workspace, window, cx));
    });
}

/// Registers what the Lanes view's sections ask for by name: `queue: show` on a queue, `trigger:
/// show` and `pool: release` on a hold.
pub fn register_section_actions(cx: &mut App) {
    SectionActions::register(
        QUEUE_SHOW,
        |queue, window, cx| {
            let queue = queue.to_string();
            with_workspace(window, cx, move |workspace, window, cx| {
                show_queue(workspace, Some(queue), window, cx)
            });
        },
        cx,
    );
    SectionActions::register(
        TRIGGER_SHOW,
        |_, window, cx| {
            window.dispatch_action(Box::new(trigger::Show), cx);
        },
        cx,
    );
    SectionActions::register(
        POOL_RELEASE,
        |hold, window, cx| {
            let hold = hold.to_string();
            with_workspace(window, cx, move |workspace, window, cx| {
                release_hold(workspace, Some(hold), window, cx)
            });
        },
        cx,
    );
}
