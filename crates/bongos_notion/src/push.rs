//! Pushing a pulled note to its Notion page: what a push is about to do, and the command that runs
//! it ([`run`]).
//!
//! A push never sends anything it has not checked first, in this order. The note's crash recovery
//! runs and the note must have been pulled; an unsaved buffer, a note that still holds merge
//! conflict markers and a document another Notion command holds are refused; a human-only note
//! asks first. Then the page is fetched, and when it differs from the base snapshot (by block id,
//! order, parent or hash) nothing is sent: the diff buffer opens and the owner is told to pull.
//! Only then are the markdown and the base aligned and turned into requests
//! ([`bongos_notion_model::plan`]), and a plan that writes over Notion-only formatting asks first.
//!
//! The requests go one at a time, each after the sync gate has been checked. The first failure
//! stops the push and leaves the snapshot as it was, so the next pull merges whatever reached
//! Notion; when every request went through, the page is fetched again and its tree becomes the
//! new snapshot, with the hash of the markdown that was pushed. Placeholders never appear in a
//! request: the plan keeps them as they are.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_notes::edit_commands::save_first_message;
use bongos_notion_model::align::{self, BaseBlock, Entry};
use bongos_notion_model::snapshot::sidecar_path;
use bongos_notion_model::{
    ApiError, Block, BlockId, BlockRef, ChildrenPage, LocalBlock, NotionApi, Op, PageId, ParsedDoc,
    Plan, Snapshot, SnapshotError, SnapshotPaths, fetch_tree, has_conflict_markers, local_hash,
    lossy_ids, parse, parse_page, recover, render,
};
use bongos_work::WriteError;
use futures::channel::oneshot;
use gpui::{AsyncWindowContext, Entity};
use workspace::Workspace;

use crate::actions::OFF_MESSAGE;
use crate::bridge::{closed, file_name, is_dirty, open_command, start_on_writer};
use crate::diff_view::{open_diff_view, remote_changes};
use crate::errors::api_message;
use crate::pull;
use crate::settings::notion_enabled;
use crate::sync::{CommandKind, NotionSync};
use crate::token::{NO_TOKEN_MESSAGE, Token, read_command_token};
use crate::visibility::{CONFIRM_HOST, Confirmation, confirm_human_only};

/// What a push of a note that was never pulled says.
pub const NOT_PULLED_MESSAGE: &str = "Pull or publish it first (notion: new page).";

/// What a push whose plan is empty says.
pub const NOTHING_TO_PUSH_MESSAGE: &str = "Nothing to push.";

/// What a push says when the page changed in Notion after the pull.
pub const REMOTE_CHANGED_MESSAGE: &str =
    "The page changed in Notion since the pull; run notion: pull first.";

/// What a push says when the owner declined to send a note or to write over formatting.
pub const DECLINED_MESSAGE: &str = "Nothing was sent.";

/// How many characters of a block name it in a list of changes.
const EXCERPT_CHARS: usize = 40;

/// What a push of a note that still has merge conflict markers says.
pub fn conflict_message(file: &str) -> String {
    format!("{file} still has merge conflict markers; resolve them and save before pushing.")
}

/// A pulled note ready to be pushed: what the files say.
#[derive(Clone, Debug, PartialEq)]
pub struct Prepared {
    pub note: PathBuf,
    /// The snapshot the note was last pulled or pushed as: the base of the push.
    pub sidecar: Snapshot,
    pub page: PageId,
    /// The note's markdown as it is on disk.
    pub markdown: String,
}

impl Prepared {
    /// What messages call the note: its title as the snapshot has it, else its file name.
    pub fn title(&self) -> String {
        if self.sidecar.title.trim().is_empty() {
            file_name(&self.note)
        } else {
            self.sidecar.title.clone()
        }
    }
}

