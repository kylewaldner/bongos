use std::fmt;

use serde_json::Value;
use settings_content::ui_meta::{ChoicesFrom, ValueKind};

/// One step of a setting path.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum PathSegment {
    /// An object key. A key that contains a dot is still one segment.
    Key(String),
    /// Any item of a list.
    Item,
    /// Any key of a map.
    AnyKey,
}

/// A path to a setting, as a list of segments.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SettingPath(pub Vec<PathSegment>);

impl SettingPath {
    pub fn keys(keys: &[&str]) -> SettingPath {
        SettingPath(
            keys.iter()
                .map(|key| PathSegment::Key((*key).to_string()))
                .collect(),
        )
    }

    pub fn push(&mut self, segment: PathSegment) {
        self.0.push(segment);
    }
}

/// Human text for messages. It is never parsed back.
impl fmt::Display for SettingPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, segment) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str(".")?;
            }
            match segment {
                PathSegment::Key(key) => f.write_str(key)?,
                PathSegment::Item => f.write_str("[]")?,
                PathSegment::AnyKey => f.write_str("*")?,
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

/// Where the keys of a map setting come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeySource {
    Free,
    Runtime(ChoicesFrom),
    Fixed(Vec<Choice>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Control {
    Switch,
    Number {
        integer: bool,
        min: Option<f64>,
        max: Option<f64>,
    },
    Dropdown(Vec<Choice>),
    MultiSelect(Vec<Choice>),
    Text {
        kind: Option<ValueKind>,
    },
    Path {
        folder: bool,
    },
    RuntimeDropdown(ChoicesFrom),
    List {
        item: Vec<RowSpec>,
    },
    Keyed {
        keys: KeySource,
        value: Vec<RowSpec>,
    },
    Variant(Vec<(Choice, Control)>),
    /// The fields of one object alternative of a [`Control::Variant`].
    Group(Vec<RowSpec>),
    Unsupported(String),
}

/// The default a row shows.
#[derive(Clone, Debug, PartialEq)]
pub enum DefaultShown {
    Value(Value),
    Follows(SettingPath),
    Missing,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RowSpec {
    pub path: SettingPath,
    pub section: String,
    pub label: String,
    pub description: String,
    pub control: Control,
    pub default: DefaultShown,
    pub meta: SettingMeta,
}

/// The `x-` keywords of one schema object.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SettingMeta {
    pub section: Option<String>,
    pub label: Option<String>,
    pub kind: Option<ValueKind>,
    pub choices_from: Option<ChoicesFrom>,
    pub restart: bool,
    pub hidden: Option<String>,
    pub follows: Option<SettingPath>,
}

/// An edit waiting to be written.
#[derive(Clone, Debug, PartialEq)]
pub enum Staged {
    Set(Value),
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProblemKind {
    UnknownKey,
    WrongType,
    NotAChoice,
    OutOfRange,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub path: SettingPath,
    pub kind: ProblemKind,
    pub raw: String,
}
