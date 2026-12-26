//! Who wrote a change: a person, an agent, a workflow, the healer, or nobody named.
//!
//! A person author is only ever built in the process where the person acted, from a
//! [`PersonAtKeyboard`]. Serialization never yields one: a person author is written as
//! `kind = "person"` and read back as [`AuthorKind::PersonClaimed`], which is never trusted as a
//! person.

use std::cell::Cell;
use std::marker::PhantomData;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::TaskId;

/// The kind of an [`Author`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthorKind {
    /// A person at the keyboard of this process.
    Person,
    Agent,
    Workflow,
    Healer,
    /// A write nobody said the author of.
    Unattributed,
    /// A person author read back from storage or another process: a claim, never trusted as a
    /// person.
    PersonClaimed,
}

/// Who wrote a change. The kind is private so a person author can only be built where a person
/// acted; read it with [`Author::kind`].
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Author {
    kind: AuthorKind,
    pub name: String,
    pub run: Option<String>,
    pub step: Option<String>,
    pub chat: Option<String>,
    /// The task and number of the proposal the change applies.
    pub proposal: Option<(TaskId, u32)>,
}

impl Author {
    fn new(kind: AuthorKind, name: impl Into<String>) -> Self {
        Self {
            kind,
            name: name.into(),
            run: None,
            step: None,
            chat: None,
            proposal: None,
        }
    }

    /// A person author. Only this crate builds one, from a [`PersonAtKeyboard`].
    pub(crate) fn person(name: impl Into<String>) -> Self {
        Self::new(AuthorKind::Person, name)
    }

    pub fn agent(name: impl Into<String>) -> Self {
        Self::new(AuthorKind::Agent, name)
    }

    pub fn workflow(name: impl Into<String>) -> Self {
        Self::new(AuthorKind::Workflow, name)
    }

    pub fn healer(name: impl Into<String>) -> Self {
        Self::new(AuthorKind::Healer, name)
    }

    /// A write nobody named the author of; `by` says what made it.
    pub fn unattributed(by: impl Into<String>) -> Self {
        Self::new(AuthorKind::Unattributed, by)
    }

    /// The same author acting in the chat `chat`.
    pub fn with_chat(mut self, chat: impl Into<String>) -> Self {
        self.chat = Some(chat.into());
        self
    }

    pub fn kind(&self) -> AuthorKind {
        self.kind
    }
}

/// The kind as written: a person and a claimed person are both `person`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum WireKind {
    Person,
    Agent,
    Workflow,
    Healer,
    Unattributed,
}

#[derive(Serialize, Deserialize)]
struct WireAuthor {
    kind: WireKind,
    #[serde(default)]
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    step: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    chat: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proposal: Option<(TaskId, u32)>,
}

impl Serialize for Author {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let kind = match self.kind {
            AuthorKind::Person | AuthorKind::PersonClaimed => WireKind::Person,
            AuthorKind::Agent => WireKind::Agent,
            AuthorKind::Workflow => WireKind::Workflow,
            AuthorKind::Healer => WireKind::Healer,
            AuthorKind::Unattributed => WireKind::Unattributed,
        };
        WireAuthor {
            kind,
            name: self.name.clone(),
            run: self.run.clone(),
            step: self.step.clone(),
            chat: self.chat.clone(),
            proposal: self.proposal.clone(),
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Author {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WireAuthor::deserialize(deserializer)?;
        let kind = match wire.kind {
            // Never `Person`: a person read back is only a claim.
            WireKind::Person => AuthorKind::PersonClaimed,
            WireKind::Agent => AuthorKind::Agent,
            WireKind::Workflow => AuthorKind::Workflow,
            WireKind::Healer => AuthorKind::Healer,
            WireKind::Unattributed => AuthorKind::Unattributed,
        };
        Ok(Self {
            kind,
            name: wire.name,
            run: wire.run,
            step: wire.step,
            chat: wire.chat,
            proposal: wire.proposal,
        })
    }
}

thread_local! {
    static AGENT_INPUT_DEPTH: Cell<usize> = const { Cell::new(0) };
}

/// Input an attached agent drives into the app (typed keys, dispatched actions). While a guard
/// from [`AgentInput::scope`] is alive on a thread, every [`PersonAtKeyboard`] built on that
/// thread is refused, so an agent's keystrokes never count as a person's.
pub struct AgentInput;

impl AgentInput {
    /// Marks this thread as running agent input until the guard drops. Scopes nest.
    pub fn scope() -> AgentInputGuard {
        AGENT_INPUT_DEPTH.with(|depth| depth.set(depth.get() + 1));
        AgentInputGuard {
            _not_send: PhantomData,
        }
    }

    /// Whether agent input is running on this thread. Another thread's scope does not count.
    pub fn active() -> bool {
        AGENT_INPUT_DEPTH.with(|depth| depth.get() > 0)
    }

