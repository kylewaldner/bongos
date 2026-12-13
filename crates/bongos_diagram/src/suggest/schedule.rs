//! When a diagram tab asks the [`Suggester`](super::Suggester) for suggestions, and what it does
//! with the reply.
//!
//! A turn starts once the selection has stayed the same for `diagram.suggestions.idle_ms` (a timer
//! on the executor), and at once after a commit of a freeform canvas (a title committed, an arrow
//! drawn), so the next suggestion is ready by the time it is wanted. Any edit, a change of the
//! selection, Esc and typing hide the ghosts and cancel the tab's turn, waiting or in flight: the
//! turn is a task kept in the tab ([`State`]), so dropping it (or closing the tab) cancels it, and
//! a tab only ever has its newest turn.
//!
//! A turn renders the outline of the diagram with the notes it may send: the human-only notes (or
//! all of them, when whether they are human-only cannot be told) are left out before any note file
//! is read, and the files are read on the background executor. A human-only diagram, or one whose
//! visibility cannot be told, makes no call at all. The hash of the outline and the selected box
//! key a per-tab cache of the last [`CACHE_CAPACITY`](bongos_suggest_model::cache::CACHE_CAPACITY)
//! replies, so coming back to a selection shows its suggestions again with no call. A reply shows
//! as ghosts only while the outline and the selection are still the ones it was asked for.
//!
//! On a review diagram the code candidates already on the canvas (bound to a box, or the title of
//! one) are dropped before anything is asked; when exactly one is left, its box is proposed at
//! once with no model call.
//!
//! The call cap and the spend belong to the suggester (one count for the app, which it writes to
//! the status); a diagram counts nothing. Each diagram (by its canvas path) has an
//! [`AcceptanceTracker`]: `silence_after` suggestions shown with fewer than `silence_min_accepted`
//! accepted pause that diagram alone. A tab tells the suggester when it opens and when it closes,
//! so the suggester can start early and stop once no diagram is open. `diagram: toggle suggestions` turns a diagram's suggestions off, or on again,
//! which also ends a pause. Off and paused are kept in the key-value store, one key per canvas
//! path; a missing key (or a write that was lost) means on.
//!
//! With no suggester registered nothing is asked; a failed turn (an error, or a reply with no
//! proposal that fits) shows no ghost and says why once in the suggestion status. Without a
//! candidate source the prompt carries the outline and the project context only.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram_model::outline::{OutlineNote, render};
use bongos_diagram_model::{CodeBinding, Diagram};
use bongos_suggest_model::accept::AcceptanceTracker;
use bongos_suggest_model::cache::{CacheKey, SuggestCache, hash_outline};
use bongos_suggest_model::prompt::{PromptInput, build_request, is_review};
use bongos_suggest_model::types::{
    CandidateOrigin, Candidates, ProjectContext, Proposal, SuggestReply,
};
use bongos_suggest_model::validate::{remove_on_canvas, single_candidate, validate};
use bongos_work_model::Visibility;
use db::kvp::KeyValueStore;
use gpui::{App, AppContext as _, AsyncApp, Context, Global, Task, WeakEntity};
use settings::Settings as _;
use util::ResultExt as _;

use super::{GlobalCandidateSource, GlobalContextSource, GlobalSuggester, update_suggest_status};
use crate::DiagramSettings;
use crate::freeform::outline_file::{hidden_notes, outline_notes};
use crate::notes::DiagramNotes;
use crate::store::artifacts::diagram_visibility;
use crate::store::disk::{canvas_key, canvas_path};
use crate::view::DiagramView;

/// The key-value namespace of the per-diagram switch.
pub const KVP_NAMESPACE: &str = "diagram_suggestions";
/// The stored value of a diagram whose suggestions are off.
pub const OFF: &str = "off";
/// The stored value of a diagram whose suggestions paused for not being accepted.
pub const PAUSED: &str = "paused";
/// How the status note of a failed turn starts.
pub const FAILED_NOTE: &str = "Diagram suggestion failed";

/// What each diagram tab keeps for its suggestions.
#[derive(Default)]
pub struct State {
    /// The turn waiting for the idle time or in flight; dropping it cancels it.
    turn: Option<Task<()>>,
    /// Whether the turn's request was sent and has not come back.
    in_flight: bool,
    /// The last replies, by outline hash and selection.
    cache: SuggestCache,
    /// Tells the suggester the tab closed when it is dropped.
    _open: Option<OpenTab>,
}

