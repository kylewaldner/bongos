//! What the notes list and the `notion: pull` and `notion: push` commands use to sync:
//! [`NotionBridgeImpl`], the implementation of the notes crate's `NotionBridge`, and the commands
//! that run a pull or a push.
//!
//! The bridge reads `notion.enabled` at every call. While it is false the bridge has no token,
//! fetches no title and a pull only says that the sync is off; nothing is sent. The bridge and the
//! docs home probe are installed together the first time the setting is true, because neither
//! global can be removed; until then notes behave as if there were no Notion integration at all.
//!
//! A pull fetches everything first and writes after. Any failed request ends the command with a
//! message and nothing written, so a half-read page never reaches a file. The plan (with its crash
//! recovery) runs on the Work store's writer, and the files are written there in the order
//! [`crate::pull`] describes, after the editors and the note's markdown are checked again. A push
//! ([`crate::push`]) shares the claim on the document, the Work store's writer and the echo area.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::anyhow;
use bongos_minibuffer::{Candidate, Outcome as PromptOutcome, Session, Source};
use bongos_notes::edit_commands::save_first_message;
use bongos_notes::{NotionBridge, set_notion_bridge};
use bongos_notes_model::ops::{move_target_name, trash};
use bongos_notes_model::{NoteKind, scan};
use bongos_notion_model::{
    ApiError, PageTree, fetch_tree, has_local_edits, parse_page, render, three_way,
};
use bongos_work::{WorkStore, WriteError, WriteOutcome};
use bongos_work_model::artifacts::task_artifacts;
use bongos_work_model::commands::{self, Context as WorkContext, Outcome as WorkOutcome};
use bongos_work_model::layout::NOTES_DIR;
use bongos_work_model::store::{Task as WorkTask, WorkTree};
use bongos_work_model::{PersonAtKeyboard, Visibility};
use editor::Editor;
use gpui::{App, AsyncWindowContext, Context, Entity, Global, Task, TaskExt as _, Window};
use settings::SettingsStore;
use workspace::item::ItemHandle;
use workspace::{OpenOptions, Workspace};

use crate::actions::OFF_MESSAGE;
use crate::errors::api_message;
use crate::pull::{self, FirstPull, Mode, Plan, Repull};
use crate::push;
use crate::settings::notion_enabled;
use crate::sync::{CommandKind, GateError, NotionSync};
use crate::token::{
    NO_TOKEN_MESSAGE, Token, client_for, prime_token, read_command_token, token_is_set,
};
use crate::visibility::CONFIRM_HOST;

/// The host of the picker of `notion: pull`, listed in `minibuffer.enabled_for`.
pub const PULL_HOST: &str = "notion_pull";

/// What `notion: pull` says when there is nothing to pull in the focused scope.
pub const NOTHING_TO_PULL_MESSAGE: &str = "No Notion links or pulled notes here.";

/// The host of the picker of `notion: push`, listed in `minibuffer.enabled_for`.
pub const PUSH_HOST: &str = "notion_push";

/// What `notion: push` says when there is no pulled note in the focused scope.
pub const NOTHING_TO_PUSH_NOTES_MESSAGE: &str = "No pulled notes here.";

/// The time a pull records as `pulled_at`, for display only.
pub type Clock = Arc<dyn Fn() -> String + Send + Sync>;

