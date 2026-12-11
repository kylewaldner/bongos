//! Live stale detection and rebinding, a child of the diagram tab ([`super`]) so it reaches its
//! state.
//!
//! The tab watches every file a box of its diagram is bound to. A change is re-resolved
//! `diagram.rebind_debounce_ms` after the last event (on the app's executor timer), and the diagram
//! is resolved as soon as it is shown, so edits made while it was closed are found too. Each pass
//! reads the bound files off the main thread and resolves every binding with
//! [`resolve`](bongos_diagram_model::resolve): a code binding is ok, moved (with the proposed lines)
//! or stale (with a reason); a missing file, a file that cannot be read or a path outside the code
//! root makes only its own boxes stale. A hunk binding is ok while the pull request's head is the one
//! it was read at and stale otherwise; it is never moved. The result is [`LiveBindings`], which the
//! tab shows as a marker on each moved or stale box.
//!
//! A pass asked for while one runs is not started at once: one more pass runs when the running one
//! ends, however many were asked for, so an edit saved during a pass is never lost.
//!
//! Resolving never writes. Only a rebind does, and the canvas first: `diagram: rebind` gives the
//! selected box the lines its moved binding proposes, or the lines selected in a code editor;
//! `diagram: rebind all moved` (or `C-u diagram: rebind`) rebinds every moved box in one write of the
//! canvas. After the canvas, the header line of each rebound box's note gets the new `code:` part;
//! the rest of the note is kept byte for byte. When the process stops between the two writes, the
//! header is put right the next time the diagram opens.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::io;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram_model::notes::{NoteHeader, find_header, rewrite_header};
use bongos_diagram_model::resolve::{Resolution, resolve_hunks, resolve_read};
use bongos_diagram_model::{BindingState, CodeBinding, Diagram, Node};
use bongos_review_model::PrKey;
use bongos_work_model::files::write_atomic_checked;
use editor::Editor;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, Context, Entity, Task, Window};
use settings::Settings as _;
use workspace::Workspace;

use super::{DiagramView, ViewRow};
use crate::DiagramSettings;
use crate::actions::{NO_DIAGRAM_MESSAGE, show_toast};
use crate::generate;
use crate::notes::{self as box_notes, Target};
use crate::paint::Decoration;
use crate::store::DiagramStore;
use crate::store::edit::DiagramEdit;

/// What a box is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Bound {
    /// Lines of a file, relative to the code root.
    Code { path: String },
    /// Hunks of a pull request, read at `head`.
    Hunks { head: String },
}

/// The live state of one box's binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveBinding {
    pub bound: Bound,
    pub resolution: Resolution,
}

/// The live state of the bindings of a diagram's boxes, by box id. A box with no binding, or with
/// hunks whose pull request's head is not known, has none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveBindings {
    boxes: BTreeMap<String, LiveBinding>,
}

impl LiveBindings {
    /// The live binding of the box `id`.
    pub fn get(&self, id: &str) -> Option<&LiveBinding> {
        self.boxes.get(id)
    }

    /// The state of the box `id`'s binding.
    pub fn state(&self, id: &str) -> Option<BindingState> {
        self.get(id).map(|live| live.resolution.state())
    }

    /// Every box with a live binding, by id.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &LiveBinding)> {
        self.boxes.iter().map(|(id, live)| (id.as_str(), live))
    }

    /// The boxes that are moved or stale, by id.
    pub fn needing_attention(&self) -> impl Iterator<Item = (&str, &LiveBinding)> {
        self.iter()
            .filter(|(_, live)| live.resolution != Resolution::Ok)
    }

    /// The boxes whose code moved, with the lines proposed for each.
    pub fn moved(&self) -> Vec<(String, u32, u32)> {
        self.iter()
            .filter_map(|(id, live)| match live.resolution {
                Resolution::Moved {
                    start_line,
                    end_line,
                } => Some((id.to_string(), start_line, end_line)),
                _ => None,
            })
            .collect()
    }

    pub fn is_empty(&self) -> bool {
        self.boxes.is_empty()
    }
}

