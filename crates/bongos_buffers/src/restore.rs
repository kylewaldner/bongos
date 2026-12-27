//! Session restore of hidden buffers: the buffers of the live registry that no pane shows come
//! back, hidden, at the next start.
//!
//! The panes' own items come back with the workspace, as before; this module keeps the rest. Its
//! table ([`BuffersDb`]) holds one row per hidden buffer: its order (0 is the most recent), its
//! registry kind, its [`RestoreRecord`] as JSON, and the key of the recovery file that also holds
//! its unsaved text, when one does.
//!
//! The registry is one per process, shared by every OS window, so the table is one set for the
//! process, not one per workspace: each write replaces every row in one transaction with the
//! registry's whole hidden set, so whichever window's change wrote last, the table holds a whole
//! set and never a mix of two. Writes follow registry changes after [`WRITE_DEBOUNCE`] on the
//! foreground executor, and the app's quit writes once more at once. Nothing is written before the
//! restore of the start has run, so an early change cannot replace the saved set.
//!
//! A row comes back by its kind: a file (or prompt) opens its path, with its unsaved text when
//! `session.restore_unsaved_buffers` is on (dirty) and from disk when it is off (clean); a file gone
//! from disk comes back as its unsaved text with no file, and the restore says so once. A scratch
//! buffer comes back empty, as scratch text is never kept. An item buffer comes back through its
//! kind's restorer, or empty from its constructor (see [`crate::kinds::item`]); one that cannot be
//! rebuilt (a note whose id is gone) is skipped with a log line. A surface comes back hidden in the
//! restoring workspace (see [`bongos_buffers_core::surface::restore_surface`]). A terminal or a
//! chat comes back through the restorer its crate registers ([`live::register_restorer`]): a
//! terminal as a new shell in its recorded directory, a chat hidden and ended until it resumes. A row that does not
//! parse or has an unknown kind is skipped with a warning and the others still come back. The
//! rows come back oldest first, so the registry's recency is the saved one.
//!
//! A file, prompt or surface row that parses but cannot come back now (its file does not open, its
//! project is remote, its surface type is not registered yet) is kept: each write saves it again
//! after the live rows, so its unsaved text waits for the next start, until a live buffer of the
//! same path (or surface kind) takes its place. When the table cannot be read at all, nothing is
//! restored and nothing is written for the rest of the run, so the saved set is left as it is.
//!
//! Recovery files and this table agree through a [`RecoveryLink`] that the session's recovery
//! store installs. Each row keeps its own copy of a dirty file's unsaved text: recovery files
//! exist only while the server is on, and reading the text only through them would lose a hidden
//! buffer's edits whenever it is off. The row also names the recovery file holding the same text,
//! and a restore that brings that text back tells the link, which then does not offer the file a
//! second time.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow};
use bongos_buffers_core::{live, surface};
use bongos_buffers_model::{BufferId, RestoreRecord};
use db::{
    sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
    sqlez_macros::sql,
};
use gpui::{App, AsyncWindowContext, Entity, Global, Task, WeakEntity, Window};
use language::Buffer;
use project::project_settings::ProjectSettings;
use settings::Settings as _;
use workspace::{Toast, Workspace};

use crate::{Origin, ScratchBuffers, kinds};

/// How long after a registry change the hidden set is written.
pub const WRITE_DEBOUNCE: Duration = Duration::from_millis(500);

/// One saved hidden buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredRow {
    /// The registry kind ([`live::BufferKind::kind_name`]).
    pub kind: String,
    /// The [`RestoreRecord`] as JSON.
    pub record: String,
    /// The key of the recovery file that also holds the buffer's unsaved text.
    pub recovery_key: Option<String>,
}

/// The table of hidden buffers.
pub struct BuffersDb(ThreadSafeConnection);

impl Domain for BuffersDb {
    const NAME: &str = stringify!(BuffersDb);

