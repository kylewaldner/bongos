use std::borrow::Cow;
use std::fmt;
use std::ops::Range;

use regex::Regex;

use crate::SecretValue;
use crate::escape;
use crate::walk;

/// What a redacted place reads by default.
pub const DEFAULT_MARKER: &str = "<secret>";

/// Whether the keys of an object or table are redacted along with its strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keys {
    /// Keys stay as they are; only the strings are redacted.
    Keep,
    /// Keys are redacted like any other string.
    Redact,
}

/// Replaces the secrets in a text, a JSON value or a TOML value with a marker.
///
/// Two things are looked for, both on the original text: every form of every secret value (as
/// written, escaped for a TOML basic string, escaped for a JSON string), at every place it
/// starts, and every non-empty match of every pattern. The places that overlap or touch merge
/// into one span, which reads the marker once, so a value that is part of another, or that
/// overlaps it, leaves no tail behind.
///
/// The `Debug` form shows counts only, never a value.
#[derive(Clone, Default)]
pub struct Redactor {
    /// Every form of every value, sorted, without duplicates.
    values: Vec<String>,
    patterns: Vec<Regex>,
    /// `None` reads [`DEFAULT_MARKER`].
    marker: Option<String>,
    /// Whether token-shaped text is found without being named. Always false for now.
    heuristics: bool,
}

impl Redactor {
    /// A redactor of `values`. Empty ones are ignored. Every form of each is stored.
    pub fn new(values: impl IntoIterator<Item = SecretValue>) -> Self {
        let mut forms: Vec<String> = Vec::new();
        for value in values {
            let value = value.expose();
            if value.is_empty() {
                continue;
            }
            forms.extend(escape::forms(value));
        }
        forms.sort();
        forms.dedup();
        Self {
            values: forms,
            ..Self::default()
        }
    }

    /// This redactor, reading `marker` where it redacts.
    pub fn with_marker(mut self, marker: impl Into<String>) -> Self {
        self.marker = Some(marker.into());
        self
    }

    /// This redactor, also redacting every non-empty match of `patterns`.
    pub fn with_patterns(mut self, patterns: impl IntoIterator<Item = Regex>) -> Self {
        self.patterns.extend(patterns);
        self
    }

    fn marker(&self) -> &str {
        self.marker.as_deref().unwrap_or(DEFAULT_MARKER)
    }

    /// Whether this redactor looks for nothing, so it changes no text.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty() && self.patterns.is_empty() && !self.heuristics
    }

    /// The spans of `text` to redact: the places of every value form (at every start) and every
    /// non-empty pattern match, overlapping or touching ones merged. In order, never
    /// overlapping.
    pub fn spans(&self, text: &str) -> Vec<Range<usize>> {
        let mut found: Vec<(usize, usize)> = Vec::new();
        for form in &self.values {
            let mut from = 0;
            while let Some(at) = text[from..].find(form.as_str()) {
                let start = from + at;
                found.push((start, start + form.len()));
                from = start + text[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
        for pattern in &self.patterns {
            found.extend(
                pattern
                    .find_iter(text)
                    .filter(|found| !found.is_empty())
                    .map(|found| (found.start(), found.end())),
            );
        }
        found.sort();
        let mut merged: Vec<Range<usize>> = Vec::new();
        for (start, end) in found {
            match merged.last_mut() {
                Some(last) if start <= last.end => last.end = last.end.max(end),
                _ => merged.push(start..end),
            }
        }
        merged
    }

    /// `text` with every span replaced by the marker; `Cow::Borrowed` exactly when there is none.
    pub fn redact_str<'a>(&self, text: &'a str) -> Cow<'a, str> {
        let spans = self.spans(text);
        if spans.is_empty() {
            return Cow::Borrowed(text);
        }
        let marker = self.marker();
        let mut out = String::with_capacity(text.len());
        let mut copied = 0;
        for span in spans {
            out.push_str(&text[copied..span.start]);
            out.push_str(marker);
            copied = span.end;
        }
        out.push_str(&text[copied..]);
        Cow::Owned(out)
    }

    /// Redacts every string of `value`, and with [`Keys::Redact`] every object key.
    pub fn redact_json(&self, value: &mut serde_json::Value, keys: Keys) {
        if !self.is_empty() {
            walk::json_strings(value, keys, &|text| self.redact_str(text).into_owned());
        }
    }

    /// Redacts every string of `value`, and with [`Keys::Redact`] every table key.
    pub fn redact_toml(&self, value: &mut toml::Value, keys: Keys) {
        if !self.is_empty() {
            walk::toml_strings(value, keys, &|text| self.redact_str(text).into_owned());
        }
    }

    /// Redacts every basic string of a rendered TOML `document` (see
    /// [`walk::toml_document_strings`]): each is decoded, redacted and escaped again, so a secret
    /// split across an escape is caught and the text stays valid TOML. An empty redactor returns
    /// the document as it is.
    pub fn redact_toml_document(&self, document: &str) -> String {
        if self.is_empty() {
            return document.to_string();
        }
        walk::toml_document_strings(document, &|text| self.redact_str(text).into_owned())
    }
}

impl PartialEq for Redactor {
    fn eq(&self, other: &Self) -> bool {
        self.values == other.values
            && self.marker() == other.marker()
            && self.heuristics == other.heuristics
            && self.patterns.len() == other.patterns.len()
            && self
                .patterns
                .iter()
                .zip(&other.patterns)
                .all(|(a, b)| a.as_str() == b.as_str())
    }
}

impl Eq for Redactor {}

/// Counts only: `values` is the number of stored value forms (a value is stored as itself and
/// in its TOML and JSON escapes), never a value.
impl fmt::Debug for Redactor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Redactor")
            .field("values", &self.values.len())
            .field("patterns", &self.patterns.len())
            .field("heuristics", &self.heuristics)
            .finish()
    }
}
