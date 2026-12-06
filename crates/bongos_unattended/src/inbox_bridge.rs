//! The inbox bridge of the waiting list (feature 53, D14): one inbox item for each decision an
//! unattended run took for a person, and one for each "waiting on you" item, posted with
//! [`maildir::deliver`] when the inbox is on.
//!
//! An item is posted once. A row `inboxed/<kind>/<owner>/<key>` of the `kv` namespace `unattended`
//! is written before the item is delivered, and removed again when the delivery fails, so a
//! rebuild of the waiting rows or a restart posts nothing twice; an inbox that is off posts
//! nothing and no row, so the item is posted when it turns on. Items carry the redacted text of
//! the row (the secret patterns of the project and of unattended runs) and no stream or
//! transcript.
//!
//! The actions an item lists are registered with [`InboxActions`]: `decision-accept` and
//! `decision-overturn` run the `decision` commands, `answer` runs the `wait` command that lets the
//! run go on, with the text a person types (a judge halt is passed instead). Each is sent to the
//! writer of the item's project, as the commands of a window are.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bongos_engine_host::EngineAccesses;
use bongos_inbox::{ActionOutcome, InboxActions, ItemRef};
use bongos_inbox_model::format::{Item, SUPPORTED_VERSION};
use bongos_inbox_model::maildir;
use bongos_project_repo::StateWriter;
use bongos_unattended_model::decisions::{Decision, DecisionStatus};
use bongos_unattended_model::secrets::{self, SecretPatterns};
use bongos_unattended_model::waiting::{WaitingKind, WaitingRow};
use bongos_work::OpenProjectRepos;
use bongos_workflow_model::NodeKey;
use chrono::{DateTime, Utc};
use gpui::{App, Window};
use workspace::Workspace;

use crate::decisions::DecisionStore;
use crate::lane_waits::UNATTENDED_NAMESPACE;
use crate::wait_command::WaitCommand;

/// The source of the items; the inbox names a file after it.
pub const SOURCE: &str = "unattended";
/// The kind of the item of a decision a run took.
pub const KIND_DECISION: &str = "decision-default";
/// The kind of the item of something that waits on a person.
pub const KIND_NEEDS_YOU: &str = "needs-you";
/// The action that agrees with the default a run took.
pub const DECISION_ACCEPT: &str = "decision-accept";
/// The action that says another option should have been taken.
pub const DECISION_OVERTURN: &str = "decision-overturn";
/// The action that answers what a run waits for.
pub const ANSWER: &str = "answer";
/// The prefix of the rows that keep an item to one.
pub const POSTED_PREFIX: &str = "inboxed/";

const PROJECT_FIELD: &str = "project";
const DECISION_FIELD: &str = "decision";
const RUN_FIELD: &str = "run";
const KEY_FIELD: &str = "key";
const ROW_FIELD: &str = "row";

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The row that keeps the item of decision `id` to one.
pub fn decision_mark(id: &str) -> String {
    format!("{POSTED_PREFIX}decision/{id}")
}

/// The row that keeps the item of the waiting row `row` to one.
pub fn waiting_mark(row: &WaitingRow) -> String {
    format!("{POSTED_PREFIX}needs-you/{}/{}", row.run, row.key)
}

/// The inbox item of `decision`, taken in `project`: its question, what was taken and why, with the
/// actions to agree or to overturn, grouped by the run and targeting it.
pub fn decision_item(
    project: &str,
    decision: &Decision,
    patterns: &SecretPatterns,
    created: DateTime<Utc>,
) -> Item {
    let redact = |text: &str| secrets::redact(text, patterns);
    let summary = secrets::redact_short(
        &one_line(&format!(
            "Took {} for: {}",
            decision.default, decision.question
        )),
        patterns,
    );
    let body = format!(
        "Question: {}\nTook: {}\nOptions: {}\nWhy: {}\nRun: {}  Step: {}  Task: {}\nDecision: {}\n",
        redact(&decision.question),
        redact(&decision.default),
        redact(&decision.options.join(", ")),
        redact(&decision.why),
        decision.run,
        decision.node,
        decision.task,
        decision.id,
    );
    Item {
        version: SUPPORTED_VERSION,
        kind: KIND_DECISION.to_string(),
        created,
        source: SOURCE.to_string(),
        group: Some(decision.run.clone()),
        target: Some(format!("run:{}", decision.run)),
        summary,
        actions: vec![DECISION_ACCEPT.to_string(), DECISION_OVERTURN.to_string()],
        extra: vec![
            (PROJECT_FIELD.to_string(), project.to_string()),
            (DECISION_FIELD.to_string(), decision.id.clone()),
        ],
        body,
        body_loaded: true,
    }
}