/// The clock of the application: the current time, RFC 3339 in UTC.
pub fn system_clock() -> Clock {
    Arc::new(|| chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

/// The notes crate's view of the Notion sync.
pub struct NotionBridgeImpl {
    clock: Clock,
}

impl NotionBridgeImpl {
    pub fn new() -> Self {
        Self::with_clock(system_clock())
    }

    /// A bridge whose pulls record the time `clock` gives.
    pub fn with_clock(clock: Clock) -> Self {
        Self { clock }
    }
}

impl Default for NotionBridgeImpl {
    fn default() -> Self {
        Self::new()
    }
}

impl NotionBridge for NotionBridgeImpl {
    fn has_token(&self, cx: &App) -> bool {
        notion_enabled(cx) && token_is_set(cx)
    }

    fn fetch_title(&self, url: &str, cx: &mut App) -> Task<anyhow::Result<String>> {
        if !notion_enabled(cx) {
            return Task::ready(Err(anyhow!(OFF_MESSAGE)));
        }
        let Ok(page) = parse_page(url) else {
            return Task::ready(Err(anyhow!("{url} is not the address of a Notion page.")));
        };
        let url = url.to_string();
        cx.spawn(async move |cx| {
            let token = read_command_token(cx)
                .await
                .ok_or_else(|| anyhow!(NO_TOKEN_MESSAGE))?;
            let (_command, api) = cx.update(|cx| open_command(&token, CommandKind::Pull, cx))?;
            match api.page(&page).await {
                Ok(page) if !page.title.trim().is_empty() => Ok(page.title),
                Ok(_) => Err(anyhow!("The page has no title.")),
                Err(error) => Err(anyhow!(api_message(&error, &url, &token))),
            }
        })
    }

    fn pull(&self, scope_dir: &Path, link_path: &Path, window: &mut Window, cx: &mut App) {
        start_pull(
            self.clock.clone(),
            scope_dir.to_path_buf(),
            link_path.to_path_buf(),
            window,
            cx,
        );
    }

    fn push(&self, scope_dir: &Path, note_path: &Path, window: &mut Window, cx: &mut App) {
        start_push(scope_dir.to_path_buf(), note_path.to_path_buf(), window, cx);
    }
}

/// Opens the gate for a command and builds the API it talks to.
pub(crate) fn open_command(
    token: &Token,
    kind: CommandKind,
    cx: &App,
) -> anyhow::Result<(
    crate::sync::CommandGuard,
    Arc<dyn bongos_notion_model::NotionApi>,
)> {
    let sync = NotionSync::try_global(cx).ok_or_else(|| anyhow!("Notion is not available."))?;
    let guard = sync
        .read(cx)
        .begin_command(cx, kind)
        .map_err(|error| match error {
            GateError::NoToken => anyhow!(NO_TOKEN_MESSAGE),
            other => anyhow!(other.to_string()),
        })?;
    let api = client_for(token, cx).ok_or_else(|| anyhow!("Notion is not available."))?;
    Ok((guard, api))
}

/// Marks that the bridge and the probe were installed.
struct BridgeInstalled;

impl Global for BridgeInstalled {}

/// Installs the bridge and the docs home probe the first time `notion.enabled` is true, now and
/// whenever the settings change. Call after [`crate::init`] has registered the settings.
pub fn init_bridge(cx: &mut App) {
    install_when_enabled(cx);
    cx.observe_global::<SettingsStore>(install_when_enabled)
        .detach();
}

fn install_when_enabled(cx: &mut App) {
    if !notion_enabled(cx) || cx.has_global::<BridgeInstalled>() {
        return;
    }
    cx.set_global(BridgeInstalled);
    crate::docs_home::install_probe(cx);
    set_notion_bridge(Arc::new(NotionBridgeImpl::new()), cx);
    prime_token(cx);
}

/// A pulled page, once written.
struct Done {
    note: PathBuf,
    title: String,
    repull: bool,
    /// What a merge did, when the re-pull merged local edits.
    merged: Option<Merged>,
}

/// The counts a merged re-pull echoes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Merged {
    blocks: usize,
    conflicts: usize,
}

/// The question asked before Notion's changes are merged into a note with local edits.
fn merge_question(title: &str) -> String {
    format!("Merge the Notion changes into your edits of \"{title}\"?")
}

/// What a re-pull says when the owner answered `no` or cancelled the question.
fn declined_message(title: &str) -> String {
    format!("Not pulling; \"{title}\" is unchanged.")
}

/// What a re-pull says when the note changed while the page was being fetched.
fn changed_message(title: &str) -> String {
    format!(
        "\"{title}\" was edited while the page was being fetched; nothing was written. \
         Pull again."
    )
}

fn plural(count: usize, word: &str) -> String {
    format!("{count} {word}{}", if count == 1 { "" } else { "s" })
}

/// The echo of a merged re-pull.
fn merged_message(title: &str, file: &str, merged: Merged) -> String {
    let mut message = format!(
        "Merged \"{title}\" into {file}: {} merged, {}",
        plural(merged.blocks, "block"),
        plural(merged.conflicts, "conflict"),
    );
    if merged.conflicts > 0 {
        message.push_str("; resolve the <<<<<<< local markers before pushing");
    }
    message
}

/// Asks the strict `yes or no` question and waits for the answer; only `yes` is true.
async fn ask_merge(
    workspace: &Entity<Workspace>,
    title: &str,
    cx: &mut AsyncWindowContext,
) -> Result<bool, String> {
    let (answer, answered) = futures::channel::oneshot::channel();
    let question = merge_question(title);
    closed(workspace.update_in(cx, |workspace, window, cx| {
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
    }))?;
    closed(answered.await.map_err(anyhow::Error::from))
}

fn window_workspace(window: &Window, cx: &App) -> Option<Entity<Workspace>> {
    Workspace::for_window(window, cx).or_else(|| window.root::<Workspace>().flatten())
}

/// Starts the pull of `path`, a link record or a pulled note of `scope_dir`. Every outcome ends
/// in one line in the echo area.
pub(crate) fn start_pull(
    clock: Clock,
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
    let Some(workspace) = window_workspace(window, cx) else {
        return;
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
            let result = run(clock, &scope_dir, &path, &workspace, &sync, cx).await;
            drop(claim);
            cx.update(|window, cx| match result {
                Ok(done) => finish(&workspace, done, window, cx),
                Err(message) => bongos_minibuffer::error(window, cx, message),
            })
            .ok();
        })
        .detach();
}

