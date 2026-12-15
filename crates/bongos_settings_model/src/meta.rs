use serde_json::Value;
use settings_content::ui_meta::{
    ALL_KEYWORDS, ChoicesFrom, ValueKind, X_CHOICES_FROM, X_FOLLOWS, X_HIDDEN, X_KIND, X_LABEL,
    X_RESTART, X_SECTION,
};

use crate::types::{SettingMeta, SettingPath};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MetaError {
    #[error("unknown schema keyword {0:?}")]
    UnknownKeyword(String),
    #[error("{keyword} must be a string")]
    NotAString { keyword: &'static str },
    #[error("x-hidden needs a non-empty reason")]
    EmptyHidden,
    #[error("x-kind has an unknown value {0:?}")]
    BadKind(String),
    #[error("x-choices-from has an unknown value {0:?}")]
    BadChoicesFrom(String),
    #[error("x-restart must be a boolean")]
    BadRestart,
    #[error("x-follows must name a setting")]
    EmptyFollows,
}

impl SettingMeta {
    /// Reads every `x-` keyword from one schema object.
    ///
    /// An `x-follows` value is a setting path as text. It is split on `.`, so it can only
    /// name keys that have no dot inside them. This is the one place a dotted string is read
    /// as a path.
    pub fn from_schema(schema: &Value) -> Result<SettingMeta, MetaError> {
        let mut meta = SettingMeta::default();
        let Some(object) = schema.as_object() else {
            return Ok(meta);
        };
        for key in object.keys() {
            if key.starts_with("x-") && !ALL_KEYWORDS.contains(&key.as_str()) {
                return Err(MetaError::UnknownKeyword(key.clone()));
            }
        }
        if let Some(value) = object.get(X_SECTION) {
            meta.section = Some(string(value, X_SECTION)?);
        }
        if let Some(value) = object.get(X_LABEL) {
            meta.label = Some(string(value, X_LABEL)?);
        }
        if let Some(value) = object.get(X_KIND) {
            let text = string(value, X_KIND)?;
            meta.kind = Some(ValueKind::from_str(&text).ok_or(MetaError::BadKind(text))?);
        }
        if let Some(value) = object.get(X_CHOICES_FROM) {
            let text = string(value, X_CHOICES_FROM)?;
            meta.choices_from =
                Some(ChoicesFrom::from_str(&text).ok_or(MetaError::BadChoicesFrom(text))?);
        }
        if let Some(value) = object.get(X_RESTART) {
            meta.restart = value.as_bool().ok_or(MetaError::BadRestart)?;
        }
        if let Some(value) = object.get(X_HIDDEN) {
            let reason = value.as_str().ok_or(MetaError::EmptyHidden)?;
            if reason.trim().is_empty() {
                return Err(MetaError::EmptyHidden);
            }
            meta.hidden = Some(reason.to_string());
        }
        if let Some(value) = object.get(X_FOLLOWS) {
            let text = string(value, X_FOLLOWS)?;
            if text.trim().is_empty() {
                return Err(MetaError::EmptyFollows);
            }
            let keys: Vec<&str> = text.split('.').collect();
            meta.follows = Some(SettingPath::keys(&keys));
        }
        Ok(meta)
    }
}

fn string(value: &Value, keyword: &'static str) -> Result<String, MetaError> {
    value
        .as_str()
        .map(str::to_string)
        .ok_or(MetaError::NotAString { keyword })
}
