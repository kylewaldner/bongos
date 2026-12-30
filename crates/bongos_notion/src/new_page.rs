//! Publishing a text note as a new Notion page: `notion: new page`.
//!
//! The command never sends anything it has not checked first, in this order. The note's crash
//! recovery runs on the Work store's writer and the document is claimed, so a second command on
//! the note is refused; a note that is already a Notion page, or has unsaved edits, is refused; a
//! human-only note asks first, and `no` sends nothing at all. Then the owner picks the parent: the
//! docs home's root page first, then what Notion's search lists, or a Notion address typed in.
//! The search is the only request made before the pick.
//!
//! The creation is bracketed by a marker, `.<name>.md.notion.creating`, written before the first
//! request that creates and removed once the sidecar is written. It records the parent, the title
//! and when the attempt started. The first hundred blocks go with the creation, the rest are
//! appended in chunks ([`bongos_notion_model::plan`] makes them). The marker is removed early only
//! when Notion rejected the creation outright (a 4xx), since then no page exists. After a timeout,
//! a network error or a server error nobody knows whether the page exists, so the marker stays,
//! and so it does after a failed append. The next `notion: new page` on the note finds the marker,
//! lists the parent's child pages and, when one has the marker's title, offers to link it instead
//! of creating another, so a retry never silently duplicates a page.
//!
//! The sidecar is written the way a pull writes it: the pending snapshot first, then renamed over
//! the sidecar, with the hash of the markdown that was sent. The note itself is never rewritten.
//! A marker that is left beside a sidecar is an orphan, and the crash recovery every command
//! starts with deletes it; one with no sidecar is never deleted by recovery.

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_minibuffer::{Candidate, Outcome, Session, Source};
use bongos_notes::edit_commands::{active_note, save_first_message};
use bongos_notes_model::NoteKind;
use bongos_notion_model::align;
use bongos_notion_model::parse::{self, LocalBlock};
use bongos_notion_model::{
    ApiError, Block, BlockId, BlockKind, BlockRef, NewBlock, NotionApi, Op, Page, PageId, RichText,
    SnapshotPaths, fetch_tree, local_hash, parse_page, promote, recover, render, write_pending,
};
use bongos_work::{WorkStore, WriteError};
use bongos_work_model::DocsHomeKind;
use bongos_work_model::files::write_atomic;
use bongos_work_model::notes::note_title;
use futures::channel::oneshot;
use gpui::{App, AsyncWindowContext, Context, Entity, Window};
use serde_json::{Value, json};
use workspace::Workspace;

use crate::actions::OFF_MESSAGE;
use crate::bridge::{
    Clock, closed, file_name, is_dirty, open_command, start_on_writer, system_clock,
};
use crate::docs_home::{GIT_HOME_MESSAGE, home_for_dir, parse_notion_url};
use crate::errors::api_message;
use crate::pull;
use crate::push::{self, DECLINED_MESSAGE, Executor};
use crate::settings::notion_enabled;
use crate::sync::{CommandKind, NotionSync};
use crate::token::{NO_TOKEN_MESSAGE, Token, read_command_token};

/// The host of the parent picker of `notion: new page`, listed in `minibuffer.enabled_for`.
pub const NEW_PAGE_HOST: &str = "notion_new_page";

/// What `notion: new page` says when the active editor is not a text note.
pub const NOT_A_TEXT_NOTE_MESSAGE: &str = "Open a text note to publish it with notion: new page.";

/// What `notion: new page` says when the owner declined to link the page a retry found.
pub const NOTHING_CREATED_MESSAGE: &str = "Nothing was created; the marker is kept.";

/// The prompt of the parent picker.
pub const PARENT_PROMPT: &str = "Parent page: ";

/// What a note that is a Notion page already says.
pub fn already_a_page_message(file: &str) -> String {
    format!("{file} is already a Notion page; use notion: push to send changes.")
}

/// The question a retry asks when the parent already has a page with the marker's title.
pub fn link_question(title: &str) -> String {
    format!("Link the existing page \"{title}\" instead of creating another?")
}

/// What a creation that may have reached Notion says: the marker is kept.
fn unknown_outcome_message(reason: &str) -> String {
    format!(
        "{} The page may exist; run notion: new page again to check before another is created.",
        reason.trim_end()
    )
}