    const MIGRATIONS: &[&str] = &[sql!(
        CREATE TABLE hidden_buffers (
            position INTEGER PRIMARY KEY,
            kind TEXT NOT NULL,
            record TEXT NOT NULL,
            recovery_key TEXT
        ) STRICT;
    )];
}

db::static_connection!(BuffersDb, []);

impl BuffersDb {
    /// Every row, the most recent buffer first.
    pub fn rows(&self) -> Result<Vec<StoredRow>> {
        let rows = self.select::<(i64, String, String, Option<String>)>(
            "SELECT position, kind, record, recovery_key FROM hidden_buffers ORDER BY position",
        )?()?;
        Ok(rows
            .into_iter()
            .map(|(_, kind, record, recovery_key)| StoredRow {
                kind,
                record,
                recovery_key,
            })
            .collect())
    }

    /// Replaces every row with `rows`, the most recent first, in one transaction.
    pub fn replace(&self, rows: Vec<StoredRow>) -> impl Future<Output = Result<()>> + use<> {
        let positioned = rows
            .into_iter()
            .enumerate()
            .map(|(position, row)| (position as i64, row))
            .collect();
        self.replace_positioned(positioned)
    }

    /// Replaces every row with `rows` at their given positions, in one transaction: when one
    /// insert fails, the rows from before stay as they were.
    pub(crate) fn replace_positioned(
        &self,
        rows: Vec<(i64, StoredRow)>,
    ) -> impl Future<Output = Result<()>> + use<> {
        let connection = self.0.clone();
        async move {
            connection
                .write(move |connection| {
                    connection.with_savepoint("replace_hidden_buffers", || {
                        connection.exec("DELETE FROM hidden_buffers")?()?;
                        let mut insert = connection
                            .exec_bound::<(i64, String, String, Option<String>)>(
                                "INSERT INTO hidden_buffers (position, kind, record, recovery_key) \
                     VALUES (?, ?, ?, ?)",
                            )?;
                        for (position, row) in rows {
                            insert((position, row.kind, row.record, row.recovery_key))?;
                        }
                        Ok(())
                    })
                })
                .await
        }
    }
}

/// How the session's recovery files and this table agree; the recovery store installs it.
pub trait RecoveryLink: 'static {
    /// The key of the recovery file holding the unsaved text of the file at `path`, when one does.
    fn key_for(&self, path: &Path, cx: &App) -> Option<String>;
    /// Tells recovery that `text`, which an earlier run kept under `key`, is back in a live buffer,
    /// so its recovery file is not offered again.
    fn restored(&self, key: &str, text: &str, cx: &mut App);
}

/// Installs the recovery link, or removes it with `None`.
pub fn set_recovery_link(link: Option<Rc<dyn RecoveryLink>>, cx: &mut App) {
    cx.default_global::<RestoreState>().link = link;
}

fn recovery_link(cx: &App) -> Option<Rc<dyn RecoveryLink>> {
    cx.try_global::<RestoreState>()?.link.clone()
}

/// What a restore did, for its caller and the tests.
#[derive(Debug, Default, PartialEq)]
pub struct RestoreReport {
    /// The buffers that came back, in the order they were registered (oldest first).
    pub restored: Vec<BufferId>,
    /// The rows that were skipped, each with why, as logged.
    pub skipped: Vec<String>,
    /// The rows that could not come back now and are kept for the next start, each with why.
    pub kept: Vec<String>,
    /// What the restore echoed.
    pub echoed: Vec<String>,
}

/// A buffer restored without its file (the file was gone), kept so its text is saved again.
struct Orphan {
    path: String,
    buffer: WeakEntity<Buffer>,
}

#[derive(Default)]
struct RestoreState {
    /// Whether the restore of the start has run, after which changes are written.
    restored: bool,
    /// Whether a restore was started.
    started: bool,
    pending: Option<Task<()>>,
    link: Option<Rc<dyn RecoveryLink>>,
    orphans: HashMap<BufferId, Orphan>,
    /// The saved rows the restore could not bring back, the most recent first, written again
    /// after the live ones.
    kept: Vec<StoredRow>,
    /// The paths whose open a test fails.
    #[cfg(test)]
    failing_opens: Vec<String>,
    /// Whether a test fails the registration of every restored file buffer.
    #[cfg(test)]
    failing_registers: bool,
}

