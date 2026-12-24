//! Which lane kinds this engine runs: its runner label and the one kind a hosted engine is
//! limited to.
//!
//! A hosted lane kind (`runner = "<label>"` in the lane table) runs on the engine that carries
//! that runner label, never on a developer's machine. The label comes from the environment
//! variable [`RUNNER_LABEL_ENV`], read at the edge (see [`EngineScope::from_env`]); the one kind
//! comes from `lanes start --only-kind <kind>`. Both are kept engine-wide when the lanes start, so
//! callers that get no start request (the pools hooks, the read modes) read the same answer.

use bongos_lanes_model::table::LaneTable;
use gpui::{App, Global};

/// The environment variable that carries the engine's runner label.
pub const RUNNER_LABEL_ENV: &str = "BONGOS_RUNNER_LABEL";

/// What a lane of `kind` records as `runs_on` when claims go to the engine `engine`: the runner
/// label of a hosted kind, otherwise the engine id.
pub fn runs_on_label(table: &LaneTable, kind: &str, engine: &str) -> String {
    table
        .kinds
        .iter()
        .find(|declared| declared.name == kind)
        .and_then(|declared| declared.runner.as_ref())
        .map_or_else(|| engine.to_string(), |label| label.value.clone())
}

/// The runner label of this engine and the kind it is limited to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineScope {
    /// The engine's runner label; `None` on a machine that is not a hosted runner.
    pub runner: Option<String>,
    /// With a kind, that kind runs one lane (`<kind>-1`) and every other kind none.
    pub only_kind: Option<String>,
}

impl Global for EngineScope {}

impl EngineScope {
    /// The scope with the runner label of the environment and no `only_kind`.
    pub fn from_env() -> Self {
        Self {
            runner: std::env::var(RUNNER_LABEL_ENV)
                .ok()
                .filter(|label| !label.is_empty()),
            only_kind: None,
        }
    }

    /// The engine-wide scope: the one set when the lanes started, else the environment's.
    pub fn current(cx: &App) -> Self {
        cx.try_global::<Self>()
            .cloned()
            .unwrap_or_else(Self::from_env)
    }

    /// Keeps `self` as the engine-wide scope.
    pub fn set(self, cx: &mut App) {
        cx.set_global(self);
    }

    /// Whether this engine's runner label is the one of a hosted kind of `table`.
    pub fn runs_a_hosted_kind_of(&self, table: &LaneTable) -> bool {
        let Some(runner) = &self.runner else {
            return false;
        };
        table.kinds.iter().any(|kind| {
            kind.runner
                .as_ref()
                .is_some_and(|label| &label.value == runner)
        })
    }

    /// The lane count of `kind` here, or `None` when the table's or profile's count applies: with
    /// `only_kind` that kind is 1 and every other 0; a hosted kind is 1 on the engine that has
    /// its runner label and 0 on any other.
    pub fn count_of(&self, kind: &bongos_lanes_model::LaneKind) -> Option<u32> {
        if let Some(only) = &self.only_kind {
            return Some(u32::from(&kind.name == only));
        }
        let label = kind.runner.as_ref()?;
        Some(u32::from(
            self.runner.as_deref() == Some(label.value.as_str()),
        ))
    }
}
