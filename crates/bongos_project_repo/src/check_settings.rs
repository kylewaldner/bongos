//! The settings the definition rules read, as plain values with no app: the shipped
//! `default.json` with the overrides a caller lays over it. The owning crates' `contribute`
//! functions read their own section from here, so a rule set can be built where there is no
//! settings store (the live app builds one from its live values).

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use serde_json::Value;

/// A settings document: the shipped defaults and the keys overridden over them. A key is a
/// dotted path (`pools.enabled`); an override replaces exactly the key it names.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckSettings {
    base: Arc<Value>,
    overrides: BTreeMap<String, Value>,
}

impl CheckSettings {
    /// The shipped `default.json`, parsed once per process.
    pub fn shipped() -> Self {
        static SHIPPED: OnceLock<Arc<Value>> = OnceLock::new();
        let base = SHIPPED.get_or_init(|| {
            let parsed = serde_json_lenient::from_str::<Value>(&::settings::default_settings());
            Arc::new(parsed.unwrap_or_else(|error| {
                log::error!("the shipped default settings do not parse: {error}");
                Value::Null
            }))
        });
        Self {
            base: base.clone(),
            overrides: BTreeMap::new(),
        }
    }

    /// The settings the app holds now: the settings store's merged settings laid over the
    /// shipped `default.json` (a key the store does not hold keeps its shipped value). With no
    /// settings store, the shipped settings.
    pub fn live(cx: &gpui::App) -> Self {
        Self::try_live(cx).unwrap_or_else(|error| {
            log::error!("{error:#}");
            Self::shipped()
        })
    }

    /// [`Self::live`], or why the settings store's merged settings could not be read.
    pub fn try_live(cx: &gpui::App) -> anyhow::Result<Self> {
        let shipped = Self::shipped();
        let Some(store) = cx.try_global::<::settings::SettingsStore>() else {
            return Ok(shipped);
        };
        let merged = serde_json::to_value(store.merged_settings())
            .map_err(|error| anyhow::anyhow!("the merged settings do not serialize: {error}"))?;
        let mut base = (*shipped.base).clone();
        lay_over(&mut base, merged);
        Ok(Self {
            base: Arc::new(base),
            overrides: BTreeMap::new(),
        })
    }

    /// A document with no keys: every reader gives its default.
    pub fn empty() -> Self {
        Self {
            base: Arc::new(Value::Null),
            overrides: BTreeMap::new(),
        }
    }

    /// `self` with the dotted key `path` set to `value`.
    pub fn with(mut self, path: &str, value: Value) -> Self {
        self.overrides.insert(path.to_string(), value);
        self
    }

    /// The value at the dotted key `path`: an override of exactly that key, else the document's.
    pub fn value_at(&self, path: &str) -> Option<&Value> {
        if let Some(value) = self.overrides.get(path) {
            return Some(value);
        }
        let pointer = format!(
            "/{}",
            path.split('.')
                .map(|part| part.replace('~', "~0").replace('/', "~1"))
                .collect::<Vec<_>>()
                .join("/")
        );
        self.base.pointer(&pointer)
    }

    /// The boolean at `path`, or `default` when it is absent or not a boolean.
    pub fn bool_at(&self, path: &str, default: bool) -> bool {
        self.value_at(path)
            .and_then(Value::as_bool)
            .unwrap_or(default)
    }

    /// The unsigned number at `path`, or `default` when it is absent or not one.
    pub fn u64_at(&self, path: &str, default: u64) -> u64 {
        self.value_at(path)
            .and_then(Value::as_u64)
            .unwrap_or(default)
    }

    /// The string at `path`, when it is one.
    pub fn str_at(&self, path: &str) -> Option<&str> {
        self.value_at(path).and_then(Value::as_str)
    }
}

/// Lays `over` on `base`: objects merge key by key, and any other value that is not null
/// replaces the one under it.
fn lay_over(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                match base.get_mut(&key) {
                    Some(existing) => lay_over(existing, value),
                    None if !value.is_null() => {
                        base.insert(key, value);
                    }
                    None => {}
                }
            }
        }
        (_, Value::Null) => {}
        (base, over) => *base = over,
    }
}