/// The file of a bound path under `root`; `None` for a path that is empty or leaves the root.
pub fn bound_file(root: &Path, path: &str) -> Option<PathBuf> {
    let relative = Path::new(path);
    let inside = relative
        .components()
        .all(|component| matches!(component, Component::Normal(_)));
    (inside && !path.is_empty()).then(|| root.join(relative))
}

/// Every file the boxes of `diagram` are bound to, under `root`.
pub fn bound_files(diagram: &Diagram, root: &Path) -> BTreeSet<PathBuf> {
    diagram
        .nodes
        .iter()
        .filter_map(|node| node.bongos.as_ref()?.code.as_ref())
        .filter_map(|code| bound_file(root, &code.path))
        .collect()
}

/// Resolves every binding of `diagram`: code against the files under `root` as `read` gives them
/// (each file read once), hunks against the pull request heads in `heads`. Without a root no code
/// binding is judged. Never writes.
pub fn resolve_diagram(
    diagram: &Diagram,
    root: Option<&Path>,
    heads: &HashMap<PrKey, String>,
    read: &dyn Fn(&Path) -> io::Result<String>,
) -> LiveBindings {
    let mut texts: HashMap<PathBuf, Result<String, (io::ErrorKind, String)>> = HashMap::new();
    let mut boxes = BTreeMap::new();
    for node in &diagram.nodes {
        let Some(meta) = node.bongos.as_ref() else {
            continue;
        };
        if let (Some(code), Some(root)) = (meta.code.as_ref(), root) {
            let resolution = match bound_file(root, &code.path) {
                None => Resolution::Stale {
                    reason: "the path leaves the code root".to_string(),
                },
                Some(file) => {
                    let text = texts.entry(file.clone()).or_insert_with(|| {
                        read(&file).map_err(|error| (error.kind(), error.to_string()))
                    });
                    match text {
                        Ok(text) => resolve_read(code, Ok(text)),
                        Err((io::ErrorKind::NotFound, _)) => Resolution::Stale {
                            reason: "file not found".to_string(),
                        },
                        Err((_, error)) => resolve_read(code, Err(error)),
                    }
                }
            };
            boxes.insert(
                node.id.clone(),
                LiveBinding {
                    bound: Bound::Code {
                        path: code.path.clone(),
                    },
                    resolution,
                },
            );
        } else if let Some(hunks) = meta.hunks.as_ref()
            && let Some(head) = hunks.pr_key().and_then(|key| heads.get(&key))
        {
            boxes.insert(
                node.id.clone(),
                LiveBinding {
                    bound: Bound::Hunks {
                        head: hunks.head.clone(),
                    },
                    resolution: resolve_hunks(hunks, head),
                },
            );
        }
    }
    LiveBindings { boxes }
}

/// The lines `start..=end` (1-based) of `text`, without line endings.
fn lines_of(text: &str, start: u32, end: u32) -> Vec<String> {
    text.lines()
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .skip(start.saturating_sub(1) as usize)
        .take(end.saturating_sub(start) as usize + 1)
        .map(str::to_string)
        .collect()
}

/// `code` bound to the lines `start..=end` of `path`, whose text is `text`. A binding with a
/// snippet gets the lines there as its new snippet, so it resolves as ok afterwards; a written
/// state becomes ok. `None` for a range that is not inside the text.
pub fn rebound(
    code: Option<&CodeBinding>,
    path: &str,
    start: u32,
    end: u32,
    text: &str,
) -> Option<CodeBinding> {
    let count = text.lines().count() as u32;
    if start == 0 || start > end || end > count {
        return None;
    }
    let lines = lines_of(text, start, end);
    Some(match code {
        Some(code) => {
            let mut new = code.clone();
            if new.path != path {
                new.symbol = None;
            }
            new.path = path.to_string();
            new.proposal = None;
            new.start_line = start;
            new.end_line = end;
            if new.snippet.is_some() {
                new.snippet = Some(lines);
            }
            if new.state.is_some() {
                new.state = Some(BindingState::Ok);
            }
            new
        }
        None => CodeBinding {
            path: path.to_string(),
            start_line: start,
            end_line: end,
            symbol: None,
            snippet: Some(lines),
            state: None,
            proposal: None,
            extra: Default::default(),
        },
    })
}