/// What the marker records about the attempt in flight.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Marker {
    /// The page the new page is created under.
    pub parent: String,
    pub title: String,
    pub started_at: String,
}

impl Marker {
    /// The marker as the file holds it.
    pub fn to_text(&self) -> String {
        let value = json!({
            "parent": self.parent,
            "title": self.title,
            "started_at": self.started_at,
        });
        format!("{value:#}\n")
    }

    /// Reads a marker; `None` when the text is not one.
    pub fn parse(text: &str) -> Option<Marker> {
        let value: Value = serde_json::from_str(text).ok()?;
        let field = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_string);
        Some(Marker {
            parent: field("parent")?,
            title: field("title")?,
            started_at: field("started_at").unwrap_or_default(),
        })
    }
}

/// A text note ready to be published: what the files say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// The note's markdown as it is on disk.
    pub markdown: String,
    /// The marker an earlier attempt left.
    pub marker: Option<Marker>,
}

/// Runs the crash recovery of the note at `path` and reads what a creation needs. Run it on the
/// Work store's writer, where it never interrupts a pull between its writes. The error is the
/// message to show.
pub fn prepare(path: &Path) -> Result<Prepared, String> {
    let name = file_name(path);
    let paths = SnapshotPaths::for_note(path);
    recover(&paths).map_err(|error| error.to_string())?;
    if paths.sidecar.exists() {
        return Err(already_a_page_message(&name));
    }
    let markdown =
        fs::read_to_string(path).map_err(|error| format!("Cannot read {name}: {error}"))?;
    let marker = match fs::read_to_string(&paths.creating) {
        Ok(text) => Some(Marker::parse(&text).ok_or_else(|| {
            format!(
                "Cannot read the marker of an earlier attempt for {name}; delete {} to start over.",
                file_name(&paths.creating)
            )
        })?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("Cannot read the marker for {name}: {error}")),
    };
    Ok(Prepared { markdown, marker })
}

/// The title the page gets: the note's first level-1 heading, else the title the notes list shows,
/// else the file's name without its extension.
pub fn page_title(markdown: &str, path: &Path) -> String {
    let doc = parse::document(markdown);
    [doc.title, note_title(markdown)]
        .into_iter()
        .flatten()
        .map(|title| title.trim().to_string())
        .find(|title| !title.is_empty())
        .unwrap_or_else(|| {
            let name = file_name(path);
            name.strip_suffix(".md").unwrap_or(&name).to_string()
        })
}

/// Placeholder lines of a note that was never pulled stand for nothing in Notion: they become
/// plain paragraphs of their visible text.
fn plain_placeholders(blocks: &mut [LocalBlock]) {
    for block in blocks {
        if block.placeholder.take().is_some() {
            let text: String = block
                .rich_text
                .iter()
                .map(|item| item.text.as_str())
                .collect();
            block.rich_text = vec![RichText::plain(text)];
        }
        plain_placeholders(&mut block.children);
    }
}

/// What a creation sends: the blocks that go with the creation, and the requests that append the
/// rest, whose indexes in the plan are the first element.
#[derive(Clone, Debug, PartialEq)]
pub struct Requests {
    pub first: Vec<NewBlock>,
    pub rest: Vec<(usize, Op)>,
}

/// Splits the note's blocks into the creation's first chunk and the appends that follow, with the
/// chunking [`bongos_notion_model::plan`] does for a push. The error is the message to show; it
/// happens only when a block has more rich text than Notion takes.
pub fn requests(markdown: &str) -> Result<Requests, String> {
    let mut blocks = parse::document(markdown).blocks;
    plain_placeholders(&mut blocks);
    let alignment = align::match_blocks(&[], &blocks);
    let plan = bongos_notion_model::plan(None, &[], &blocks, &alignment, &HashSet::new())
        .map_err(|error| format!("Cannot publish: {error}"))?;
    let mut ops = plan.ops.into_iter().enumerate();
    let first = match ops.next() {
        Some((_, Op::Append { blocks, .. })) => blocks,
        _ => Vec::new(),
    };
    Ok(Requests {
        first,
        rest: ops.collect(),
    })
}

/// Lists the blocks under `id`, every page of them.
async fn children_of(api: &dyn NotionApi, id: &BlockId) -> Result<Vec<Block>, ApiError> {
    let mut blocks = Vec::new();
    let mut cursor = None;
    loop {
        let page = api.children(id, cursor).await?;
        blocks.extend(page.blocks);
        match page.next_cursor {
            Some(next) => cursor = Some(next),
            None => return Ok(blocks),
        }
    }
}