impl State {
    /// The state of a tab that opens now; the suggester is told, when suggestions are on.
    pub fn opened(cx: &mut App) -> Self {
        let suggester = enabled(cx)
            .then(|| cx.try_global::<GlobalSuggester>().map(|s| s.0.clone()))
            .flatten();
        let open = suggester.map(|suggester| {
            suggester.diagram_opened(cx);
            OpenTab(suggester)
        });
        Self {
            _open: open,
            ..Self::default()
        }
    }
}

/// A tab the suggester was told opened; dropping it tells the suggester it closed.
struct OpenTab(Arc<dyn super::Suggester>);

impl Drop for OpenTab {
    fn drop(&mut self) {
        self.0.diagram_closed();
    }
}

/// What one diagram keeps, by canvas path, while the app runs.
#[derive(Default)]
struct DiagramState {
    off: bool,
    paused: bool,
    tracker: AcceptanceTracker,
}

#[derive(Default)]
struct Diagrams(HashMap<String, DiagramState>);

impl Global for Diagrams {}

/// The key of a tab's diagram: the path of its canvas.
pub fn diagram_key(view: &DiagramView) -> String {
    canvas_path(view.task_dir(), &view.row().slug)
        .to_string_lossy()
        .into_owned()
}

fn read_saved(key: &str, cx: &App) -> Option<String> {
    KeyValueStore::global(cx)
        .scoped(KVP_NAMESPACE)
        .read(key)
        .log_err()
        .flatten()
}

/// Writes the one key of the diagram `key`: `value`, or no key for on.
fn persist(key: String, value: Option<&'static str>, cx: &App) {
    let db = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        let store = db.scoped(KVP_NAMESPACE);
        match value {
            Some(value) => store.write(key, value.to_string()).await,
            None => store.delete(key).await,
        }
    });
}

/// The state of the diagram `key`, read from the key-value store the first time.
fn diagram_state<'a>(key: &str, cx: &'a mut App) -> &'a mut DiagramState {
    let known = cx
        .try_global::<Diagrams>()
        .is_some_and(|diagrams| diagrams.0.contains_key(key));
    let fresh = (!known).then(|| {
        let saved = read_saved(key, cx);
        let settings = &DiagramSettings::get_global(cx).suggestions;
        DiagramState {
            off: saved.as_deref() == Some(OFF),
            paused: saved.as_deref() == Some(PAUSED),
            tracker: AcceptanceTracker::new(settings.silence_after, settings.silence_min_accepted),
        }
    });
    cx.default_global::<Diagrams>()
        .0
        .entry(key.to_string())
        .or_insert_with(|| fresh.unwrap_or_default())
}

/// Copies the pause of the diagram `key` into the status. The calls, cap and spend are the
/// suggester's and are left as it wrote them.
fn fill_status(key: &str, cx: &mut App) {
    let paused = diagram_state(key, cx).paused;
    update_suggest_status(cx, |status| status.paused = paused);
}

/// Whether suggestions are on for the diagram of `view` (not off; a pause does not count).
pub fn is_on(view: &DiagramView, cx: &mut App) -> bool {
    !diagram_state(&diagram_key(view), cx).off
}

/// Whether the suggestions of the diagram of `view` paused for not being accepted.
pub fn is_paused(view: &DiagramView, cx: &mut App) -> bool {
    diagram_state(&diagram_key(view), cx).paused
}

/// Turns the suggestions of the diagram of `view` on (which also ends a pause) or off.
pub fn set_on(view: &mut DiagramView, on: bool, cx: &mut Context<DiagramView>) {
    let key = diagram_key(view);
    let state = diagram_state(&key, cx);
    if on {
        state.off = false;
        state.paused = false;
        state.tracker.reset();
        persist(key.clone(), None, cx);
    } else {
        state.off = true;
        persist(key.clone(), Some(OFF), cx);
        cancel(view, cx);
        view.clear_ghosts(cx);
    }
    fill_status(&key, cx);
}

/// Whether suggestions could run at all: the settings are on and a suggester is registered.
fn enabled(cx: &App) -> bool {
    let settings = DiagramSettings::get_global(cx);
    settings.enabled && settings.suggestions.enabled && cx.has_global::<GlobalSuggester>()
}

/// Cancels the turn of `view`, waiting or in flight.
pub fn cancel(view: &mut DiagramView, cx: &mut App) {
    view.suggest.turn = None;
    if std::mem::take(&mut view.suggest.in_flight) {
        update_suggest_status(cx, |status| status.fetching = false);
    }
}