/// Starts the push of `path`, a pulled note of `scope_dir`. Every outcome ends in one line in the
/// echo area.
pub(crate) fn start_push(scope_dir: PathBuf, path: PathBuf, window: &mut Window, cx: &mut App) {
    if !notion_enabled(cx) {
        bongos_minibuffer::message(window, cx, OFF_MESSAGE);
        return;
    }
    let Some(sync) = NotionSync::try_global(cx) else {
        bongos_minibuffer::error(window, cx, "Notion is not available.");
        return;
    };
    let Some(workspace) = window_workspace(window, cx) else {
        return;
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
            let result = push::run(&scope_dir, &path, &workspace, &sync, cx).await;
            drop(claim);
            cx.update(|window, cx| match result {
                Ok(message) => bongos_minibuffer::message(window, cx, message),
                Err(message) => bongos_minibuffer::error(window, cx, message),
            })
            .ok();
        })
        .detach();
}

pub(crate) fn closed<T>(result: anyhow::Result<T>) -> Result<T, String> {
    result.map_err(|_| "The window closed.".to_string())
}

async fn run(
    clock: Clock,
    scope_dir: &Path,
    path: &Path,
    workspace: &Entity<Workspace>,
    sync: &Entity<NotionSync>,
    cx: &mut AsyncWindowContext,
) -> Result<Done, String> {
    let Some(token) = read_command_token(cx).await else {
        return Err(if closed(cx.update(|_, cx| notion_enabled(cx)))? {
            NO_TOKEN_MESSAGE.to_string()
        } else {
            OFF_MESSAGE.to_string()
        });
    };
    run_with_token(&token, clock, scope_dir, path, workspace, sync, cx)
        .await
        .map_err(|message| token.redactor().redact_str(&message).into_owned())
}