/// The word of a waiting row's kind, as its rows spell it.
fn kind_word(kind: WaitingKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

/// Whether `row` is owned by a run (its target is the run), not by a trigger, a lane, the
/// dispatcher or a change.
fn run_owned(row: &WaitingRow) -> bool {
    !row.run.contains(':') && row.run != "dispatcher" && row.run != "decisions"
}

/// Whether the waiting row `row` is one the inbox is told of: what needs a person, but not the
/// count of decisions (each decision has its own item).
pub fn is_inbox_row(row: &WaitingRow) -> bool {
    row.needs_you() && row.kind != WaitingKind::Decisions
}

/// The inbox item of the waiting row `row` of `project`, which needs a person.
pub fn needs_you_item(
    project: &str,
    row: &WaitingRow,
    patterns: &SecretPatterns,
    created: DateTime<Utc>,
) -> Item {
    let text = one_line(&row.text);
    let summary = if run_owned(row) {
        secrets::redact_short(
            &format!("Run {}: {text}", bongos_lanes_model::short_run(&row.run)),
            patterns,
        )
    } else {
        secrets::redact_short(&text, patterns)
    };
    let mut body = format!("{}\n", secrets::redact(&row.text, patterns));
    if !row.since.is_empty() {
        body.push_str(&format!("Since: {}\n", row.since));
    }
    for (label, value) in [
        ("Waiting for", &row.target),
        ("At", &row.point),
        ("Needs", &row.needs),
        ("Arrival", &row.arrival),
    ] {
        if let Some(value) = value {
            body.push_str(&format!("{label}: {}\n", secrets::redact(value, patterns)));
        }
    }
    let mut extra = vec![
        (PROJECT_FIELD.to_string(), project.to_string()),
        (RUN_FIELD.to_string(), row.run.clone()),
        (KEY_FIELD.to_string(), row.key.clone()),
        (ROW_FIELD.to_string(), kind_word(row.kind)),
    ];
    extra.retain(|(_, value)| !value.contains('\n'));
    Item {
        version: SUPPORTED_VERSION,
        kind: KIND_NEEDS_YOU.to_string(),
        created,
        source: SOURCE.to_string(),
        group: run_owned(row).then(|| row.run.clone()),
        target: run_owned(row).then(|| format!("run:{}", row.run)),
        summary,
        actions: vec![ANSWER.to_string()],
        extra,
        body,
        body_loaded: true,
    }
}

/// Delivers `item` into the inbox at `root` unless the row `mark` already holds `since`: the row
/// is written first and removed again when the delivery fails. Whether the item was delivered.
pub fn post_once(
    writer: &StateWriter,
    mark: &str,
    since: &str,
    root: &Path,
    item: &Item,
) -> Result<bool> {
    let claimed = writer.transact(|tx| {
        let mut kv = tx.kv(UNATTENDED_NAMESPACE);
        if kv
            .get(mark)?
            .is_some_and(|value| value.as_str() == Some(since))
        {
            return Ok(false);
        }
        kv.put(mark, toml::Value::String(since.to_string()))?;
        Ok(true)
    })?;
    if !claimed {
        return Ok(false);
    }
    let delivered = maildir::ensure_layout(root).and_then(|()| maildir::deliver(root, item));
    if let Err(error) = delivered {
        crate::wait_keeping::delete_row(writer, mark);
        return Err(error.into());
    }
    Ok(true)
}

/// Where items are delivered: the root of the inbox, while it is on.
pub fn inbox_root(cx: &App) -> Option<PathBuf> {
    let inbox = bongos_inbox::Inbox::global(cx)?;
    let inbox = inbox.read(cx);
    inbox.is_enabled().then(|| inbox.dirs().root.clone())
}

/// What posting reads besides the rows: where the inbox is, what to redact and the time.
pub struct Posting<'a> {
    pub root: Option<&'a Path>,
    pub patterns: &'a SecretPatterns,
    pub now: DateTime<Utc>,
}