/// The page under `parent` that is titled `title`, when there is one: the first of its child page
/// blocks with that title.
async fn existing_page(
    api: &dyn NotionApi,
    parent: &PageId,
    title: &str,
) -> Result<Option<PageId>, ApiError> {
    let children = children_of(api, &BlockId::from(parent)).await?;
    Ok(children
        .into_iter()
        .filter(|block| block.kind == BlockKind::ChildPage)
        .find(|block| {
            block
                .raw
                .pointer("/child_page/title")
                .and_then(Value::as_str)
                == Some(title)
        })
        .map(|block| PageId::from(block.id)))
}

/// `reference` with a block the creation made named by its id: the first request's blocks are the
/// page's own children, which the creation did not return.
async fn resolved(
    api: &dyn NotionApi,
    top: &[Block],
    reference: BlockRef,
) -> Result<BlockRef, ApiError> {
    let BlockRef::Created { op: 0, path } = reference else {
        return Ok(reference);
    };
    let missing = || ApiError::Validation("a block this page created is missing".into());
    let (first, rest) = path.split_first().ok_or_else(missing)?;
    let mut id = top.get(*first).ok_or_else(missing)?.id.clone();
    for index in rest {
        let children = children_of(api, &id).await?;
        id = children.get(*index).ok_or_else(missing)?.id.clone();
    }
    Ok(BlockRef::Id(id))
}

/// `op` with every block it names that the creation made resolved; see [`resolved`].
async fn rebased(api: &dyn NotionApi, top: &[Block], op: Op) -> Result<Op, ApiError> {
    match op {
        Op::Append {
            parent,
            after,
            blocks,
        } => {
            let parent = resolved(api, top, parent).await?;
            let after = match after {
                Some(after) => Some(resolved(api, top, after).await?),
                None => None,
            };
            Ok(Op::Append {
                parent,
                after,
                blocks,
            })
        }
        other => Ok(other),
    }
}

/// The marker's file and the files the creation ends with, for the writer.
fn write_marker(paths: &SnapshotPaths, marker: &Marker) -> Result<(), String> {
    write_atomic(&paths.creating, marker.to_text().as_bytes())
        .map_err(|error| format!("Cannot write {}: {error}", file_name(&paths.creating)))
}

fn remove_marker(paths: &SnapshotPaths) -> Result<(), String> {
    match fs::remove_file(&paths.creating) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(format!(
            "Cannot delete {}: {error}",
            file_name(&paths.creating)
        )),
        _ => Ok(()),
    }
}

/// Records `snapshot` as the sidecar of `note`, with `hashed` as the text its `local_hash` stands
/// for (the markdown that was sent, or the rendered page when an existing page was linked), then
/// deletes the marker. The pending snapshot goes first and is renamed over the sidecar, as a pull
/// does it; the markdown is not touched. A crash after the rename leaves an orphan marker, which
/// recovery deletes.
pub fn write_first_snapshot(
    note: &Path,
    hashed: &str,
    snapshot: &mut bongos_notion_model::Snapshot,
) -> Result<(), String> {
    let paths = SnapshotPaths::for_note(note);
    snapshot.local_hash = local_hash(hashed);
    write_pending(&paths.sidecar, snapshot).map_err(|error| error.to_string())?;
    promote(&paths.sidecar)
        .map_err(|error| format!("Cannot write {}: {error}", file_name(&paths.sidecar)))?;
    remove_marker(&paths)
}

/// Queues `op` on the Work store's writer and waits for it.
async fn on_writer<T: Send + 'static>(
    scope_dir: &Path,
    op: impl FnOnce() -> Result<T, String> + Send + 'static,
    cx: &mut AsyncWindowContext,
) -> Result<T, String> {
    let task = closed(cx.update(|window, cx| {
        start_on_writer(scope_dir, move || Ok::<_, WriteError>(op()), window, cx)
    }))??;
    task.await.map_err(|error| error.to_string())?
}

/// Everything one run of the command works on.
struct Run<'a> {
    token: &'a Token,
    api: Arc<dyn NotionApi>,
    clock: Clock,
    scope_dir: &'a Path,
    note: &'a Path,
    root: Option<String>,
    workspace: &'a Entity<Workspace>,
    sync: &'a Entity<NotionSync>,
}

