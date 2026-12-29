use std::fmt;

/// A secret's value. It prints as `<secret value>` in every form (`{}` and `{:?}`), so a log line,
/// a panic or a test failure never shows it; [`SecretValue::expose`] is the one way to read it.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(String);

impl SecretValue {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    /// The value itself, for the redactor that looks for it.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

const SHOWN: &str = "<secret value>";

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(SHOWN)
    }
}

impl fmt::Display for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(SHOWN)
    }
}
