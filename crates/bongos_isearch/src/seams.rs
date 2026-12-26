//! Where isearch hands off to other features.

use std::ops::Range;
use std::rc::Rc;

use bongos_emacs::mark::push_mark;
use bongos_isearch_model::{CaseMode, Direction};
use editor::{Editor, EditorSettings};
use gpui::{App, Entity, Global, WeakEntity, Window};
use multi_buffer::Anchor;
use settings::{SearchStyle, Settings as _};

/// Pushes the search's origin onto the buffer's mark ring, so popping the mark returns there.
/// Every exit but an abort calls it before it sets the final selection: the push is skipped
/// while mark mode is on, and the session keeps mark mode off.
pub fn push_origin(editor: &Entity<Editor>, origin: Anchor, window: &mut Window, cx: &mut App) {
    push_mark(editor, Some(origin), false, window, cx);
}

/// Where the text of a yank into the search string comes from: the top of the kill ring once a
/// feature installs it, the system clipboard until then.
pub type KillSource = Rc<dyn Fn(&App) -> Option<String>>;

struct InstalledKillSource(KillSource);

impl Global for InstalledKillSource {}

/// Replaces the kill source `C-y` reads in a search.
pub fn set_kill_source(source: KillSource, cx: &mut App) {
    cx.set_global(InstalledKillSource(source));
}

/// The text `C-y` yanks, if any.
pub fn kill_text(cx: &App) -> Option<String> {
    match cx.try_global::<InstalledKillSource>() {
        Some(InstalledKillSource(source)) => source(cx),
        None => cx.read_from_clipboard().and_then(|item| item.text()),
    }
}

struct CarriedQuery(Option<String>);

impl Global for CarriedQuery {}

/// Keeps the query of a search the style switch just closed for the next search, whichever face
/// opens it. An empty query is not kept.
pub fn carry_query(query: String, cx: &mut App) {
    cx.set_global(CarriedQuery((!query.is_empty()).then_some(query)));
}

/// Takes the carried query: the next search uses it once, and later ones find none.
pub fn take_carried_query(cx: &mut App) -> Option<String> {
    cx.try_global::<CarriedQuery>()
        .is_some()
        .then(|| cx.global_mut::<CarriedQuery>().0.take())
        .flatten()
}

/// What a query replace starts from: the editor, where the replacement starts (the start of the
/// match the search ended on), and the search's string and settings.
#[derive(Clone, Debug)]
pub struct QueryReplaceSeed {
    pub editor: WeakEntity<Editor>,
    pub start: Anchor,
    pub from: String,
    pub regexp: bool,
    pub symbol: bool,
    /// `None` is smart case.
    pub case_sensitive: Option<bool>,
    pub lax: bool,
}

/// Starts a query replace from a search. Feature 11 registers it.
pub type QueryReplaceStarter = Rc<dyn Fn(QueryReplaceSeed, &mut Window, &mut App)>;

struct InstalledStarter(QueryReplaceStarter);

impl Global for InstalledStarter {}

/// Registers what `isearch::QueryReplace` and `isearch::QueryReplaceRegexp` hand the search to.
pub fn set_query_replace_starter(starter: QueryReplaceStarter, cx: &mut App) {
    cx.set_global(InstalledStarter(starter));
}

/// The registered query replace starter, if any.
pub(crate) fn query_replace_starter(cx: &App) -> Option<QueryReplaceStarter> {
    cx.try_global::<InstalledStarter>()
        .map(|InstalledStarter(starter)| starter.clone())
}

/// Which face a search or a query replace opens with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Face {
    /// The bare search in the minibuffer strip.
    Emacs,
    /// The search bar with buttons.
    Interactive,
}

/// What a search or a query replace asks the interactive face for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRequest {
    pub direction: Direction,
    pub regexp: bool,
    pub case: CaseMode,
    /// Set by a query replace: the replace row opens too.
    pub replace: Option<ReplaceRequest>,
}

/// The query replace part of a [`SearchRequest`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReplaceRequest {
    /// The FROM string the command starts from.
    pub from: Option<String>,
    /// The region spanning lines, which bounds the replace.
    pub scope: Option<Range<Anchor>>,
}

/// Opens the interactive face on `editor` for a request.
pub type InteractiveFace = Rc<dyn Fn(&Entity<Editor>, SearchRequest, &mut Window, &mut App)>;

struct InstalledFace(InteractiveFace);

impl Global for InstalledFace {}

/// Installs the interactive face; it is used only while `search.style` is `interactive`.
pub fn set_interactive_face(face: InteractiveFace, cx: &mut App) {
    cx.set_global(InstalledFace(face));
}

/// The face a search opens with: interactive only when the setting says so and a face is
/// installed.
pub fn face(cx: &App) -> Face {
    if cx.has_global::<InstalledFace>()
        && EditorSettings::get_global(cx).search.style == SearchStyle::Interactive
    {
        Face::Interactive
    } else {
        Face::Emacs
    }
}

/// Hands `request` to the installed interactive face. Returns whether it did.
pub fn hand_over(
    editor: &Entity<Editor>,
    request: SearchRequest,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    if face(cx) != Face::Interactive {
        return false;
    }
    let installed = cx.global::<InstalledFace>().0.clone();
    installed(editor, request, window, cx);
    true
}
