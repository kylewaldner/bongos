//! A client's credential: [`Secret`] holds it, never prints it, and knows how to redact it from
//! text through [`bongos_redact::Redactor`].

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;

use bongos_redact::{Redactor, SecretValue};
use http_client::http::HeaderValue;
use regex::Regex;

/// What distinguishes one kind of credential from another: how it is hidden in text.
///
/// # Panics
///
/// Every entry of `PATTERNS` and `PATTERNS_AFTER_CONTROL` must be a valid [`regex`] pattern. An
/// invalid one panics the first time a redactor or [`clean_message`] is built for the kind, so a
/// kind should have a test that compiles its patterns.
pub trait SecretKind {
    /// What replaces the secret, and anything matching a pattern, in redacted text.
    const MARKER: &'static str;
    /// What `{:?}` prints for a secret of this kind.
    const DEBUG: &'static str;
    /// Regular expressions for keys shaped like this credential, redacted together with the value
    /// (before the control-character pass in [`clean_message`]). Use `&[]` for none.
    const PATTERNS: &'static [&'static str];
    /// Regular expressions redacted after the control-character pass in [`clean_message`], for
    /// keys that only show once control characters are gone. Use `&[]` for none.
    const PATTERNS_AFTER_CONTROL: &'static [&'static str];
}

/// A credential of kind `K`. Cloning is cheap; `Debug` prints `K::DEBUG`; there is no `Display`.
pub struct Secret<K: SecretKind> {
    text: Arc<str>,
    kind: PhantomData<K>,
}

impl<K: SecretKind> Clone for Secret<K> {
    fn clone(&self) -> Self {
        Self {
            text: self.text.clone(),
            kind: PhantomData,
        }
    }
}

impl<K: SecretKind> fmt::Debug for Secret<K> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(K::DEBUG)
    }
}

impl<K: SecretKind> Secret<K> {
    /// The secret for `text` with surrounding whitespace trimmed, or `None` when nothing is left.
    pub fn new(text: impl AsRef<str>) -> Option<Self> {
        let text = text.as_ref().trim();
        (!text.is_empty()).then(|| Self {
            text: Arc::from(text),
            kind: PhantomData,
        })
    }

    /// The secret itself, for the one place that sends it.
    pub fn expose(&self) -> &str {
        &self.text
    }

    /// The secret as a sensitive header value, or `None` when it cannot be one (a newline, say).
    pub fn header_value(&self) -> Option<HeaderValue> {
        let mut value = HeaderValue::from_str(&self.text).ok()?;
        value.set_sensitive(true);
        Some(value)
    }

    /// A redactor that replaces the value and anything matching `K::PATTERNS` with `K::MARKER`.
    pub fn redactor(&self) -> Redactor {
        Redactor::new([SecretValue::new(&*self.text)])
            .with_marker(K::MARKER)
            .with_patterns(compile(K::PATTERNS))
    }
}

fn compile(patterns: &[&str]) -> Vec<Regex> {
    patterns
        .iter()
        .map(|pattern| Regex::new(pattern).expect("a secret kind's pattern is a valid regex"))
        .collect()
}

/// Text from outside, made safe to show. In this order: (1) the value and `K::PATTERNS` become
/// `K::MARKER`, (2) every control character becomes a space, (3) `K::PATTERNS_AFTER_CONTROL`
/// become `K::MARKER`, (4) the result is cut to `max_chars` characters (not bytes).
pub fn clean_message<K: SecretKind>(text: &str, secret: &Secret<K>, max_chars: usize) -> String {
    let redacted = secret.redactor().redact_str(text);
    let spaced: String = redacted
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let after = Redactor::new([])
        .with_marker(K::MARKER)
        .with_patterns(compile(K::PATTERNS_AFTER_CONTROL));
    after.redact_str(&spaced).chars().take(max_chars).collect()
}