/// Runs the crash recovery of the note at `path` and reads what a push needs: the snapshot, the
/// page it names and the markdown. A stale pending snapshot is finished or thrown away first, so
/// it never reaches the plan. Run it on the Work store's writer, where it never interrupts a pull
/// between its writes. The error is the message to show.
pub fn prepare(path: &Path) -> Result<Prepared, String> {
    let name = file_name(path);
    let paths = SnapshotPaths::for_note(path);
    recover(&paths).map_err(|error| error.to_string())?;
    if !paths.sidecar.exists() {
        return Err(NOT_PULLED_MESSAGE.to_string());
    }
    let sidecar = Snapshot::read(&paths.sidecar).map_err(|error| error.to_string())?;
    let page = parse_page(&sidecar.page_id)
        .or_else(|_| parse_page(&sidecar.url))
        .map_err(|_| format!("The snapshot of {name} names no Notion page."))?;
    let markdown =
        fs::read_to_string(path).map_err(|error| format!("Cannot read {name}: {error}"))?;
    Ok(Prepared {
        note: path.to_path_buf(),
        sidecar,
        page,
        markdown,
    })
}

/// The first line of `text`, shortened.
fn excerpt(text: &str) -> String {
    let line = text
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim();
    if line.chars().count() > EXCERPT_CHARS {
        let head: String = line.chars().take(EXCERPT_CHARS).collect();
        format!("{head}...")
    } else {
        line.to_string()
    }
}

/// The local title when it differs from the base's, compared the way the markdown spells it.
fn changed_title(base: &Snapshot, doc: &ParsedDoc) -> Option<String> {
    let local = doc.title.as_ref()?;
    let spelled = parse::document(&format!("# {}\n", base.title)).title;
    (spelled.as_ref() != Some(local)).then(|| local.clone())
}

/// The local edits since the base, one line each, for the diff buffer.
pub fn local_changes(base: &Snapshot, markdown: &str) -> Vec<String> {
    let doc = parse::document(markdown);
    let base_blocks = BaseBlock::tree(base);
    let alignment = align::match_blocks(&base_blocks, &doc.blocks);
    let mut changes = Vec::new();
    if let Some(title) = changed_title(base, &doc) {
        changes.push(format!("title: {title}"));
    }
    describe_entries(&alignment, &base_blocks, &doc.blocks, &mut changes);
    changes
}

fn describe_entries(
    entries: &[Entry],
    base: &[BaseBlock],
    local: &[LocalBlock],
    changes: &mut Vec<String>,
) {
    for entry in entries {
        match entry {
            Entry::Same {
                base: b,
                local: l,
                children,
                ..
            } => describe_entries(children, &base[*b].children, &local[*l].children, changes),
            Entry::Edited {
                base: b,
                local: l,
                children,
                ..
            } => {
                changes.push(format!("edited: {}", excerpt(&local[*l].text_key)));
                describe_entries(children, &base[*b].children, &local[*l].children, changes);
            }
            Entry::Moved {
                base: b,
                local: l,
                children,
                ..
            } => {
                changes.push(format!("moved: {}", excerpt(&local[*l].text_key)));
                describe_entries(children, &base[*b].children, &local[*l].children, changes);
            }
            Entry::Removed { base: b, .. } => {
                changes.push(format!("removed: {}", excerpt(&base[*b].markdown)));
            }
            Entry::Kept { .. } => {}
            Entry::Added { local: l } => {
                changes.push(format!("added: {}", excerpt(&local[*l].text_key)));
            }
        }
    }
}

/// The plan of pushing `markdown` over the page `base` describes. The error is the message to
/// show; it happens only when a block has more rich text than Notion takes.
pub fn build_plan(base: &Snapshot, markdown: &str) -> Result<Plan, String> {
    let doc = parse::document(markdown);
    let base_blocks = BaseBlock::tree(base);
    let alignment = align::match_blocks(&base_blocks, &doc.blocks);
    let title = changed_title(base, &doc);
    bongos_notion_model::plan(
        title.as_deref(),
        &base_blocks,
        &doc.blocks,
        &alignment,
        &lossy_ids(base),
    )
    .map_err(|error| format!("Cannot push: {error}"))
}