async fn run_with_token(
    token: &Token,
    clock: Clock,
    scope_dir: &Path,
    path: &Path,
    workspace: &Entity<Workspace>,
    sync: &Entity<NotionSync>,
    cx: &mut AsyncWindowContext,
) -> Result<Done, String> {
    let (_command, api) = closed(cx.update(|_, cx| open_command(token, CommandKind::Pull, cx)))?
        .map_err(|error| error.to_string())?;

    let plan = closed(cx.update(|window, cx| start_plan(scope_dir, path, window, cx)))??;
    let plan = plan.await.map_err(|error| error.to_string())??;

    let _note_claim = match plan.note() {
        Some(note) if note != path => {
            let title = pull::quick_title(note);
            let claim = closed(cx.update(|_, cx| sync.read(cx).claim_document(note, &title)))?;
            Some(claim.map_err(|busy| busy.to_string())?)
        }
        _ => None,
    };

    closed(cx.update(|_, cx| refuse_dirty(workspace.read(cx), &plan, path, cx)))??;
    if let Plan::Repull(repull) = &plan
        && repull.local_edits
    {
        // The question comes before the fetch: `no` asks Notion nothing and writes nothing.
        let title = repull_title(repull);
        if !ask_merge(workspace, &title, cx).await? {
            return Err(declined_message(&title));
        }
        // The note may have been edited in an editor while the question was open.
        closed(cx.update(|_, cx| refuse_dirty(workspace.read(cx), &plan, path, cx)))??;
    }

    // Everything is fetched before anything is written.
    let subject = plan.subject();
    let tree = fetch_tree(&*api, plan.page())
        .await
        .map_err(|error: ApiError| api_message(&error, &subject, token))?;

    let rendered = render::page(&tree.page, &tree.blocks);
    let pulled_at = clock();
    let pending = closed(cx.update(|window, cx| {
        let write = Write {
            plan: &plan,
            path,
            tree: &tree,
            rendered: &rendered,
            pulled_at: &pulled_at,
            scope_dir,
        };
        start_write(write, workspace, window, cx)
    }))??;
    let mut merged_of = None;
    let note = match pending {
        Pending::First(task) => match task.await.map_err(|error| error.to_string())? {
            (WriteOutcome::Applied(_), Some(note)) => note,
            _ => return Err(WAITING_MESSAGE.to_string()),
        },
        Pending::Repull(task) => {
            let (note, merged) = task.await.map_err(|error| error.to_string())?;
            merged_of = merged;
            note
        }
    };
    Ok(Done {
        note,
        title: tree.page.title.clone(),
        repull: matches!(plan, Plan::Repull(_)),
        merged: merged_of,
    })
}

/// What a pull says when the Work store kept the change for later and wrote no file.
const WAITING_MESSAGE: &str = "The pull is waiting to land; no file was written.";

enum Pending {
    First(Task<Result<(WriteOutcome, Option<PathBuf>), WriteError>>),
    Repull(Task<Result<(PathBuf, Option<Merged>), WriteError>>),
}

fn failed(error: impl ToString) -> WriteError {
    WriteError::Failed(error.to_string())
}

/// The names under `notes/` that `task`'s files and manifest entries already use. A manifest
/// entry whose file is not on disk in `dir` takes no name: an interrupted first pull leaves one
/// before its markdown, and its retry takes the same name and writes the entry again.
fn taken_names(task: &WorkTask, dir: &Path) -> Vec<String> {
    let files = task
        .files
        .keys()
        .filter_map(|path| path.strip_prefix(NOTES_DIR).ok())
        .filter_map(|path| path.to_str())
        .map(str::to_string);
    let keys = task
        .artifacts
        .iter()
        .flat_map(|manifest| manifest.artifacts.iter())
        .filter(|entry| dir.join(&entry.path).symlink_metadata().is_ok())
        .filter_map(|entry| entry.path.strip_prefix(&format!("{NOTES_DIR}/")))
        .map(str::to_string);
    files.chain(keys).collect()
}

/// The id of the task of `scope_dir`, as the Work store's snapshot has it.
fn task_id(store: &Entity<WorkStore>, scope_dir: &Path, cx: &App) -> Result<String, String> {
    let work = store
        .read(cx)
        .snapshot()
        .ok_or_else(|| WriteError::Off.to_string())?;
    let task = work
        .task_by_dir(scope_dir)
        .ok_or_else(|| bongos_notes::commands::NO_FOLDER_MESSAGE.to_string())?;
    task.id()
        .map(str::to_string)
        .ok_or_else(|| "This task has no id.".to_string())
}