impl Global for RestoreState {}

/// Writes the hidden set after each registry change and at quit, and restores the saved set in
/// the first workspace window that opens.
pub fn init(cx: &mut App) {
    cx.default_global::<RestoreState>();
    if let Some(subscription) = live::subscribe(cx, |event, cx| {
        // A row fact that changed (title, dirty flag) leaves the hidden set as it is; scheduling
        // a write for each would keep pushing the debounced write back.
        if matches!(event, live::LiveBuffersEvent::Updated(_)) {
            return;
        }
        if let live::LiveBuffersEvent::Removed(id) = event
            && cx.has_global::<RestoreState>()
        {
            cx.global_mut::<RestoreState>().orphans.remove(id);
        }
        schedule_write(cx);
    }) {
        subscription.detach();
    }
    cx.on_app_quit(|cx| {
        let flushing = flush(cx);
        async move {
            if let Err(error) = flushing.await {
                log::error!("could not save the hidden buffers: {error:#}");
            }
        }
    })
    .detach();
    cx.observe_new(
        |_: &mut Workspace, window: Option<&mut Window>, cx: &mut gpui::Context<Workspace>| {
            let Some(window) = window else {
                return;
            };
            if !active(cx) || cx.global::<RestoreState>().started {
                return;
            }
            cx.global_mut::<RestoreState>().started = true;
            let workspace = cx.entity();
            let handle = window.window_handle();
            App::defer(cx, move |cx| {
                handle
                    .update(cx, |_, window, cx| {
                        restore(&workspace, window, cx).detach();
                    })
                    .ok();
            });
        },
    )
    .detach();
}

/// Whether hidden buffers are saved and restored: the app has its database.
fn active(cx: &App) -> bool {
    cx.has_global::<db::AppDatabase>() && cx.has_global::<RestoreState>()
}

fn schedule_write(cx: &mut App) {
    if !active(cx) || !cx.global::<RestoreState>().restored {
        return;
    }
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(WRITE_DEBOUNCE).await;
        let writing = cx.update(|cx| {
            cx.global_mut::<RestoreState>().pending.take();
            write_now(cx)
        });
        if let Err(error) = writing.await {
            log::error!("could not save the hidden buffers: {error:#}");
        }
    });
    cx.global_mut::<RestoreState>().pending = Some(task);
}

/// Writes the hidden set now, dropping a write that waited on the debounce. Resolves at once
/// when nothing is saved (see the module docs).
pub fn flush(cx: &mut App) -> impl Future<Output = Result<()>> + use<> {
    let writing = if active(cx) && cx.global::<RestoreState>().restored {
        cx.global_mut::<RestoreState>().pending.take();
        Some(write_now(cx))
    } else {
        None
    };
    async move {
        match writing {
            Some(writing) => writing.await,
            None => Ok(()),
        }
    }
}

fn write_now(cx: &mut App) -> impl Future<Output = Result<()>> + use<> {
    let mut rows = hidden_rows(cx);
    if !cx.global::<RestoreState>().kept.is_empty() {
        // A live buffer of a kept row's path (or surface kind) takes its place for good.
        let live = live_identities(cx);
        let state = cx.global_mut::<RestoreState>();
        state
            .kept
            .retain(|row| stored_identity(row).is_none_or(|identity| !live.contains(&identity)));
        rows.extend(state.kept.iter().cloned());
    }
    BuffersDb::global(cx).replace(rows)
}

/// What a saved row stands for, so a kept row and a live buffer of the same thing are one.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Identity {
    Path(String),
    Surface(String),
}

fn identity(kind: &str, record: &RestoreRecord) -> Option<Identity> {
    match record {
        RestoreRecord::File { path, .. } | RestoreRecord::Prompt { path, .. } => {
            Some(Identity::Path(path.clone()))
        }
        RestoreRecord::Item { kind: item, .. } if kind == surface::SURFACE_KIND => {
            Some(Identity::Surface(item.clone()))
        }
        _ => None,
    }
}