/// Posts the item of `decision` once, when the inbox is on.
pub fn post_decision(
    project: &str,
    writer: &StateWriter,
    decision: &Decision,
    posting: &Posting<'_>,
) {
    let Some(root) = posting.root else {
        return;
    };
    let item = decision_item(project, decision, posting.patterns, posting.now);
    if let Err(error) = post_once(
        writer,
        &decision_mark(&decision.id),
        &decision.at,
        root,
        &item,
    ) {
        log::error!(
            "unattended: posting the inbox item of decision {}: {error:#}",
            decision.id
        );
    }
}

/// Posts the item of every row of `rows` that needs a person, and of every decision nobody
/// reviewed, once each, when the inbox is on.
pub fn post_rows(
    project: &str,
    writer: &StateWriter,
    rows: &[WaitingRow],
    decisions: &[Decision],
    posting: &Posting<'_>,
) {
    let Some(root) = posting.root else {
        return;
    };
    for row in rows.iter().filter(|row| is_inbox_row(row)) {
        let item = needs_you_item(project, row, posting.patterns, posting.now);
        // A wait that starts again is a new item: the row keeps when it started.
        let since = if row.since.is_empty() {
            "-"
        } else {
            &row.since
        };
        if let Err(error) = post_once(writer, &waiting_mark(row), since, root, &item) {
            log::error!(
                "unattended: posting the inbox item of {}: {error:#}",
                row.key()
            );
        }
    }
    for decision in decisions
        .iter()
        .filter(|decision| decision.status == DecisionStatus::Pending)
    {
        post_decision(project, writer, decision, posting);
    }
}

fn app_posting<T>(cx: &App, then: impl FnOnce(&Posting<'_>) -> T) -> T {
    let root = inbox_root(cx);
    let patterns = crate::judge::secret_patterns(cx);
    then(&Posting {
        root: root.as_deref(),
        patterns: &patterns,
        now: Utc::now(),
    })
}

/// What a person is told of a decision, and the title it comes with.
pub fn decision_notice(decision: &Decision, patterns: &SecretPatterns) -> (&'static str, String) {
    (
        "Decision taken for you",
        secrets::redact_short(
            &one_line(&format!(
                "Run {}: took {} for {}",
                bongos_lanes_model::short_run(&decision.run),
                decision.default,
                decision.question
            )),
            patterns,
        ),
    )
}

/// A decision a run took is kept: one notification, and one inbox item when the inbox is on.
pub(crate) fn decision_kept(
    project: &str,
    store: &DecisionStore,
    decision: &Decision,
    cx: &mut App,
) {
    let patterns = crate::judge::secret_patterns(cx);
    let (title, body) = decision_notice(decision, &patterns);
    crate::wait_keeping::tell(title, &body, cx);
    app_posting(cx, |posting| {
        post_decision(project, store.writer(), decision, posting)
    });
}

/// The rebuild of `project`'s waiting rows posts what the inbox has not been told of yet.
pub(crate) fn post_waiting(
    project: &str,
    writer: &Arc<StateWriter>,
    rows: &[WaitingRow],
    cx: &App,
) {
    let decisions = if inbox_root(cx).is_some() {
        match writer.read(crate::decisions::read_all) {
            Ok(decisions) => decisions,
            Err(error) => {
                log::warn!("unattended: reading the decisions to post: {error:#}");
                return;
            }
        }
    } else {
        return;
    };
    app_posting(cx, |posting| {
        post_rows(project, writer, rows, &decisions, posting)
    });
}

// ---------------------------------------------------------------------------------------------
// The actions
// ---------------------------------------------------------------------------------------------

/// The `key: value` fields of the item at `item`'s file, beyond the ones every item has.
fn fields_of(item: &ItemRef) -> Option<Vec<(String, String)>> {
    let bytes = std::fs::read(&item.path).ok()?;
    bongos_inbox_model::format::parse(&bytes)
        .ok()
        .map(|item| item.extra)
}

fn field(fields: &[(String, String)], name: &str) -> Option<String> {
    fields
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.clone())
}