/// The selection of `view` changed: the turn is cancelled, and with a box selected a new one
/// starts once the selection stays for the idle time.
pub fn selection_changed(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    cancel(view, cx);
    if view.selected().is_none() || !enabled(cx) {
        return;
    }
    let idle = Duration::from_millis(u64::from(
        DiagramSettings::get_global(cx).suggestions.idle_ms,
    ));
    start(view, Some(idle), cx);
}

/// A commit went through: asks at once, so the next suggestion is ready when it is wanted.
pub fn prefetch(view: &mut DiagramView, cx: &mut Context<DiagramView>) {
    cancel(view, cx);
    if enabled(cx) {
        start(view, None, cx);
    }
}

/// Counts an accept of the ghost shown in `view`.
pub fn accepted(view: &DiagramView, cx: &mut App) {
    if !view.ghosts().is_showing() || !cx.has_global::<Diagrams>() {
        return;
    }
    if let Some(state) = cx.global_mut::<Diagrams>().0.get_mut(&diagram_key(view)) {
        state.tracker.record_accepted();
    }
}

fn start(view: &mut DiagramView, delay: Option<Duration>, cx: &mut Context<DiagramView>) {
    view.suggest.turn = Some(cx.spawn(async move |this, cx| {
        if let Some(delay) = delay {
            cx.background_executor().timer(delay).await;
        }
        run(this, cx).await;
    }));
}

/// What a turn is made from, taken from the tab when it starts.
struct Turn {
    diagram: Arc<Diagram>,
    key: String,
    canvas_key: String,
    task_dir: PathBuf,
    notes: DiagramNotes,
    hidden: HashSet<String>,
    selection: Option<String>,
    binding: Option<CodeBinding>,
    model: Option<String>,
}

/// The turn of `view` now, or `None` when it must not ask: suggestions off or paused, no
/// suggester, no diagram, or a diagram that is (or may be) human-only.
fn prepare(view: &DiagramView, cx: &mut App) -> Option<Turn> {
    if !enabled(cx) {
        return None;
    }
    let diagram = view.diagram()?.clone();
    let key = diagram_key(view);
    let state = diagram_state(&key, cx);
    if state.off || state.paused {
        return None;
    }
    let row = view.row();
    let work = view.work_store(cx);
    // Whether the diagram is human-only must be known before anything of it is sent.
    let tree = work.as_ref().and_then(|work| work.read(cx).snapshot())?;
    let task = tree.task_by_id(&row.task_id)?;
    if diagram_visibility(task, &row.slug) == Visibility::HumanOnly {
        return None;
    }
    let notes = view.notes().clone();
    let hidden = hidden_notes(work.as_ref(), &row.task_id, &notes, cx);
    let selection = view.selected().map(str::to_string);
    let binding = selection.as_ref().and_then(|id| {
        diagram
            .nodes
            .iter()
            .find(|node| node.id == *id)
            .and_then(|node| node.bongos.as_ref()?.code.clone())
    });
    let model = Some(DiagramSettings::get_global(cx).suggestions.model.clone())
        .filter(|model| !model.is_empty());
    Some(Turn {
        diagram,
        key,
        canvas_key: canvas_key(&row.slug),
        task_dir: view.task_dir().clone(),
        notes,
        hidden,
        selection,
        binding,
        model,
    })
}

type Sources = (
    Option<Task<Option<Arc<ProjectContext>>>>,
    Option<Task<Candidates>>,
);