fn stored_identity(row: &StoredRow) -> Option<Identity> {
    let record = serde_json::from_str::<RestoreRecord>(&row.record).ok()?;
    identity(&row.kind, &record)
}

/// What every live buffer stands for, shown or hidden.
fn live_identities(cx: &App) -> HashSet<Identity> {
    let Some(registry) = live::LiveBuffers::global(cx) else {
        return HashSet::default();
    };
    live::list(cx)
        .into_iter()
        .filter_map(|row| {
            let record = registry.read(cx).kind(row.id)?.restore_record(cx)?;
            identity(row.kind, &record)
        })
        .collect()
}

/// The rows of every buffer no pane shows, the most recent first. A buffer that records nothing
/// is not saved.
pub fn hidden_rows(cx: &App) -> Vec<StoredRow> {
    let Some(registry) = live::LiveBuffers::global(cx) else {
        return Vec::new();
    };
    let link = recovery_link(cx);
    let keep_text = ProjectSettings::get_global(cx)
        .session
        .restore_unsaved_buffers;
    let orphans = cx.try_global::<RestoreState>().map(|state| &state.orphans);
    live::list(cx)
        .into_iter()
        .filter(|row| row.shown_in.is_empty())
        .filter_map(|row| {
            let kind = registry.read(cx).kind(row.id)?;
            let record = kind.restore_record(cx).or_else(|| {
                // A file-less buffer is only its text, so it is not saved without it.
                let orphan = orphans?.get(&row.id).filter(|_| keep_text)?;
                let buffer = orphan.buffer.upgrade()?;
                let buffer = buffer.read(cx);
                (buffer.file().is_none() && buffer.is_dirty()).then(|| RestoreRecord::File {
                    path: orphan.path.clone(),
                    cursor_offset: 0,
                    unsaved_text: Some(buffer.text()),
                })
            })?;
            let mut record = record;
            if !keep_text {
                match &mut record {
                    RestoreRecord::File { unsaved_text, .. }
                    | RestoreRecord::Prompt { unsaved_text, .. } => *unsaved_text = None,
                    _ => {}
                }
            }
            let recovery_key = match &record {
                RestoreRecord::File {
                    path,
                    unsaved_text: Some(_),
                    ..
                }
                | RestoreRecord::Prompt {
                    path,
                    unsaved_text: Some(_),
                    ..
                } => link
                    .as_ref()
                    .and_then(|link| link.key_for(Path::new(path), cx)),
                _ => None,
            };
            let record = serde_json::to_string(&record)
                .inspect_err(|error| log::error!("could not save a hidden buffer: {error}"))
                .ok()?;
            Some(StoredRow {
                kind: row.kind.to_string(),
                record,
                recovery_key,
            })
        })
        .collect()
}

/// A row read back, ready to restore.
struct Parsed {
    kind: String,
    record: RestoreRecord,
    recovery_key: Option<String>,
}

fn parse(row: StoredRow) -> Result<Parsed> {
    let record: RestoreRecord = serde_json::from_str(&row.record)
        .with_context(|| format!("a {} row does not parse", row.kind))?;
    let fits = matches!(
        (row.kind.as_str(), &record),
        (
            "file",
            RestoreRecord::File { .. } | RestoreRecord::Prompt { .. }
        ) | (
            "prompt",
            RestoreRecord::File { .. } | RestoreRecord::Prompt { .. }
        ) | ("scratch", RestoreRecord::Scratch { .. })
            | ("item", RestoreRecord::Item { .. })
            | (surface::SURFACE_KIND, RestoreRecord::Item { .. })
            | ("terminal", RestoreRecord::Terminal { .. })
            | ("chat", RestoreRecord::Chat { .. })
    );
    anyhow::ensure!(fits, "a row of unknown kind {}", row.kind);
    Ok(Parsed {
        kind: row.kind,
        record,
        recovery_key: row.recovery_key,
    })
}