impl Run<'_> {
    /// Refuses a request the sync gate does not allow.
    fn gate(&self, cx: &mut AsyncWindowContext) -> Result<(), String> {
        closed(cx.update(|_, cx| self.sync.read(cx).gate(cx)))?
            .map_err(|refused| refused.to_string())
    }

    fn refuse_dirty(&self, cx: &mut AsyncWindowContext) -> Result<(), String> {
        let note = self.note;
        closed(cx.update(|_, cx| {
            if is_dirty(self.workspace.read(cx), note, cx) {
                Err(save_first_message(&file_name(note)))
            } else {
                Ok(())
            }
        }))?
    }

    fn failure(&self, error: &ApiError, subject: &str) -> String {
        api_message(error, subject, self.token)
    }

    async fn go(&self, cx: &mut AsyncWindowContext) -> Result<String, String> {
        let note = self.note.to_path_buf();
        let prepared = {
            let note = note.clone();
            on_writer(self.scope_dir, move || prepare(&note), cx).await?
        };
        self.refuse_dirty(cx)?;
        let title = page_title(&prepared.markdown, &note);
        if !push::confirm_send(self.scope_dir, &note, &title, self.workspace, cx).await? {
            return Ok(DECLINED_MESSAGE.to_string());
        }
        self.refuse_dirty(cx)?;

        let (parent, title) = match prepared.marker {
            Some(marker) => {
                let parent = parse_page(&marker.parent).map_err(|_| {
                    format!(
                        "The marker of an earlier attempt names no Notion page; delete {} to \
                         start over.",
                        file_name(&SnapshotPaths::for_note(&note).creating)
                    )
                })?;
                if let Some(done) = self
                    .offer_existing(&parent, &marker.title, &prepared.markdown, cx)
                    .await?
                {
                    return Ok(done);
                }
                (parent, marker.title)
            }
            None => {
                let Some(parent) = self.choose_parent(cx).await? else {
                    return Ok(DECLINED_MESSAGE.to_string());
                };
                (parent, title)
            }
        };
        self.create(parent, title, prepared.markdown, cx).await
    }

    /// On a retry: when the parent has a page with the marker's title, asks whether to link it.
    /// `Some` is the line to say, `None` that nothing was found and the creation goes on.
    async fn offer_existing(
        &self,
        parent: &PageId,
        title: &str,
        markdown: &str,
        cx: &mut AsyncWindowContext,
    ) -> Result<Option<String>, String> {
        self.gate(cx)?;
        let found = existing_page(&*self.api, parent, title)
            .await
            .map_err(|error| self.failure(&error, &parent.url()))?;
        let Some(page) = found else {
            return Ok(None);
        };
        if !push::ask(link_question(title), self.workspace, cx).await? {
            return Ok(Some(NOTHING_CREATED_MESSAGE.to_string()));
        }
        self.refuse_dirty(cx)?;
        self.record(&page, title, markdown, true, cx).await?;
        Ok(Some(format!(
            "Linked the existing page \"{title}\"; notion: push sends what differs."
        )))
    }

    /// The parent the owner picks, or `None` when the picker was cancelled.
    async fn choose_parent(&self, cx: &mut AsyncWindowContext) -> Result<Option<PageId>, String> {
        let root = self.root.as_deref().and_then(|root| parse_page(root).ok());
        self.gate(cx)?;
        let found = self
            .api
            .search_pages("")
            .await
            .map_err(|error| self.failure(&error, "Notion search"))?;
        let mut candidates = Vec::new();
        if let Some(root) = &root {
            candidates.push(Candidate::new(root.url(), root.clone()).secondary("docs home"));
        }
        for page in found {
            if root.as_ref() == Some(&page.id) {
                continue;
            }
            let title = if page.title.trim().is_empty() {
                page.url.clone()
            } else {
                page.title.clone()
            };
            candidates.push(Candidate::new(title, page.id.clone()).secondary("page"));
        }
        pick_parent(candidates, self.workspace, cx).await
    }

    /// Marks the attempt, creates the page and sends the rest of the note.
    async fn create(
        &self,
        parent: PageId,
        title: String,
        markdown: String,
        cx: &mut AsyncWindowContext,
    ) -> Result<String, String> {
        let Requests { first, rest } = requests(&markdown)?;
        let marker = Marker {
            parent: parent.to_string(),
            title: title.clone(),
            started_at: (self.clock)(),
        };
        let paths = SnapshotPaths::for_note(self.note);
        {
            let (paths, marker) = (paths.clone(), marker.clone());
            on_writer(self.scope_dir, move || write_marker(&paths, &marker), cx).await?;
        }

        self.gate(cx)?;
        let page = match self.api.create_page(&parent, &title, first).await {
            Ok(page) => page,
            Err(error) if error.is_definite_rejection() => {
                // Nothing was created: the attempt leaves no trace.
                let message = self.failure(&error, &parent.url());
                let paths = paths.clone();
                on_writer(self.scope_dir, move || remove_marker(&paths), cx).await?;
                return Err(message);
            }
            Err(error) => {
                return Err(unknown_outcome_message(
                    &self.failure(&error, &parent.url()),
                ));
            }
        };

        self.append_rest(&page, rest, cx).await?;
        self.record(&page.id, &title, &markdown, false, cx).await?;
        Ok(format!("Created Notion page \"{title}\"."))
    }

    /// Sends the appends that follow the creation, each after the gate.
    async fn append_rest(
        &self,
        page: &Page,
        rest: Vec<(usize, Op)>,
        cx: &mut AsyncWindowContext,
    ) -> Result<(), String> {
        if rest.is_empty() {
            return Ok(());
        }
        let stopped = |reason: String| {
            unknown_outcome_message(&format!(
                "Created \"{}\" in Notion, but could not send all of the note: {}.",
                page.title,
                reason.trim_end_matches('.')
            ))
        };
        let top = children_of(&*self.api, &BlockId::from(&page.id))
            .await
            .map_err(|error| stopped(self.failure(&error, &page.title)))?;
        let mut executor = Executor::new(self.api.clone(), page.id.clone());
        for (index, op) in rest {
            self.gate(cx).map_err(&stopped)?;
            let op = rebased(&*self.api, &top, op)
                .await
                .map_err(|error| stopped(self.failure(&error, &page.title)))?;
            executor
                .run_op(index, &op)
                .await
                .map_err(|error| stopped(self.failure(&error, &page.title)))?;
        }
        Ok(())
    }

    /// Fetches the page and records it as the note's first snapshot; the marker goes with it.
    /// A page just created holds `markdown`, so the note is what the snapshot was taken against. A
    /// `linked` page may be partial or unrelated: the note counts as edited, and a pull refuses,
    /// unless the note is the page's rendering.
    async fn record(
        &self,
        page: &PageId,
        title: &str,
        markdown: &str,
        linked: bool,
        cx: &mut AsyncWindowContext,
    ) -> Result<(), String> {
        let stopped = |reason: String| {
            unknown_outcome_message(&format!(
                "\"{title}\" is in Notion, but the note could not be linked to it: {}.",
                reason.trim_end_matches('.')
            ))
        };
        self.gate(cx).map_err(&stopped)?;
        let tree = fetch_tree(&*self.api, page)
            .await
            .map_err(|error| stopped(self.failure(&error, title)))?;
        let rendered = render::page(&tree.page, &tree.blocks);
        let pulled_at = (self.clock)();
        let mut snapshot = pull::build_snapshot(&tree, &rendered, &tree.page.url, &pulled_at, None);
        let hashed = if linked {
            rendered.markdown
        } else {
            markdown.to_string()
        };
        let note = self.note.to_path_buf();
        on_writer(
            self.scope_dir,
            move || write_first_snapshot(&note, &hashed, &mut snapshot),
            cx,
        )
        .await
        .map_err(&stopped)
    }
}