/// The question asked before a plan writes over Notion-only formatting; `None` when it does not.
pub fn lossy_question(plan: &Plan) -> Option<String> {
    if plan.lossy.is_empty() {
        return None;
    }
    let blocks: Vec<String> = plan
        .lossy
        .iter()
        .map(|block| format!("\"{}\"", block.label))
        .collect();
    Some(format!(
        "Notion-only formatting would be replaced in {}. Push anyway? (yes or no)",
        blocks.join(", ")
    ))
}

/// What the push preview adds after the headline: the placeholders kept in Notion and the local
/// changes not sent, one entry each.
pub fn extras(plan: &Plan) -> Vec<String> {
    plan.kept
        .iter()
        .map(|block| format!("kept: {}", block.label))
        .chain(plan.notes.iter().cloned())
        .collect()
}

fn with_extras(headline: String, plan: &Plan) -> String {
    let extras = extras(plan);
    if extras.is_empty() {
        headline
    } else {
        format!("{headline} {}", extras.join("; "))
    }
}

fn count(n: usize, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}

/// The requests of a plan in words: `2 updates, 1 delete`.
pub fn summarize(ops: &[Op]) -> String {
    let mut updates = 0;
    let mut appends = 0;
    let mut deletes = 0;
    let mut title = false;
    for op in ops {
        match op {
            Op::SetTitle(_) => title = true,
            Op::Update(..) => updates += 1,
            Op::Append { .. } => appends += 1,
            Op::Delete(_) => deletes += 1,
        }
    }
    let mut parts = Vec::new();
    if title {
        parts.push("the title".to_string());
    }
    for (n, noun) in [
        (updates, "update"),
        (appends, "append"),
        (deletes, "delete"),
    ] {
        if n > 0 {
            parts.push(count(n, noun));
        }
    }
    parts.join(", ")
}

/// One request in words, for the message of a push that stopped at it.
pub fn describe_op(op: &Op) -> String {
    match op {
        Op::SetTitle(_) => "setting the title".to_string(),
        Op::Update(id, _) => format!("update of block {id}"),
        Op::Delete(id) => format!("delete of block {id}"),
        Op::Append { blocks, .. } => format!("append of {}", count(blocks.len(), "block")),
    }
}

/// What a push that stopped at its `index`-th request (from 0) of `total` says. Everything before
/// that request may already be in Notion, and the snapshot is as it was, so the pull that follows
/// merges.
pub fn stopped_message(index: usize, total: usize, op: &Op, reason: &str) -> String {
    format!(
        "Push stopped at change {} of {total} ({}): {}. Earlier changes may already be in Notion \
         and the snapshot is unchanged; run notion: pull, which merges.",
        index + 1,
        describe_op(op),
        reason.trim_end_matches('.')
    )
}

/// Sends the requests of a plan, resolving the blocks a request names that an earlier request
/// created.
pub struct Executor {
    api: Arc<dyn NotionApi>,
    page: PageId,
    /// The blocks each append created at the top of its request, by the index of the request.
    created: HashMap<usize, Vec<Block>>,
}

impl Executor {
    pub fn new(api: Arc<dyn NotionApi>, page: PageId) -> Self {
        Self {
            api,
            page,
            created: HashMap::new(),
        }
    }

    /// Sends the request at `index` of the plan.
    pub async fn run_op(&mut self, index: usize, op: &Op) -> Result<(), ApiError> {
        match op {
            Op::SetTitle(title) => self.api.set_title(&self.page, title).await,
            Op::Update(id, block) => self.api.update(id, block.clone()).await.map(drop),
            Op::Delete(id) => self.api.delete(id).await,
            Op::Append {
                parent,
                after,
                blocks,
            } => {
                let parent = self.resolve(parent).await?;
                let after = match after {
                    Some(after) => Some(self.resolve(after).await?),
                    None => None,
                };
                let created = self
                    .api
                    .append(&parent, after.as_ref(), blocks.clone())
                    .await?;
                self.created.insert(index, created);
                Ok(())
            }
        }
    }

    async fn children(&self, id: &BlockId) -> Result<Vec<Block>, ApiError> {
        let mut blocks = Vec::new();
        let mut cursor = None;
        loop {
            let ChildrenPage {
                blocks: page,
                next_cursor,
            } = self.api.children(id, cursor).await?;
            blocks.extend(page);
            match next_cursor {
                Some(next) => cursor = Some(next),
                None => return Ok(blocks),
            }
        }
    }