/// Queues `op` on the Work store's writer for the task of `scope_dir`. The writer runs one
/// operation's file writes with nothing in between, and reads the tree again after it.
pub(crate) fn start_on_writer<T: Send + 'static>(
    scope_dir: &Path,
    op: impl FnOnce() -> Result<T, WriteError> + Send + 'static,
    window: &mut Window,
    cx: &mut App,
) -> Result<Task<Result<T, WriteError>>, String> {
    let store = WorkStore::global(cx).ok_or_else(|| WriteError::Off.to_string())?;
    let id = task_id(&store, scope_dir, cx)?;
    let ctx = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
    Ok(store.update(cx, |store, cx| store.write_files(ctx, &id, op, cx)))
}

/// Plans the pull of `path` on the Work store's writer. The plan runs the crash recovery of the
/// scope, which must never run while another pull of the scope is between its writes, and the
/// writer runs one pull's writes with nothing in between.
fn start_plan(
    scope_dir: &Path,
    path: &Path,
    window: &mut Window,
    cx: &mut App,
) -> Result<Task<Result<Result<Plan, String>, WriteError>>, String> {
    let (dir, path) = (scope_dir.to_path_buf(), path.to_path_buf());
    start_on_writer(
        scope_dir,
        move || Ok::<_, WriteError>(pull::plan(&dir, &path)),
        window,
        cx,
    )
}

/// Refuses a pull while the document pulled (`path`) or the note it writes into has unsaved
/// edits in an editor, since the pull replaces the one and may trash the other.
fn refuse_dirty(workspace: &Workspace, plan: &Plan, path: &Path, cx: &App) -> Result<(), String> {
    for document in plan.note().into_iter().chain([path]) {
        if is_dirty(workspace, document, cx) {
            return Err(save_first_message(&file_name(document)));
        }
    }
    Ok(())
}

/// What the merge question and the refusals call a pulled note: its title, else its file name.
fn repull_title(repull: &Repull) -> String {
    if repull.sidecar.title.trim().is_empty() {
        file_name(&repull.note)
    } else {
        repull.sidecar.title.clone()
    }
}

/// The visibility and description the manifest gives `key`; human-only when it has none.
fn entry_of(task: &WorkTask, key: &str) -> (Visibility, String) {
    task_artifacts(task)
        .artifacts
        .into_iter()
        .find(|artifact| artifact.path == key)
        .map(|artifact| {
            (
                artifact.visibility.unwrap_or(Visibility::HumanOnly),
                artifact.description,
            )
        })
        .unwrap_or((Visibility::HumanOnly, String::new()))
}

/// A fetched page and where its pull writes it.
struct Write<'a> {
    plan: &'a Plan,
    /// The document pulled: a link record or a pulled note.
    path: &'a Path,
    tree: &'a PageTree,
    rendered: &'a render::Rendered,
    pulled_at: &'a str,
    scope_dir: &'a Path,
}