/// Asks which page to create the note under: the candidates, or a Notion address typed in. `None`
/// when the picker was cancelled.
async fn pick_parent(
    candidates: Vec<Candidate>,
    workspace: &Entity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<PageId>, String> {
    let (answer, answered) = oneshot::channel();
    let answer = Rc::new(RefCell::new(Some(answer)));
    closed(cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            let (on_confirm, on_cancel) = (answer.clone(), answer.clone());
            let session = Session::completing_read(NEW_PAGE_HOST, PARENT_PROMPT)
                .source(Source::Fixed(candidates))
                .free_input(true)
                .accept(
                    |text| parse_notion_url(text).is_some() && parse_page(text.trim()).is_ok(),
                    "Not a Notion page URL",
                )
                .on_confirm(move |outcome, _, _| {
                    let page = match outcome {
                        Outcome::Candidate(value) => value.downcast_ref::<PageId>().cloned(),
                        Outcome::Input(text) => parse_page(text.trim()).ok(),
                    };
                    if let Some(answer) = on_confirm.borrow_mut().take() {
                        answer.send(page).ok();
                    }
                })
                .on_cancel(move |_, _| {
                    if let Some(answer) = on_cancel.borrow_mut().take() {
                        answer.send(None).ok();
                    }
                });
            bongos_minibuffer::open(workspace, session, window, cx);
        })
    }))?;
    drop(answer);
    Ok(answered.await.unwrap_or(None))
}