    /// The id of the block `reference` names: the first block of a path comes from what the
    /// request created returned, the rest from listing the children.
    async fn resolve(&self, reference: &BlockRef) -> Result<BlockId, ApiError> {
        match reference {
            BlockRef::Page => Ok(BlockId::from(&self.page)),
            BlockRef::Id(id) => Ok(id.clone()),
            BlockRef::Created { op, path } => {
                let missing =
                    || ApiError::Validation("a block this push created is missing".into());
                let (first, rest) = path.split_first().ok_or_else(missing)?;
                let mut id = self
                    .created
                    .get(op)
                    .and_then(|blocks| blocks.get(*first))
                    .map(|block| block.id.clone())
                    .ok_or_else(missing)?;
                for index in rest {
                    let children = self.children(&id).await?;
                    id = children.get(*index).ok_or_else(missing)?.id.clone();
                }
                Ok(id)
            }
        }
    }
}

/// Records `snapshot` as the sidecar of `note`, with the hash of the markdown that was pushed.
/// The sidecar is replaced atomically; the markdown is not touched.
pub fn write_pushed(
    note: &Path,
    markdown: &str,
    snapshot: &mut Snapshot,
) -> Result<(), SnapshotError> {
    snapshot.local_hash = local_hash(markdown);
    snapshot.write(&sidecar_path(note))
}

/// Refuses while the note has unsaved edits in an editor.
fn refuse_dirty(workspace: &Workspace, note: &Path, cx: &gpui::App) -> Result<(), String> {
    if is_dirty(workspace, note, cx) {
        return Err(save_first_message(&file_name(note)));
    }
    Ok(())
}

/// Runs a push of `path`, a pulled note of `scope_dir`, and returns the line to echo: what was
/// pushed, or why nothing was. The error is a refusal or a failure, also one line.
pub(crate) async fn run(
    scope_dir: &Path,
    path: &Path,
    workspace: &Entity<Workspace>,
    sync: &Entity<NotionSync>,
    cx: &mut AsyncWindowContext,
) -> Result<String, String> {
    let Some(token) = read_command_token(cx).await else {
        return Err(if closed(cx.update(|_, cx| notion_enabled(cx)))? {
            NO_TOKEN_MESSAGE.to_string()
        } else {
            OFF_MESSAGE.to_string()
        });
    };
    run_with_token(&token, scope_dir, path, workspace, sync, cx)
        .await
        .map_err(|message| token.redactor().redact_str(&message).into_owned())
}