/// Restores the saved hidden buffers in `workspace`, hidden, oldest first, then starts writing
/// the registry's changes. Restores nothing while hidden buffers are not saved.
pub fn restore(
    workspace: &Entity<Workspace>,
    window: &mut Window,
    cx: &mut App,
) -> Task<RestoreReport> {
    if !active(cx) {
        return Task::ready(RestoreReport::default());
    }
    cx.global_mut::<RestoreState>().started = true;
    let rows = match BuffersDb::global(cx).rows() {
        Ok(rows) => rows,
        Err(error) => {
            // Writing now would replace the saved set with this run's: nothing is written.
            log::error!(
                "could not read the hidden buffers, so none are restored or saved this run: \
                 {error:#}"
            );
            return Task::ready(RestoreReport::default());
        }
    };
    if rows.is_empty() {
        cx.global_mut::<RestoreState>().restored = true;
        return Task::ready(RestoreReport::default());
    }
    let workspace = workspace.clone();
    window.spawn(cx, async move |cx| {
        let mut report = RestoreReport::default();
        let mut gone = Vec::new();
        let mut kept = Vec::new();
        for row in rows.into_iter().rev() {
            let parsed = match parse(row.clone()) {
                Ok(parsed) => parsed,
                Err(error) => {
                    skip(&mut report, format!("skipping a hidden buffer: {error:#}"));
                    continue;
                }
            };
            // An item that cannot be rebuilt (a note whose id is gone) has nothing to wait for;
            // any other row keeps what it saved for the next start.
            let keep = parsed.kind != "item";
            match restore_row(parsed, &workspace, &mut gone, cx).await {
                Ok(Some(id)) => report.restored.push(id),
                Ok(None) => {}
                Err(error) if keep => {
                    let line = format!(
                        "could not restore a hidden buffer, kept for the next start: {error:#}"
                    );
                    log::warn!("{line}");
                    report.kept.push(line);
                    kept.push(row);
                }
                Err(error) => skip(&mut report, format!("skipping a hidden buffer: {error:#}")),
            }
        }
        if !gone.is_empty() {
            let message = gone_message(&gone);
            cx.update(|_, cx| echo(&workspace, &message, cx)).ok();
            report.echoed.push(message);
        }
        // The rows were read oldest first; they are saved most recent first.
        kept.reverse();
        cx.update(|_, cx| {
            let state = cx.global_mut::<RestoreState>();
            state.kept = kept;
            state.restored = true;
            schedule_write(cx);
        })
        .ok();
        report
    })
}

/// What the restore echoes about the files that were gone.
pub fn gone_message(paths: &[String]) -> String {
    format!(
        "Restored without their files, which are gone: {}",
        paths.join(", ")
    )
}

fn skip(report: &mut RestoreReport, line: String) {
    log::warn!("{line}");
    report.skipped.push(line);
}

fn echo(workspace: &Entity<Workspace>, message: &str, cx: &mut App) {
    workspace.update(cx, |workspace, cx| {
        workspace.show_toast(
            Toast::new(live::echo_id(message), message.to_string()).autohide(),
            cx,
        )
    });
}