/// Queues the writes of a pull on the Work store's writer and returns the pending result. The
/// editors are checked again first, since they may have been edited during the fetch.
fn start_write(
    write: Write,
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Result<Pending, String> {
    let Write {
        plan,
        path,
        tree,
        rendered,
        pulled_at,
        scope_dir,
    } = write;
    refuse_dirty(workspace.read(cx), plan, path, cx)?;
    let store = WorkStore::global(cx).ok_or_else(|| WriteError::Off.to_string())?;
    let work = store
        .read(cx)
        .snapshot()
        .ok_or_else(|| WriteError::Off.to_string())?;
    let task = work
        .task_by_dir(scope_dir)
        .ok_or_else(|| bongos_notes::commands::NO_FOLDER_MESSAGE.to_string())?;
    task.check_writable()
        .map_err(|refused| refused.to_string())?;
    if task.pending.is_some() {
        return Err(bongos_notes::commands::PENDING_MESSAGE.to_string());
    }
    let id = task
        .id()
        .ok_or_else(|| "This task has no id.".to_string())?
        .to_string();
    let ctx = WorkContext::at_keyboard(PersonAtKeyboard::from_action(window, cx));
    let dir = scope_dir.to_path_buf();

    match plan {
        Plan::First(first) => {
            let snapshot = pull::build_snapshot(tree, rendered, &first.link.url, pulled_at, None);
            let chosen = Arc::new(Mutex::new(None));
            let command = first_command(first, tree, &dir, &id, chosen.clone());
            let op = first_op(first, &dir, rendered.markdown.clone(), snapshot, chosen);
            Ok(Pending::First(store.update(cx, |store, cx| {
                store.write_with_files(ctx, command, op, cx)
            })))
        }
        Plan::Repull(repull) => {
            let snapshot = pull::build_snapshot(
                tree,
                rendered,
                &repull.sidecar.url,
                pulled_at,
                Some(&repull.sidecar),
            );
            let op = repull_op(repull, &dir, rendered.clone(), snapshot);
            Ok(Pending::Repull(store.update(cx, |store, cx| {
                store.write_files(ctx, &id, op, cx)
            })))
        }
    }
}

/// The writer's command of a first pull: picks the note's name against the files and entries the
/// task has right now and records the note as an artifact with the link's visibility and
/// description. The chosen name is left in `chosen` for the file operation.
fn first_command(
    first: &FirstPull,
    tree: &PageTree,
    dir: &Path,
    id: &str,
    chosen: Arc<Mutex<Option<String>>>,
) -> impl Fn(&WorkTree, &WorkContext) -> WorkOutcome + Send + 'static {
    let dir = dir.to_path_buf();
    let id = id.to_string();
    let link_key = format!("{NOTES_DIR}/{}", first.link_name);
    let base = first.base_name(&tree.page.title);
    move |work, ctx| {
        if let Ok(mut chosen) = chosen.lock() {
            *chosen = None;
        }
        let task = work
            .task_by_dir(&dir)
            .ok_or_else(|| bongos_notes::commands::NO_FOLDER_MESSAGE.to_string())?;
        if task.pending.is_some() {
            return Err(bongos_notes::commands::PENDING_MESSAGE.to_string());
        }
        let (visibility, description) = entry_of(task, &link_key);
        let name = move_target_name(&dir, &format!("{base}.md"), &taken_names(task, &dir))
            .map_err(|error| error.to_string())?;
        let outcome = commands::artifact_set_entry(
            work,
            ctx,
            &id,
            &format!("{NOTES_DIR}/{name}"),
            visibility,
            &description,
        )?;
        if let Ok(mut chosen) = chosen.lock() {
            *chosen = Some(name);
        }
        Ok(outcome)
    }
}

/// The writer's file operation of a first pull: the note, then the link record to the trash.
fn first_op(
    first: &FirstPull,
    dir: &Path,
    markdown: String,
    mut snapshot: bongos_notion_model::Snapshot,
    chosen: Arc<Mutex<Option<String>>>,
) -> impl FnOnce() -> Result<PathBuf, WriteError> + Send + 'static {
    let dir = dir.to_path_buf();
    let link_path = first.link_path.clone();
    move || {
        let name = chosen
            .lock()
            .ok()
            .and_then(|mut chosen| chosen.take())
            .ok_or_else(|| failed("The note's name was not chosen."))?;
        let note = dir.join(NOTES_DIR).join(&name);
        pull::write_pulled(&note, &markdown, &mut snapshot, Mode::Create).map_err(failed)?;
        let link = pull::notes_relative(&dir, &link_path)
            .ok_or_else(|| failed("The link record is outside the notes folder."))?;
        trash(&dir, &link).map_err(|error| {
            failed(format!(
                "Pulled {name}, but could not move the link record to the trash: {error}"
            ))
        })?;
        Ok(note)
    }
}