fn say(window: &mut Window, cx: &mut App, message: impl Into<String>) {
    bongos_minibuffer::message(window, cx, message.into());
}

/// Registers the actions of the items this bridge posts with the inbox.
pub fn register_actions(cx: &mut App) {
    InboxActions::register(DECISION_ACCEPT, accept_decision, cx);
    InboxActions::register(DECISION_OVERTURN, overturn_decision, cx);
    InboxActions::register(ANSWER, answer, cx);
}

/// What an action of an item says when the item has no usable fields (a file that no longer
/// reads, or one a person wrote).
const UNREADABLE: &str = "this item names no project or decision";

fn decision_fields(item: &ItemRef, window: &mut Window, cx: &mut App) -> Option<(String, String)> {
    let fields = fields_of(item).unwrap_or_default();
    match (
        field(&fields, PROJECT_FIELD),
        field(&fields, DECISION_FIELD),
    ) {
        (Some(project), Some(id)) => Some((project, id)),
        _ => {
            say(window, cx, UNREADABLE);
            None
        }
    }
}

/// The open repository of `project` and its access to the writer.
fn project_access(
    project: &str,
    cx: &App,
) -> Option<(
    bongos_project_repo::ProjectRepo,
    bongos_engine_host::EngineAccess,
)> {
    let repo = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)?;
    let access = EngineAccesses::get(project, cx)?;
    Some((repo, access))
}

fn tell_result(result: gpui::Task<Result<String>>, window: &mut Window, cx: &mut App) {
    window
        .spawn(cx, async move |cx| {
            let message = match result.await {
                Ok(message) => message,
                Err(error) => format!("{error:#}"),
            };
            cx.update(|window, cx| say(window, cx, message)).ok();
        })
        .detach();
}

fn accept_decision(item: &ItemRef, window: &mut Window, cx: &mut App) -> ActionOutcome {
    if !crate::is_enabled(cx) {
        say(window, cx, crate::wait_command::OFF_MESSAGE);
        return ActionOutcome::Keep;
    }
    let Some((project, id)) = decision_fields(item, window, cx) else {
        return ActionOutcome::Keep;
    };
    let Some((repo, access)) = project_access(&project, cx) else {
        say(window, cx, format!("project {project} is not open here"));
        return ActionOutcome::Keep;
    };
    let ctx = crate::decision_command::keyboard_context(window, cx);
    let answering = crate::decision_command::accept_decision(&repo, &access, &id, &ctx, cx);
    tell_result(answering, window, cx);
    ActionOutcome::Archive
}