async fn run(this: WeakEntity<DiagramView>, cx: &mut AsyncApp) -> Option<()> {
    let turn = this.update(cx, |view, cx| prepare(view, cx)).ok()??;
    let notes = cx
        .background_spawn({
            let (task_dir, notes, hidden) = (
                turn.task_dir.clone(),
                turn.notes.clone(),
                turn.hidden.clone(),
            );
            async move { outline_notes(&task_dir, &notes, &hidden) }
        })
        .await;
    let key = CacheKey {
        outline_hash: hash_outline(&render(&turn.diagram, &turn.canvas_key, &notes)),
        selection: turn.selection.clone(),
    };
    let sources: Sources = this
        .update(cx, |view, cx| {
            if let Some(reply) = view.suggest.cache.get(&key).cloned() {
                show(view, &turn, &key, &notes, reply.proposals, cx);
                return None;
            }
            let project = view.project().clone();
            let context = cx
                .try_global::<GlobalContextSource>()
                .map(|source| source.0.clone())
                .map(|source| source.context(project.clone(), turn.task_dir.clone(), cx));
            let candidates = match (&turn.binding, is_review(&turn.diagram)) {
                (Some(binding), true) => cx
                    .try_global::<GlobalCandidateSource>()
                    .map(|source| source.0.clone())
                    .map(|source| source.candidates(project, binding.clone(), cx)),
                _ => None,
            };
            Some((context, candidates))
        })
        .ok()??;
    let (context, candidates) = sources;
    let context = match context {
        Some(context) => context.await,
        None => None,
    };
    let candidates = match candidates {
        Some(candidates) => Some(remove_on_canvas(candidates.await, &turn.diagram)),
        None => None,
    };
    if let (Some(candidates), Some(anchor)) = (&candidates, turn.selection.as_deref())
        && let Some(proposal) = single_candidate(candidates, anchor)
    {
        // One candidate left: its box is the suggestion, and no model is asked.
        return this
            .update(cx, |view, cx| {
                update_suggest_status(cx, |status| status.origin = Some(candidates.origin));
                let proposals = validate(vec![proposal], &turn.diagram, Some(candidates));
                view.suggest.cache.insert(
                    key.clone(),
                    SuggestReply {
                        proposals: proposals.clone(),
                    },
                );
                show(view, &turn, &key, &notes, proposals, cx);
            })
            .ok();
    }
    let mut request = build_request(
        &PromptInput {
            diagram: &turn.diagram,
            canvas_path: &turn.canvas_key,
            visibility: Visibility::Shared,
            notes: &notes,
            context: context.as_deref(),
            candidates: candidates.as_ref(),
            anchor: turn.selection.as_deref(),
        },
        turn.model.clone(),
    )?;
    let reply = this
        .update(cx, |view, cx| {
            let suggester = cx.try_global::<GlobalSuggester>()?.0.clone();
            request.view = Some(cx.entity_id().as_u64());
            let origin = match &candidates {
                Some(candidates) => Some(candidates.origin),
                None if is_review(&turn.diagram) => Some(CandidateOrigin::ModelOnly),
                None => None,
            };
            update_suggest_status(cx, |status| {
                status.fetching = true;
                status.origin = origin;
            });
            view.suggest.in_flight = true;
            Some(suggester.suggest(request, cx))
        })
        .ok()??;
    let reply = reply.await;
    this.update(cx, |view, cx| {
        view.suggest.in_flight = false;
        update_suggest_status(cx, |status| status.fetching = false);
        let reply = reply.and_then(|reply| {
            let offered = reply.proposals.len();
            let valid = validate(reply.proposals, &turn.diagram, candidates.as_ref());
            if valid.is_empty() && offered > 0 {
                anyhow::bail!("no proposal of the reply fits the diagram");
            }
            Ok(valid)
        });
        match reply {
            Ok(proposals) => {
                update_suggest_status(cx, |status| {
                    if status
                        .note
                        .as_deref()
                        .is_some_and(|note| note.starts_with(FAILED_NOTE))
                    {
                        status.note = None;
                    }
                });
                view.suggest.cache.insert(
                    key.clone(),
                    SuggestReply {
                        proposals: proposals.clone(),
                    },
                );
                show(view, &turn, &key, &notes, proposals, cx);
            }
            Err(error) => {
                log::info!("diagram suggestion failed: {error:#}");
                update_suggest_status(cx, |status| {
                    status.note = Some(format!("{FAILED_NOTE}: {error}"));
                });
            }
        }
    })
    .ok()
}

/// Shows `proposals` as ghosts when the diagram's outline and the selection are still the ones
/// they were asked for (`key`), and counts them shown.
fn show(
    view: &mut DiagramView,
    turn: &Turn,
    key: &CacheKey,
    notes: &[OutlineNote],
    proposals: Vec<Proposal>,
    cx: &mut Context<DiagramView>,
) {
    if proposals.is_empty() {
        return;
    }
    let Some(current) = view.diagram() else {
        return;
    };
    let now = hash_outline(&render(current, &turn.canvas_key, notes));
    if now != key.outline_hash || view.selected() != key.selection.as_deref() {
        return;
    }
    // Suggestions may have been turned off, or the diagram paused, while the turn ran.
    if !enabled(cx) {
        return;
    }
    let state = diagram_state(&turn.key, cx);
    if state.off || state.paused {
        return;
    }
    view.show_ghosts(proposals, 0, cx);
    let state = diagram_state(&turn.key, cx);
    state.tracker.record_shown();
    if state.tracker.is_paused() && !state.paused {
        state.paused = true;
        persist(turn.key.clone(), Some(PAUSED), cx);
    }
    fill_status(&turn.key, cx);
}

#[cfg(test)]
#[path = "schedule_tests.rs"]
mod tests;