/// Runs `notion: new page` for the note at `path`, a text note of `scope_dir`, and returns the
/// line to echo. The error is a refusal or a failure, also one line.
pub(crate) async fn run(
    clock: Clock,
    root: Option<String>,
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
    let (_command, api) =
        closed(cx.update(|_, cx| open_command(&token, CommandKind::NewPage, cx)))?
            .map_err(|error| token.redactor().redact_str(&error.to_string()).into_owned())?;
    let run = Run {
        token: &token,
        api,
        clock,
        scope_dir,
        note: path,
        root,
        workspace,
        sync,
    };
    run.go(cx)
        .await
        .map_err(|message| token.redactor().redact_str(&message).into_owned())
}

/// Starts `notion: new page` on `path`, a text note of `scope_dir`, from `workspace`'s window.
/// `clock` gives the times the marker and the snapshot record. Every outcome ends in one line in
/// the echo area; nothing is requested in a project that keeps its docs in git, or while another
/// command holds the note.
pub(crate) fn start(
    clock: Clock,
    workspace: Entity<Workspace>,
    scope_dir: PathBuf,
    path: PathBuf,
    window: &mut Window,
    cx: &mut App,
) {
    if !notion_enabled(cx) {
        bongos_minibuffer::message(window, cx, OFF_MESSAGE);
        return;
    }
    let Some(sync) = NotionSync::try_global(cx) else {
        bongos_minibuffer::error(window, cx, "Notion is not available.");
        return;
    };
    let home = WorkStore::global(cx)
        .and_then(|store| store.read(cx).snapshot())
        .map_or(DocsHomeKind::Git, |tree| home_for_dir(&tree, &scope_dir));
    let root = match home {
        DocsHomeKind::Git => {
            bongos_minibuffer::message(window, cx, GIT_HOME_MESSAGE);
            return;
        }
        DocsHomeKind::Notion { root } => root,
    };
    let claim = match sync
        .read(cx)
        .claim_document(&path, &pull::quick_title(&path))
    {
        Ok(claim) => claim,
        Err(busy) => {
            bongos_minibuffer::message(window, cx, busy.to_string());
            return;
        }
    };
    window
        .spawn(cx, async move |cx| {
            let result = run(clock, root, &scope_dir, &path, &workspace, &sync, cx).await;
            drop(claim);
            cx.update(|window, cx| match result {
                Ok(message) => bongos_minibuffer::message(window, cx, message),
                Err(message) => bongos_minibuffer::error(window, cx, message),
            })
            .ok();
        })
        .detach();
}

/// `notion: new page`: publishes the text note open in the active editor.
pub(crate) fn command(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some((scope, entry)) = active_note(workspace, cx) else {
        bongos_minibuffer::message(window, cx, NOT_A_TEXT_NOTE_MESSAGE);
        return;
    };
    let scope_dir = scope
        .directory
        .parent()
        .unwrap_or(&scope.directory)
        .to_path_buf();
    let path = scope_dir.join(&entry.path);
    match entry.kind {
        NoteKind::Text => {}
        NoteKind::NotionLocal { .. } => {
            bongos_minibuffer::message(window, cx, already_a_page_message(&file_name(&path)));
            return;
        }
        _ => {
            bongos_minibuffer::message(window, cx, NOT_A_TEXT_NOTE_MESSAGE);
            return;
        }
    }
    let workspace = cx.entity();
    window.defer(cx, move |window, cx| {
        start(system_clock(), workspace, scope_dir, path, window, cx);
    });
}