fn overturn_decision(item: &ItemRef, window: &mut Window, cx: &mut App) -> ActionOutcome {
    if !crate::is_enabled(cx) {
        say(window, cx, crate::wait_command::OFF_MESSAGE);
        return ActionOutcome::Keep;
    }
    let Some((project, id)) = decision_fields(item, window, cx) else {
        return ActionOutcome::Keep;
    };
    let Some((repo, access)) = project_access(&project, cx) else {
        say(window, cx, format!("project {project} is not open here"));
        return ActionOutcome::Keep;
    };
    let decision = repo
        .state()
        .and_then(|state| crate::decisions::open_decisions(state).ok())
        .and_then(|open| open.into_iter().find(|decision| decision.id == id));
    let Some(decision) = decision else {
        say(
            window,
            cx,
            format!("decision {id} can no longer be overturned"),
        );
        return ActionOutcome::Keep;
    };
    let options: Vec<String> = decision
        .options
        .iter()
        .filter(|option| **option != decision.default)
        .cloned()
        .collect();
    if options.is_empty() {
        say(window, cx, format!("Decision {id} had no other option"));
        return ActionOutcome::Keep;
    }
    let title = format!("Instead of {}, take", decision.default);
    let picked = options.clone();
    let asked = item.workspace.update(cx, |workspace, cx| {
        bongos_work::pick(
            workspace,
            title,
            options,
            0,
            Box::new(move |index, _workspace, window, cx| {
                let Some(option) = picked.get(index).cloned() else {
                    return;
                };
                let ctx = crate::decision_command::keyboard_context(window, cx);
                let answering = crate::decision_command::overturn_decision(
                    &repo, &access, &id, option, ctx, cx,
                );
                tell_result(answering, window, cx);
            }),
            window,
            cx,
        )
    });
    if asked.is_err() {
        say(window, cx, "the window of this item is gone");
        return ActionOutcome::Keep;
    }
    ActionOutcome::MarkRead
}

/// The wait commands that take the run of an item on, in the order they are tried: a held
/// question is answered, a blocked step or a prerequisite is let go with the same text.
pub fn answer_commands(run: &str, key: Option<&str>, text: &str, person: &str) -> [WaitCommand; 2] {
    let key = key
        .filter(|key| key.parse::<NodeKey>().is_ok())
        .map(str::to_string);
    [
        WaitCommand::Answer {
            run: run.to_string(),
            key: key.clone(),
            text: text.to_string(),
            person: Some(person.to_string()),
        },
        WaitCommand::Unblock {
            run: run.to_string(),
            key,
            text: Some(text.to_string()),
            person: Some(person.to_string()),
        },
    ]
}

fn answer(item: &ItemRef, window: &mut Window, cx: &mut App) -> ActionOutcome {
    if !crate::is_enabled(cx) {
        say(window, cx, crate::wait_command::OFF_MESSAGE);
        return ActionOutcome::Keep;
    }
    let fields = fields_of(item).unwrap_or_default();
    let (Some(project), Some(run)) = (field(&fields, PROJECT_FIELD), field(&fields, RUN_FIELD))
    else {
        say(window, cx, UNREADABLE);
        return ActionOutcome::Keep;
    };
    let key = field(&fields, KEY_FIELD);
    let Some(access) = EngineAccesses::get(&project, cx) else {
        say(window, cx, format!("project {project} is not open here"));
        return ActionOutcome::Keep;
    };
    if field(&fields, ROW_FIELD).as_deref() == Some("judge_halt") {
        // A judge halt is taken on, not answered: the person's pass resumes the run.
        let ctx = crate::decision_command::keyboard_context(window, cx);
        let sending = crate::wait_command::send(
            &access,
            &WaitCommand::PassJudge {
                run,
                person: Some(ctx.author.name),
            },
            cx,
        );
        tell_result(sending, window, cx);
        return ActionOutcome::Archive;
    }
    let asked = item.workspace.update(cx, |workspace: &mut Workspace, cx| {
        bongos_work::ask(
            workspace,
            "Answer",
            "",
            false,
            Box::new(move |text, _workspace, window, cx| {
                let ctx = crate::decision_command::keyboard_context(window, cx);
                let [answer, unblock] =
                    answer_commands(&run, key.as_deref(), &text, &ctx.author.name);
                let first = crate::wait_command::send(&access, &answer, cx);
                let task = cx.spawn(async move |_, cx| match first.await {
                    Ok(message) => Ok(message),
                    Err(_) => {
                        cx.update(|cx| crate::wait_command::send(&access, &unblock, cx))
                            .await
                    }
                });
                tell_result(task, window, cx);
            }),
            window,
            cx,
        )
    });
    if asked.is_err() {
        say(window, cx, "the window of this item is gone");
        return ActionOutcome::Keep;
    }
    ActionOutcome::MarkRead
}