/// The note text with its header's `code:` part made `code`; `None` when the note has no header
/// for `box_id` or the header says `code` already.
pub fn header_for_code(text: &str, box_id: &str, code: &CodeBinding) -> Option<String> {
    let (_, header) = find_header(text)?;
    let wanted = Some((code.path.clone(), code.start_line, code.end_line));
    if header.box_id != box_id || header.code == wanted {
        return None;
    }
    rewrite_header(
        text,
        &NoteHeader {
            code: wanted,
            ..header
        },
    )
}

/// The message of a compare before rename that found the note changed.
const CHANGED: &str = "the note changed while its header was being written";

/// Rewrites the header of the note file `file` for `code`, re-reading the note right before the
/// rename and starting over when it changed. A note with nothing to change is left alone.
pub fn rewrite_note_header(file: &Path, box_id: &str, code: &CodeBinding) -> io::Result<bool> {
    for _ in 0..box_notes::APPEND_TRIES {
        let old = std::fs::read_to_string(file)?;
        let Some(new) = header_for_code(&old, box_id, code) else {
            return Ok(false);
        };
        let written = write_atomic_checked(file, new.as_bytes(), || {
            if std::fs::read(file)? == old.as_bytes() {
                Ok(())
            } else {
                Err(io::Error::new(io::ErrorKind::WouldBlock, CHANGED))
            }
        });
        match written {
            Ok(()) => return Ok(true),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && error.to_string() == CHANGED => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other(format!("{CHANGED}, over and over")))
}

/// Puts the header of every bound box's note in the task in `task_dir` right: what the canvas
/// says wins. Returns the notes rewritten; failures are logged.
pub fn reconcile_notes(task_dir: &Path, slug: &str, diagram: &Diagram) -> Vec<String> {
    let mut rewritten = Vec::new();
    for node in &diagram.nodes {
        let Some(code) = node.bongos.as_ref().and_then(|meta| meta.code.as_ref()) else {
            continue;
        };
        if let Some(key) = rewrite_box_note(task_dir, slug, node, code) {
            rewritten.push(key);
        }
    }
    rewritten
}

/// Rewrites the header of the note of `node` for `code`; the note's key when it was rewritten.
fn rewrite_box_note(
    task_dir: &Path,
    slug: &str,
    node: &Node,
    code: &CodeBinding,
) -> Option<String> {
    let Target::Existing(key) = box_notes::target_of(task_dir, slug, node) else {
        return None;
    };
    let file = box_notes::note_file(task_dir, &key)?;
    match rewrite_note_header(&file, &node.id, code) {
        Ok(true) => Some(key),
        Ok(false) => None,
        Err(error) => {
            log::warn!("could not rewrite the header of {key}: {error}");
            None
        }
    }
}

/// Like [`rewrite_box_note`], but a failed rewrite gives the note's key as the error.
fn try_rewrite_box_note(
    task_dir: &Path,
    slug: &str,
    node: &Node,
    code: &CodeBinding,
) -> Result<(), String> {
    let Target::Existing(key) = box_notes::target_of(task_dir, slug, node) else {
        return Ok(());
    };
    let Some(file) = box_notes::note_file(task_dir, &key) else {
        return Ok(());
    };
    rewrite_note_header(&file, &node.id, code)
        .map(|_| ())
        .map_err(|error| {
            log::warn!("could not rewrite the header of {key}: {error}");
            key
        })
}

/// The text `diagram: list stale` shows: each moved and stale box, or that there are none.
pub fn stale_report(diagram: &Diagram, live: &LiveBindings) -> String {
    let mut lines = Vec::new();
    for (id, binding) in live.needing_attention() {
        let title = diagram
            .nodes
            .iter()
            .find(|node| node.id == id)
            .map(box_notes::box_title)
            .unwrap_or_else(|| id.to_string());
        let what = match &binding.bound {
            Bound::Code { path } => path.clone(),
            Bound::Hunks { head } => format!("hunks at {head}"),
        };
        lines.push(match &binding.resolution {
            Resolution::Moved {
                start_line,
                end_line,
            } => format!("Moved: {title} ({what}, now lines {start_line}-{end_line})"),
            Resolution::Stale { reason } => format!("Stale: {title} ({what}: {reason})"),
            Resolution::Ok => continue,
        });
    }
    if lines.is_empty() {
        "No box is stale or moved".to_string()
    } else {
        lines.join("\n")
    }
}

/// A test hook run off the main thread after pass `n` read the bound files.
#[cfg(test)]
pub(crate) type AfterRead = Arc<dyn Fn(u64) + Send + Sync>;

/// The live binding state of a tab, and the watch behind it.
pub(crate) struct Tracker {
    live: LiveBindings,
    /// The code root set for the tab; the task's when none is.
    code_root: Option<PathBuf>,
    heads: HashMap<PrKey, String>,
    running: bool,
    again: bool,
    passes: u64,
    reconciled: bool,
    rebinding: bool,
    files: Arc<BTreeSet<PathBuf>>,
    watched: BTreeSet<PathBuf>,
    watches: Vec<Task<()>>,
    debounce: Option<Task<()>>,
    #[cfg(test)]
    after_read: Option<AfterRead>,
}

impl Tracker {
    pub(crate) fn new() -> Self {
        Self {
            live: LiveBindings::default(),
            code_root: None,
            heads: HashMap::new(),
            running: false,
            again: false,
            passes: 0,
            reconciled: false,
            rebinding: false,
            files: Arc::new(BTreeSet::new()),
            watched: BTreeSet::new(),
            watches: Vec::new(),
            debounce: None,
            #[cfg(test)]
            after_read: None,
        }
    }
}

impl DiagramView {
    /// The live state of the bindings of the diagram's boxes, as the last pass found it.
    pub fn live_bindings(&self) -> &LiveBindings {
        &self.stale.live
    }

    /// How many passes have started since the tab opened.
    pub fn resolve_passes(&self) -> u64 {
        self.stale.passes
    }

    /// Resolves code bindings against files under `root` instead of the task's code root.
    pub fn set_code_root(&mut self, root: Option<PathBuf>) {
        self.stale.code_root = root;
    }

    /// Notes the head commit of the pull request `pr`, against which hunk bindings resolve, and
    /// resolves again.
    pub fn set_pr_head(&mut self, pr: PrKey, head: String, cx: &mut Context<Self>) {
        self.stale.heads.insert(pr, head);
        self.recheck(cx);
    }

    #[cfg(test)]
    pub(crate) fn set_after_read(&mut self, hook: Option<AfterRead>) {
        self.stale.after_read = hook;
    }

    pub(super) fn code_root(&self, cx: &App) -> Option<PathBuf> {
        self.stale
            .code_root
            .clone()
            .or_else(|| generate::root_of(&self.row.task_id, cx))
    }

    /// The diagram shown changed: watches its bound files and resolves it at once.
    pub(super) fn bindings_changed(&mut self, cx: &mut Context<Self>) {
        let root = self.code_root(cx);
        let files = match (self.diagram.as_deref(), root.as_deref()) {
            (Some(diagram), Some(root)) => bound_files(diagram, root),
            _ => BTreeSet::new(),
        };
        let dirs: BTreeSet<PathBuf> = files
            .iter()
            .filter_map(|file| file.parent().map(Path::to_path_buf))
            .collect();
        self.stale.files = Arc::new(files);
        if dirs != self.stale.watched {
            self.stale.watches = dirs.iter().map(|dir| self.watch(dir.clone(), cx)).collect();
            self.stale.watched = dirs;
        }
        self.recheck(cx);
    }

    /// Watches `dir` for changes of the bound files in it.
    fn watch(&self, dir: PathBuf, cx: &mut Context<Self>) -> Task<()> {
        let fs = self.store.read(cx).fs();
        cx.spawn(async move |this, cx| {
            // No latency of the watcher's own: `schedule_recheck` is the one debounce.
            let (mut events, _watcher) = fs.watch(&dir, Duration::ZERO).await;
            while let Some(batch) = events.next().await {
                let Ok(hit) = this.read_with(cx, |this, _| {
                    batch
                        .iter()
                        .any(|event| this.stale.files.contains(&event.path))
                }) else {
                    return;
                };
                if hit
                    && this
                        .update(cx, |this, cx| this.schedule_recheck(cx))
                        .is_err()
                {
                    return;
                }
            }
        })
    }

    /// Resolves again `diagram.rebind_debounce_ms` after the last call.
    pub fn schedule_recheck(&mut self, cx: &mut Context<Self>) {
        let wait = debounce(cx);
        self.stale.debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            this.update(cx, |this, cx| this.recheck(cx)).ok();
        }));
    }

    /// Resolves every binding now, or right after the pass that is running.
    pub fn recheck(&mut self, cx: &mut Context<Self>) {
        if self.stale.running {
            self.stale.again = true;
            return;
        }
        let Some(diagram) = self.diagram.clone() else {
            return;
        };
        self.stale.running = true;
        self.stale.passes += 1;
        let pass = self.stale.passes;
        let root = self.code_root(cx);
        let heads = self.stale.heads.clone();
        #[cfg(test)]
        let hook = self.stale.after_read.clone();
        let read = cx.background_spawn(async move {
            let live = resolve_diagram(&diagram, root.as_deref(), &heads, &|path| {
                std::fs::read_to_string(path)
            });
            #[cfg(test)]
            if let Some(hook) = hook {
                hook(pass);
            }
            let _ = pass;
            live
        });
        cx.spawn(async move |this, cx| {
            let live = read.await;
            this.update(cx, |this, cx| this.finish_pass(live, cx)).ok();
        })
        .detach();
    }

    fn finish_pass(&mut self, live: LiveBindings, cx: &mut Context<Self>) {
        self.stale.running = false;
        if self.stale.live != live {
            self.stale.live = live;
            self.apply_binding_markers();
        }
        if !self.stale.reconciled {
            self.stale.reconciled = true;
            self.reconcile(cx);
        }
        if std::mem::take(&mut self.stale.again) {
            self.recheck(cx);
        }
        cx.notify();
    }

    /// Puts a marker on every moved or stale box, and takes it off the others.
    fn apply_binding_markers(&mut self) {
        let decorations = Rc::make_mut(&mut self.decorations);
        for decoration in decorations.values_mut() {
            decoration.binding = None;
        }
        for (id, live) in self.stale.live.needing_attention() {
            decorations.entry(id.to_string()).or_default().binding = Some(live.resolution.state());
        }
        decorations.retain(|_, decoration| *decoration != Decoration::default());
    }

    /// Puts the note headers right that a rebind left behind (the canvas is what counts).
    fn reconcile(&mut self, cx: &mut Context<Self>) {
        let Some(diagram) = self.diagram.clone() else {
            return;
        };
        let (dir, slug) = (self.task_dir.clone(), self.row.slug.clone());
        cx.background_spawn(async move {
            for key in reconcile_notes(&dir, &slug, &diagram) {
                log::info!("rewrote the header of {key} from its diagram");
            }
        })
        .detach();
    }

    /// The text `diagram: list stale` shows.
    pub fn stale_report(&self) -> String {
        match self.diagram.as_deref() {
            Some(diagram) => stale_report(diagram, &self.stale.live),
            None => stale_report(&Diagram::default(), &LiveBindings::default()),
        }
    }

    /// `b`: gives the selected box the lines its moved binding proposes.
    pub fn rebind_selected(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let Some(id) = self.selected.clone() else {
            return self.rebind_failed("select a box first".to_string(), cx);
        };
        match self.stale.live.get(&id) {
            Some(LiveBinding {
                bound: Bound::Code { path },
                resolution:
                    Resolution::Moved {
                        start_line,
                        end_line,
                    },
            }) => {
                let target = (id, path.clone(), *start_line, *end_line, true);
                self.rebind(vec![target], cx)
            }
            Some(LiveBinding {
                bound: Bound::Hunks { .. },
                ..
            }) => self.rebind_failed("hunks are never moved".to_string(), cx),
            Some(LiveBinding {
                resolution: Resolution::Stale { .. },
                ..
            }) => self.rebind_failed(
                format!("{id} is stale: select its code in an editor and rebind there"),
                cx,
            ),
            _ => self.rebind_failed(format!("{id} has not moved"), cx),
        }
    }

    /// `C-u b`: gives every moved box the lines it proposes, in one write of the canvas.
    pub fn rebind_all_moved(&mut self, cx: &mut Context<Self>) -> Task<()> {
        let targets: Vec<(String, String, u32, u32, bool)> = self
            .stale
            .live
            .iter()
            .filter_map(|(id, live)| match (&live.bound, &live.resolution) {
                (
                    Bound::Code { path },
                    Resolution::Moved {
                        start_line,
                        end_line,
                    },
                ) => Some((id.to_string(), path.clone(), *start_line, *end_line, true)),
                _ => None,
            })
            .collect();
        if targets.is_empty() {
            return self.rebind_failed("no box has moved".to_string(), cx);
        }
        self.rebind(targets, cx)
    }

    /// `b` with a code editor's selection: binds the selected box to the lines `start..=end` of
    /// `path` (relative to the code root).
    pub fn rebind_selected_to(
        &mut self,
        path: String,
        start: u32,
        end: u32,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let Some(id) = self.selected.clone() else {
            return self.rebind_failed("select a box first".to_string(), cx);
        };
        self.rebind(vec![(id, path, start, end, false)], cx)
    }

    fn rebind_failed(&mut self, message: String, cx: &mut Context<Self>) -> Task<()> {
        self.error = Some(format!("Could not rebind: {message}"));
        cx.notify();
        Task::ready(())
    }

    /// Binds each box `(id, path, start, end)` to its lines: the canvas in one write, then each
    /// box's note header.
    fn rebind(
        &mut self,
        targets: Vec<(String, String, u32, u32, bool)>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.stale.rebinding {
            return self.rebind_failed("a rebind is already running".to_string(), cx);
        }
        let Some(diagram) = self.diagram.clone() else {
            return self.rebind_failed(NO_DIAGRAM_MESSAGE.to_string(), cx);
        };
        let Some(root) = self.code_root(cx) else {
            return self.rebind_failed("the task has no code root".to_string(), cx);
        };
        let mut jobs = Vec::new();
        for (id, path, start, end, proposed) in targets {
            let Some(node) = diagram.nodes.iter().find(|node| node.id == id) else {
                return self.rebind_failed(format!("the diagram has no box {id}"), cx);
            };
            let code = node.bongos.as_ref().and_then(|meta| meta.code.clone());
            jobs.push((id, code, path, start, end, proposed));
        }
        self.stale.rebinding = true;
        self.error = None;
        let (task_dir, slug, store) = (
            self.task_dir.clone(),
            self.row.slug.clone(),
            self.store.clone(),
        );
        let edits = cx.background_spawn(async move {
            let mut edits = Vec::new();
            for (id, code, path, start, end, proposed) in jobs {
                let file = bound_file(&root, &path)
                    .ok_or_else(|| format!("{path} is not a path in the code root"))?;
                let text = std::fs::read_to_string(&file)
                    .map_err(|error| format!("could not read {path}: {error}"))?;
                // The file may have changed since the pass that proposed the lines.
                let still_moved = match (&code, proposed) {
                    (Some(code), true) => {
                        resolve_read(code, Ok(&text))
                            == Resolution::Moved {
                                start_line: start,
                                end_line: end,
                            }
                    }
                    _ => true,
                };
                if !still_moved {
                    return Err(format!("the code of {id} moved again, try again"));
                }
                let new = rebound(code.as_ref(), &path, start, end, &text)
                    .ok_or_else(|| format!("lines {start}-{end} are not in {path}"))?;
                edits.push(DiagramEdit::Rebind {
                    id,
                    code: Some(new),
                });
            }
            Ok::<_, String>(edits)
        });
        cx.spawn(async move |this, cx| {
            let result: Result<Vec<String>, String> = async {
                let edits = edits.await?;
                let rebound: Vec<String> = edits
                    .iter()
                    .filter_map(|edit| match edit {
                        DiagramEdit::Rebind { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                // The canvas is the truth: it is written first, in one write.
                let write = store.update(cx, |store, cx| store.edit(&task_dir, &slug, edits, cx));
                let written = write.await.map_err(|error| error.to_string())?;
                let notes = cx.background_spawn(async move {
                    let mut failed = Vec::new();
                    for node in written
                        .nodes
                        .iter()
                        .filter(|node| rebound.contains(&node.id))
                    {
                        if let Some(code) = node.bongos.as_ref().and_then(|meta| meta.code.as_ref())
                            && let Err(key) = try_rewrite_box_note(&task_dir, &slug, node, code)
                        {
                            failed.push(key);
                        }
                    }
                    failed
                });
                Ok(notes.await)
            }
            .await;
            this.update(cx, |this, cx| {
                this.stale.rebinding = false;
                match result {
                    Err(message) => this.rebind_failed(message, cx).detach(),
                    Ok(failed) if !failed.is_empty() => {
                        this.error = Some(format!(
                            "Rebound, but the header of {} could not be updated; it is fixed the next time the diagram opens",
                            failed.join(", ")
                        ));
                        cx.notify();
                    }
                    Ok(_) => {}
                }
                this.recheck(cx);
            })
            .ok();
        })
    }
}

/// How long after a change of a bound file it is resolved again.
fn debounce(cx: &App) -> Duration {
    Duration::from_millis(u64::from(
        DiagramSettings::get_global(cx).rebind_debounce_ms,
    ))
}

/// The diagram tab the stale actions work on: the one in view, else one showing the active diagram.
fn target_view(workspace: &Workspace, cx: &App) -> Option<Entity<DiagramView>> {
    if let Some(view) = workspace.active_item_as::<DiagramView>(cx) {
        return Some(view);
    }
    let active = DiagramStore::global(cx)?.read(cx).active()?.clone();
    let row = ViewRow::new(active.task_id, active.slug);
    workspace
        .items_of_type::<DiagramView>(cx)
        .find(|view| view.read(cx).row() == row)
}

/// The lines selected in `editor`, as a path relative to `root` and 1-based first and last lines.
fn editor_lines(editor: &Entity<Editor>, root: &Path, cx: &mut App) -> Option<(String, u32, u32)> {
    editor.update(cx, |editor, cx| {
        let absolute = editor.target_file_abs_path(cx)?;
        // The editor names the file by its real path; the root may be named through a link.
        let relative = match absolute.strip_prefix(root) {
            Ok(relative) => relative.to_path_buf(),
            Err(_) => absolute
                .strip_prefix(std::fs::canonicalize(root).ok()?)
                .ok()?
                .to_path_buf(),
        };
        let names: Option<Vec<&str>> = relative
            .components()
            .map(|component| component.as_os_str().to_str())
            .collect();
        let path = names?.join("/");
        let selection = editor
            .selections
            .newest::<text::Point>(&editor.display_snapshot(cx));
        let (start, end) = (selection.start, selection.end);
        let last = if end.column == 0 && end.row > start.row {
            end.row
        } else {
            end.row + 1
        };
        Some((path, start.row + 1, last))
    })
}

/// `diagram: list stale`: the moved and stale boxes of the diagram, in a toast.
pub(crate) fn list_stale(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    let Some(view) = target_view(workspace, cx) else {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return;
    };
    let report = view.read(cx).stale_report();
    show_toast(workspace, report, cx);
}

/// `diagram: rebind` (`all` for `C-u` and `diagram: rebind all moved`): with a code editor in
/// view, binds the diagram's selected box to the editor's selected lines; else accepts the
/// selected box's proposal, or with `all` every moved box's.
pub(crate) fn rebind(
    workspace: &mut Workspace,
    all: bool,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(view) = target_view(workspace, cx) else {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return;
    };
    if all {
        view.update(cx, |view, cx| view.rebind_all_moved(cx).detach());
        return;
    }
    if let Some(editor) = workspace.active_item_as::<Editor>(cx) {
        let root = view.update(cx, |view, cx| view.code_root(cx));
        let lines = root.and_then(|root| editor_lines(&editor, &root, cx));
        let Some((path, start, end)) = lines else {
            show_toast(
                workspace,
                "Could not rebind: the file is not in the task's code".to_string(),
                cx,
            );
            return;
        };
        view.update(cx, |view, cx| {
            view.rebind_selected_to(path, start, end, cx).detach()
        });
        return;
    }
    view.update(cx, |view, cx| view.rebind_selected(cx).detach());
}

#[cfg(test)]
#[path = "stale_tests.rs"]
mod tests;