    /// Marks `window` agent-driven: from now until the platform delivers the person's next key
    /// or mouse press to it, every [`PersonAtKeyboard::from_action`] in that window is refused,
    /// whenever it runs. This covers effects that escape [`AgentInput::scope`] by running later
    /// in a spawned task (a picker confirming once its matching ends). Records the window's
    /// [`gpui::Window::platform_input_count`], which only the platform raises, and drops the
    /// marks of closed windows.
    ///
    /// The count is raised only for platform key-down and mouse-down events. Text an input
    /// method commits (Wayland's text-input-v3, for one) reaches the window through its input
    /// handler instead, so a person typing only through an input method leaves the mark set.
    /// That is accepted: a mark that stays set only refuses person proof (the person's next
    /// key or mouse press ends it), it never grants any.
    #[cfg(feature = "gpui")]
    pub fn mark(window: &gpui::Window, cx: &mut gpui::App) {
        let open: std::collections::HashSet<gpui::WindowId> = cx
            .windows()
            .iter()
            .map(|handle| handle.window_id())
            .collect();
        let marks = cx.default_global::<AgentDrivenWindows>();
        marks.0.retain(|id, _| open.contains(id));
        marks.0.insert(
            window.window_handle().window_id(),
            window.platform_input_count(),
        );
    }

    /// Whether `window` is still agent-driven: marked, and no key or mouse press came from the
    /// platform since.
    #[cfg(feature = "gpui")]
    pub fn drives(window: &gpui::Window, cx: &gpui::App) -> bool {
        cx.try_global::<AgentDrivenWindows>()
            .and_then(|marks| marks.0.get(&window.window_handle().window_id()))
            .is_some_and(|count| *count == window.platform_input_count())
    }
}

/// The windows agent input marked, each with its platform input count when it was marked (see
/// [`AgentInput::mark`]). A window is agent-driven while its count has not moved.
#[cfg(feature = "gpui")]
#[derive(Default)]
pub struct AgentDrivenWindows(std::collections::HashMap<gpui::WindowId, u64>);

#[cfg(feature = "gpui")]
impl gpui::Global for AgentDrivenWindows {}

#[cfg(feature = "gpui")]
impl AgentDrivenWindows {
    /// Whether `window` has a mark, current or not.
    pub fn contains(&self, window: gpui::WindowId) -> bool {
        self.0.contains_key(&window)
    }
}

/// Ends one [`AgentInput::scope`] when dropped, also when a panic unwinds through it. It is not
/// `Send`, so it ends the scope on the thread that began it.
#[must_use = "agent input ends as soon as the guard drops"]
pub struct AgentInputGuard {
    _not_send: PhantomData<*const ()>,
}

impl Drop for AgentInputGuard {
    fn drop(&mut self) {
        AGENT_INPUT_DEPTH.with(|depth| depth.set(depth.get().saturating_sub(1)));
    }
}

/// Proof that a person acted in this process, through a UI action of a window. It cannot be
/// copied, cloned, defaulted or serialized, so it never leaves the process or outlives its use.
///
/// A marker built while agent input runs on its thread is refused: it proves no person, and
/// [`crate::commands::Context::at_keyboard`] authors such a context as the agent.
#[derive(Debug)]
pub struct PersonAtKeyboard {
    refused: bool,
}

impl PersonAtKeyboard {
    /// The constructor every real marker goes through; tests call it to stand for `from_action`,
    /// which needs a window.
    #[cfg_attr(
        not(any(test, feature = "gpui", feature = "person-proof")),
        allow(dead_code)
    )]
    pub(crate) fn on_this_thread() -> Self {
        Self {
            refused: AgentInput::active(),
        }
    }

    /// Called by UI action handlers, which have a window to pass. Refused while agent input runs
    /// on this thread or while `window` is agent-driven (see [`AgentInput::mark`]).
    #[cfg(feature = "gpui")]
    pub fn from_action(window: &gpui::Window, cx: &gpui::App) -> Self {
        let marker = Self::on_this_thread();
        Self {
            refused: marker.refused || AgentInput::drives(window, cx),
        }
    }

    /// Called by headless commands, which have a person's verified proof instead of a window.
    /// The proof is consumed, so one proof makes one person.
    #[cfg(feature = "person-proof")]
    pub fn from_proof(_proof: bongos_approvals_model::VerifiedPersonProof) -> Self {
        Self::on_this_thread()
    }

    /// A marker for tests, which have no window.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test() -> Self {
        Self { refused: false }
    }

    /// A refused marker for tests, as built while agent input runs.
    #[cfg(any(test, feature = "test-support"))]
    pub fn for_test_refused() -> Self {
        Self { refused: true }
    }

    /// Whether the marker was built while agent input ran on its thread, so it proves no person.
    pub fn is_refused(&self) -> bool {
        self.refused
    }
}