async fn restore_row(
    parsed: Parsed,
    workspace: &Entity<Workspace>,
    gone: &mut Vec<String>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<BufferId>> {
    match parsed.record {
        RestoreRecord::File {
            path,
            cursor_offset,
            unsaved_text,
        }
        | RestoreRecord::Prompt {
            path,
            cursor_offset,
            unsaved_text,
        } => {
            restore_file(
                path,
                cursor_offset,
                unsaved_text,
                parsed.recovery_key,
                workspace,
                gone,
                cx,
            )
            .await
        }
        RestoreRecord::Scratch { name } => cx.update(|window, cx| {
            // Scratch text is never kept: the buffer comes back empty.
            workspace.update(cx, |workspace, cx| {
                ScratchBuffers::create(workspace, &name, Origin::User, window, cx)
            });
            Ok(None)
        })?,
        record @ RestoreRecord::Item { .. } if parsed.kind == surface::SURFACE_KIND => cx
            .update(|window, cx| surface::restore_surface(&record, workspace, window, cx))?
            .map(Some),
        record @ RestoreRecord::Item { .. } => {
            let rebuilding =
                cx.update(|window, cx| kinds::item::restore_item(&record, workspace, window, cx))?;
            let item = rebuilding.await?;
            cx.update(|_, cx| kinds::item::register_hidden(workspace, item, cx))
                .map_err(|error| anyhow!("{error:#}"))
        }
        record @ (RestoreRecord::Terminal { .. } | RestoreRecord::Chat { .. }) => {
            let restoring = cx.update(|window, cx| {
                let restorer = live::restorer(&parsed.kind, cx)
                    .with_context(|| format!("no restorer for {} buffers", parsed.kind))?;
                anyhow::Ok(restorer(record, workspace, window, cx))
            })??;
            restoring.await
        }
    }
}

async fn restore_file(
    path: String,
    cursor_offset: usize,
    unsaved_text: Option<String>,
    recovery_key: Option<String>,
    workspace: &Entity<Workspace>,
    gone: &mut Vec<String>,
    cx: &mut AsyncWindowContext,
) -> Result<Option<BufferId>> {
    let (project, keep_text) = cx.update(|_, cx| {
        let project = workspace.read(cx).project().clone();
        let keep = ProjectSettings::get_global(cx)
            .session
            .restore_unsaved_buffers;
        (project, keep)
    })?;
    let text = unsaved_text.filter(|_| keep_text);
    let abs_path = PathBuf::from(&path);
    let fs = cx.update(|_, cx| project.read(cx).fs().clone())?;
    let exists = fs.is_file(&abs_path).await;
    #[cfg(test)]
    cx.update(|_, cx| {
        let failing = cx.global::<RestoreState>().failing_opens.contains(&path);
        anyhow::ensure!(!failing, "the test fails the open of {path}");
        Ok(())
    })??;
    let buffer = if exists {
        let opening = cx.update(|_, cx| {
            project.update(cx, |project, cx| project.open_local_buffer(&abs_path, cx))
        })?;
        opening.await?
    } else {
        if text.is_none() {
            // A clean buffer of a file that is gone has nothing left to bring back.
            log::info!("not restoring the hidden buffer of {path}: the file is gone");
            return Ok(None);
        }
        cx.update(|_, cx| {
            project.update(cx, |project, cx| {
                anyhow::ensure!(
                    project.is_local(),
                    "a buffer with no file needs a local project"
                );
                Ok(project.create_local_buffer("", None, false, cx))
            })
        })??
    };
    let restored_text = cx.update(|_, cx| {
        let text = text?;
        buffer.update(cx, |buffer, cx| buffer.set_text(text.as_str(), cx));
        Some(text)
    })?;
    let id = cx.update(|window, cx| {
        #[cfg(test)]
        if cx.global::<RestoreState>().failing_registers {
            return None;
        }
        let pane = workspace.read(cx).active_pane().clone();
        kinds::file::register_hidden(workspace, &pane, buffer.clone(), cursor_offset, window, cx)
    })?;
    // Only a registered buffer keeps the text: until then recovery keeps its own copy.
    let id = id.with_context(|| format!("the buffer of {path} could not be registered"))?;
    if let (Some(key), Some(text)) = (recovery_key.as_ref(), restored_text.as_ref()) {
        cx.update(|_, cx| {
            if let Some(link) = recovery_link(cx) {
                link.restored(key, text, cx);
            }
        })?;
    }
    if !exists {
        gone.push(path.clone());
        cx.update(|_, cx| {
            cx.global_mut::<RestoreState>().orphans.insert(
                id,
                Orphan {
                    path,
                    buffer: buffer.downgrade(),
                },
            );
        })?;
    }
    Ok(Some(id))
}

#[cfg(test)]
#[path = "restore_tests.rs"]
mod tests;