/// The writer's file operation of a re-pull: the note, then a stale link record to the trash.
///
/// The markdown is read again first. A note saved with edits while the page was fetched is kept
/// and the pull refused, as when the edits were there before it. A plain re-pull replaces the
/// note; a re-pull of a note with local edits (the owner said `yes` to merging) merges here, on
/// the file as it is at write time, and only when it is still the text the plan read.
fn repull_op(
    repull: &Repull,
    dir: &Path,
    rendered: render::Rendered,
    mut snapshot: bongos_notion_model::Snapshot,
) -> impl FnOnce() -> Result<(PathBuf, Option<Merged>), WriteError> + Send + 'static {
    let dir = dir.to_path_buf();
    let note = repull.note.clone();
    let stale = repull.stale_link.clone();
    let last = repull.sidecar.clone();
    let planned = repull.markdown.clone();
    let merging = repull.local_edits;
    let title = repull_title(repull);
    move || {
        let current = std::fs::read(&note)
            .map_err(|error| failed(format!("Cannot read {}: {error}", file_name(&note))))?;
        let merged = if merging {
            if current != planned {
                return Err(failed(changed_message(&title)));
            }
            let local = String::from_utf8(current)
                .map_err(|_| failed(format!("{} is not valid UTF-8 text.", file_name(&note))))?;
            let outcome = three_way(&last, &local, &rendered);
            pull::write_merged(&note, &outcome.markdown, &rendered.markdown, &mut snapshot)
                .map_err(failed)?;
            Some(Merged {
                blocks: outcome.merged,
                conflicts: outcome.conflicts,
            })
        } else {
            if has_local_edits(&current, &last) {
                return Err(failed(changed_message(&title)));
            }
            pull::write_pulled(&note, &rendered.markdown, &mut snapshot, Mode::Replace)
                .map_err(failed)?;
            None
        };
        if let Some((link_path, _)) = stale {
            let link = pull::notes_relative(&dir, &link_path)
                .ok_or_else(|| failed("The link record is outside the notes folder."))?;
            trash(&dir, &link).map_err(|error| {
                failed(format!(
                    "Pulled {}, but could not move the link record to the trash: {error}",
                    file_name(&note)
                ))
            })?;
        }
        Ok((note, merged))
    }
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Where `path` is open in the editors of the workspace.
fn open_items(workspace: &Workspace, path: &Path, cx: &App) -> Vec<Box<dyn ItemHandle>> {
    let project = workspace.project().read(cx);
    let mut found = Vec::new();
    for pane in workspace.panes() {
        for item in pane.read(cx).items() {
            let at = item
                .project_path(cx)
                .and_then(|project_path| project.absolute_path(&project_path, cx));
            if at.as_deref() == Some(path) {
                found.push(item.boxed_clone());
            }
        }
    }
    found
}

pub(crate) fn is_dirty(workspace: &Workspace, path: &Path, cx: &App) -> bool {
    open_items(workspace, path, cx)
        .iter()
        .any(|item| item.is_dirty(cx))
}

/// Reloads the clean editors of `path` from the disk.
fn reload_open(workspace: &Entity<Workspace>, path: &Path, cx: &mut App) {
    let buffers: Vec<_> = open_items(workspace.read(cx), path, cx)
        .into_iter()
        .filter(|item| !item.is_dirty(cx))
        .filter_map(|item| item.to_any_view().downcast::<Editor>().ok())
        .filter_map(|editor| editor.read(cx).buffer().read(cx).as_singleton())
        .collect();
    if buffers.is_empty() {
        return;
    }
    let project = workspace.read(cx).project().clone();
    project
        .update(cx, |project, cx| {
            project.reload_buffers(buffers.into_iter().collect(), false, cx)
        })
        .detach_and_log_err(cx);
}

