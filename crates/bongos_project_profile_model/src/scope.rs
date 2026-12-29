//! The scope of a profile variable, as a type: which lanes (and timers) a `[[variable]]` reaches.
//!
//! [`VariableScope`] reads the text of the `scope` key: `all`, `kind:<kind>`, `lane:<name or
//! pattern>` or `timer:<name>`. The parse is a prefix test, as every matcher of a scope has
//! always been, so the rest after the colon may be empty ([`VariableScope::is_complete`] says
//! when it is). [`VariableScope::reaches`] answers for a lane kind or for one lane.

use std::fmt;
use std::str::FromStr;

use bongos_lanes_model::LaneId;

/// The text a lane pattern holds for the lane's index.
const LANE_INDEX: &str = "{lane_index}";

/// The scope of a variable.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum VariableScope {
    /// Every lane and timer.
    All,
    /// Every lane of a kind (`kind:<kind>`).
    Kind(String),
    /// A lane by name, or by a pattern with `{lane_index}` (`lane:<name>`).
    Lane(LanePattern),
    /// A timer, by name (`timer:<name>`). No lane or kind is reached by it.
    Timer(String),
}

/// A lane name (`implement-2`) or a pattern naming the lanes of a kind (`implement-{lane_index}`).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LanePattern(String);

/// What a scope is asked to reach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target<'a> {
    /// Every lane of a kind.
    Kind(&'a str),
    /// One lane.
    Lane(&'a LaneId),
}

/// A scope text that is none of the four forms.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScopeError {
    text: String,
}

impl ScopeError {
    /// The text that is no scope.
    pub fn text(&self) -> &str {
        &self.text
    }
}

impl fmt::Display for ScopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "scope {:?} is not all, kind:<kind>, lane:<lane> or timer:<name>",
            self.text
        )
    }
}

impl std::error::Error for ScopeError {}

impl FromStr for VariableScope {
    type Err = ScopeError;

    fn from_str(text: &str) -> Result<Self, ScopeError> {
        if text == "all" {
            return Ok(VariableScope::All);
        }
        if let Some(kind) = text.strip_prefix("kind:") {
            return Ok(VariableScope::Kind(kind.to_string()));
        }
        if let Some(lane) = text.strip_prefix("lane:") {
            return Ok(VariableScope::Lane(LanePattern::new(lane)));
        }
        if let Some(timer) = text.strip_prefix("timer:") {
            return Ok(VariableScope::Timer(timer.to_string()));
        }
        Err(ScopeError {
            text: text.to_string(),
        })
    }
}

impl fmt::Display for VariableScope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VariableScope::All => f.write_str("all"),
            VariableScope::Kind(kind) => write!(f, "kind:{kind}"),
            VariableScope::Lane(pattern) => write!(f, "lane:{pattern}"),
            VariableScope::Timer(name) => write!(f, "timer:{name}"),
        }
    }
}

impl VariableScope {
    /// Whether the scope names what it scopes to: false for `kind:`, `lane:` and `timer:` with
    /// nothing after the colon.
    pub fn is_complete(&self) -> bool {
        match self {
            VariableScope::All => true,
            VariableScope::Kind(rest) | VariableScope::Timer(rest) => !rest.is_empty(),
            VariableScope::Lane(pattern) => !pattern.as_str().is_empty(),
        }
    }

    /// Whether a variable of this scope reaches `target`. A timer scope reaches no lane or kind.
    pub fn reaches(&self, target: Target<'_>) -> bool {
        match (self, target) {
            (VariableScope::All, _) => true,
            (VariableScope::Kind(kind), Target::Kind(target)) => kind == target,
            (VariableScope::Kind(kind), Target::Lane(lane)) => *kind == lane.kind,
            (VariableScope::Lane(pattern), Target::Kind(target)) => pattern.kind() == target,
            (VariableScope::Lane(pattern), Target::Lane(lane)) => pattern.matches(lane),
            (VariableScope::Timer(_), _) => false,
        }
    }
}

impl LanePattern {
    pub fn new(text: impl Into<String>) -> Self {
        Self(text.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The kind the pattern belongs to: the text before a trailing `-<digits>` or
    /// `-{lane_index}`, else the whole text.
    pub fn kind(&self) -> &str {
        match self.0.rsplit_once('-') {
            Some((kind, index))
                if index == LANE_INDEX
                    || (!index.is_empty() && index.bytes().all(|b| b.is_ascii_digit())) =>
            {
                kind
            }
            _ => &self.0,
        }
    }

    /// Whether the pattern names `lane`: the lane's name (`<kind>-<index>`, indexes from 1, no
    /// leading zero), or the pattern with `{lane_index}` replaced by the lane's index.
    pub fn matches(&self, lane: &LaneId) -> bool {
        let name = lane.to_string();
        self.0 == name || self.0.replace(LANE_INDEX, &lane.index.to_string()) == name
    }
}

impl fmt::Display for LanePattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}