async fn run_with_token(
    token: &Token,
    scope_dir: &Path,
    path: &Path,
    workspace: &Entity<Workspace>,
    sync: &Entity<NotionSync>,
    cx: &mut AsyncWindowContext,
) -> Result<String, String> {
    let (_command, api) = closed(cx.update(|_, cx| open_command(token, CommandKind::Push, cx)))?
        .map_err(|error| error.to_string())?;

    // Recovery first, on the writer, so a stale pending snapshot never reaches the plan.
    let prepared = {
        let note = path.to_path_buf();
        let task = closed(cx.update(|window, cx| {
            start_on_writer(
                scope_dir,
                move || Ok::<_, WriteError>(prepare(&note)),
                window,
                cx,
            )
        }))??;
        task.await.map_err(|error| error.to_string())??
    };
    let title = prepared.title();

    closed(cx.update(|_, cx| refuse_dirty(workspace.read(cx), path, cx)))??;
    if has_conflict_markers(&prepared.markdown) {
        return Err(conflict_message(&file_name(path)));
    }

    if !confirm_send(scope_dir, path, &title, workspace, cx).await? {
        return Ok(DECLINED_MESSAGE.to_string());
    }

    let tree = fetch_tree(&*api, &prepared.page)
        .await
        .map_err(|error| api_message(&error, &title, token))?;
    let mut remote = remote_changes(&prepared.sidecar, &tree.blocks);
    if tree.page.title != prepared.sidecar.title {
        remote.title = Some(tree.page.title.clone());
    }
    if !remote.is_empty() {
        let local = local_changes(&prepared.sidecar, &prepared.markdown);
        closed(cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                open_diff_view(&title, &remote, &local, workspace, window, cx)
            })
        }))?;
        return Err(REMOTE_CHANGED_MESSAGE.to_string());
    }

    let plan = build_plan(&prepared.sidecar, &prepared.markdown)?;
    if plan.is_empty() {
        return Ok(with_extras(NOTHING_TO_PUSH_MESSAGE.to_string(), &plan));
    }
    if let Some(question) = lossy_question(&plan)
        && !ask(question, workspace, cx).await?
    {
        return Ok(DECLINED_MESSAGE.to_string());
    }
    // The question may have taken a while.
    closed(cx.update(|_, cx| refuse_dirty(workspace.read(cx), path, cx)))??;

    let mut executor = Executor::new(api.clone(), prepared.page.clone());
    let total = plan.ops.len();
    for (index, op) in plan.ops.iter().enumerate() {
        let result = match closed(cx.update(|_, cx| sync.read(cx).gate(cx)))? {
            Ok(()) => executor
                .run_op(index, op)
                .await
                .map_err(|error| api_message(&error, &title, token)),
            Err(refused) => Err(refused.to_string()),
        };
        if let Err(reason) = result {
            return Err(stopped_message(index, total, op, &reason));
        }
    }

    let pushed = summarize(&plan.ops);
    let after = match fetch_tree(&*api, &prepared.page).await {
        Ok(tree) => tree,
        Err(error) => {
            return Err(format!(
                "Pushed {pushed} to \"{title}\", but the page could not be read back: {} \
                 The snapshot is unchanged; run notion: pull, which merges.",
                api_message(&error, &title, token)
            ));
        }
    };
    let rendered = render::page(&after.page, &after.blocks);
    let mut snapshot = pull::build_snapshot(
        &after,
        &rendered,
        &prepared.sidecar.url,
        &prepared.sidecar.pulled_at,
        Some(&prepared.sidecar),
    );
    let (note, markdown) = (prepared.note.clone(), prepared.markdown.clone());
    let write = closed(cx.update(|window, cx| {
        start_on_writer(
            scope_dir,
            move || write_pushed(&note, &markdown, &mut snapshot).map_err(failed),
            window,
            cx,
        )
    }))??;
    write.await.map_err(|error| {
        format!(
            "Pushed {pushed} to \"{title}\", but the snapshot could not be recorded: {error}. \
             Run notion: pull, which merges."
        )
    })?;
    Ok(with_extras(
        format!("Pushed \"{}\": {pushed}.", after.page.title),
        &plan,
    ))
}

fn failed(error: impl ToString) -> WriteError {
    WriteError::Failed(error.to_string())
}

/// Asks the owner to confirm sending a human-only note; a shared note asks nothing. Whether to go
/// on.
pub(crate) async fn confirm_send(
    scope_dir: &Path,
    path: &Path,
    title: &str,
    workspace: &Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<bool, String> {
    let relative = pull::notes_relative(scope_dir, path)
        .ok_or_else(|| "The note is outside the notes folder.".to_string())?;
    let (answer, answered) = oneshot::channel();
    closed(cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            confirm_human_only(
                scope_dir,
                &relative,
                title,
                move |outcome, _, _| {
                    answer.send(outcome).ok();
                },
                workspace,
                window,
                cx,
            )
        })
    }))?;
    Ok(matches!(answered.await, Ok(Confirmation::Proceed)))
}

/// Asks the strict `yes or no` question `question`; only `yes` is true.
pub(crate) async fn ask(
    question: String,
    workspace: &Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<bool, String> {
    let (answer, answered) = oneshot::channel();
    closed(cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::strict_yes_or_no(
                workspace,
                CONFIRM_HOST,
                question,
                move |yes, _, _| {
                    answer.send(yes == Some(true)).ok();
                },
                window,
                cx,
            )
        })
    }))?;
    Ok(answered.await.unwrap_or(false))
}