/// Shows the pulled note: a re-pulled note's editors reload, and the note opens in the active
/// pane.
fn finish(workspace: &Entity<Workspace>, done: Done, window: &mut Window, cx: &mut App) {
    if done.repull {
        reload_open(workspace, &done.note, cx);
    }
    let path = done.note.clone();
    workspace.update(cx, |workspace, cx| {
        workspace
            .open_abs_path(path, OpenOptions::default(), window, cx)
            .detach_and_log_err(cx);
    });
    let file = file_name(&done.note);
    let message = match done.merged {
        Some(merged) => merged_message(&done.title, &file, merged),
        None => format!("Pulled \"{}\" into {file}", done.title),
    };
    bongos_minibuffer::message(window, cx, message);
}

/// One row of the picker of `notion: pull` or `notion: push`.
struct SyncTarget {
    scope_dir: PathBuf,
    path: PathBuf,
}

/// What a picker row is for: the kinds of note it lists, its prompt and host, and what it does
/// with the note chosen.
struct Picker {
    host: &'static str,
    prompt: &'static str,
    empty_message: &'static str,
    lists: fn(&NoteKind) -> bool,
    start: fn(PathBuf, PathBuf, &mut Window, &mut App),
}

fn lists_for_pull(kind: &NoteKind) -> bool {
    matches!(
        kind,
        NoteKind::NotionPage | NoteKind::NotionDatabase | NoteKind::NotionLocal { .. }
    )
}

fn lists_for_push(kind: &NoteKind) -> bool {
    matches!(kind, NoteKind::NotionLocal { .. })
}

fn pull_start(scope_dir: PathBuf, path: PathBuf, window: &mut Window, cx: &mut App) {
    start_pull(system_clock(), scope_dir, path, window, cx);
}

/// `notion: pull`: asks which Notion link or pulled note of the focused scope to pull.
pub(crate) fn pull_command(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    pick(
        Picker {
            host: PULL_HOST,
            prompt: "Pull from Notion: ",
            empty_message: NOTHING_TO_PULL_MESSAGE,
            lists: lists_for_pull,
            start: pull_start,
        },
        workspace,
        window,
        cx,
    );
}

/// `notion: push`: asks which pulled note of the focused scope to push.
pub(crate) fn push_command(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    pick(
        Picker {
            host: PUSH_HOST,
            prompt: "Push to Notion: ",
            empty_message: NOTHING_TO_PUSH_NOTES_MESSAGE,
            lists: lists_for_push,
            start: start_push,
        },
        workspace,
        window,
        cx,
    );
}

fn pick(
    picker: Picker,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(tree) = bongos_work::ready(workspace, cx) else {
        return;
    };
    let focus = bongos_work::focused(&tree, cx);
    let scopes = bongos_notes::resolve(&tree, focus.as_deref(), None);
    if let Some(error) = scopes.error {
        bongos_minibuffer::message(window, cx, error);
        return;
    }
    let several = scopes.chosen.len() > 1;
    let mut candidates = Vec::new();
    for scope in &scopes.chosen {
        let dir = scope.directory.parent().unwrap_or(&scope.directory);
        for entry in scan(dir).entries {
            if !(picker.lists)(&entry.kind) {
                continue;
            }
            let word = entry.kind.word();
            let secondary = if several {
                format!("{word} · {}", scope.title)
            } else {
                word.to_string()
            };
            candidates.push(
                Candidate::new(
                    entry.title.clone(),
                    SyncTarget {
                        scope_dir: dir.to_path_buf(),
                        path: dir.join(&entry.path),
                    },
                )
                .secondary(secondary),
            );
        }
    }
    if candidates.is_empty() {
        bongos_minibuffer::message(window, cx, picker.empty_message);
        return;
    }
    let start = picker.start;
    let session = Session::completing_read(picker.host, picker.prompt)
        .source(Source::Fixed(candidates))
        .on_confirm(move |outcome, window, cx| {
            if let PromptOutcome::Candidate(value) = outcome
                && let Some(target) = value.downcast_ref::<SyncTarget>()
            {
                start(target.scope_dir.clone(), target.path.clone(), window, cx);
            }
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}
