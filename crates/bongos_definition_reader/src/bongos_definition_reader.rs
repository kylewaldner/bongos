//! Shared helpers for reading definition files written in TOML: line numbers for byte offsets,
//! unknown-key checks and small typed getters that report problems with the line they are on.

use std::ops::Range;

/// Maps byte offsets of a text to 1-based line numbers.
#[derive(Debug, Clone)]
pub struct LineIndex {
    newlines: Vec<usize>,
}

impl LineIndex {
    /// Indexes the newlines of `text`.
    pub fn new(text: &str) -> Self {
        let newlines = text
            .bytes()
            .enumerate()
            .filter_map(|(offset, byte)| (byte == b'\n').then_some(offset))
            .collect();
        Self { newlines }
    }

    /// The 1-based line holding byte `offset`.
    pub fn line(&self, offset: usize) -> usize {
        self.newlines.partition_point(|&newline| newline < offset) + 1
    }

    /// The line a span starts on, or 1 when there is no span.
    pub fn of(&self, span: Option<Range<usize>>) -> usize {
        span.map_or(1, |span| self.line(span.start))
    }

    /// The line a spanned value starts on.
    pub fn line_of<T>(&self, spanned: &toml::Spanned<T>) -> usize {
        self.line(spanned.span().start)
    }
}

/// A value with the line it was written on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located<T> {
    pub line: usize,
    pub value: T,
}

/// A problem found while reading, with the line it belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpanMessage {
    pub line: usize,
    pub message: String,
}

/// What a caller decides about one key of a table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyVerdict {
    /// The key is allowed; nothing is reported.
    Known,
    /// The key is not allowed; the standard "unknown key" message is reported.
    Unknown,
    /// The key is not allowed; this message is reported instead.
    Custom(String),
}

/// Collects messages while a definition file is read.
#[derive(Debug, Clone)]
pub struct Reader {
    pub index: LineIndex,
    pub messages: Vec<SpanMessage>,
}

impl Reader {
    /// A reader over `text` with no messages.
    pub fn new(text: &str) -> Self {
        Self {
            index: LineIndex::new(text),
            messages: Vec::new(),
        }
    }

    /// Records `message` at `line`.
    pub fn report(&mut self, line: usize, message: impl Into<String>) {
        self.messages.push(SpanMessage {
            line,
            message: message.into(),
        });
    }

    /// Reports every key of `table` not in `known`, in table order, at the key's line.
    pub fn check_keys(&mut self, table: &dyn toml_edit::TableLike, known: &[&str], place: &str) {
        self.check_keys_with(table, place, |key| {
            if known.contains(&key) {
                KeyVerdict::Known
            } else {
                KeyVerdict::Unknown
            }
        });
    }

    /// Asks `verdict` about every key of `table`, in table order, and reports the unwelcome ones
    /// at the key's line (the key's span, else its value's span, else line 1).
    pub fn check_keys_with(
        &mut self,
        table: &dyn toml_edit::TableLike,
        place: &str,
        mut verdict: impl FnMut(&str) -> KeyVerdict,
    ) {
        for (key, item) in table.iter() {
            let message = match verdict(key) {
                KeyVerdict::Known => continue,
                KeyVerdict::Unknown => format!("unknown key \"{key}\" in {place}"),
                KeyVerdict::Custom(message) => message,
            };
            let span = table
                .get_key_value(key)
                .and_then(|(key, _)| key.span())
                .or_else(|| item.span());
            let line = self.index.of(span);
            self.report(line, message);
        }
    }

    /// The string at `key`, or None when absent. A value of another type is reported at `line`.
    pub fn string(&mut self, table: &toml::Table, key: &str, line: usize) -> Option<String> {
        match table.get(key)? {
            toml::Value::String(text) => Some(text.clone()),
            _ => {
                self.report(line, format!("`{key}` must be a string"));
                None
            }
        }
    }

    /// The boolean at `key`, or None when absent. A value of another type is reported at `line`.
    pub fn boolean(&mut self, table: &toml::Table, key: &str, line: usize) -> Option<bool> {
        match table.get(key)? {
            toml::Value::Boolean(flag) => Some(*flag),
            _ => {
                self.report(line, format!("`{key}` must be true or false"));
                None
            }
        }
    }

    /// The whole number at `key` that fits a `u32`, or None when absent. Anything else is
    /// reported at `line`.
    pub fn count(&mut self, table: &toml::Table, key: &str, line: usize) -> Option<u32> {
        match table.get(key)? {
            toml::Value::Integer(number) if u32::try_from(*number).is_ok() => {
                u32::try_from(*number).ok()
            }
            _ => {
                self.report(line, format!("`{key}` must be a whole number"));
                None
            }
        }
    }

    /// The array of strings at `key`, or None when absent. Anything else is reported at `line`.
    pub fn strings(&mut self, table: &toml::Table, key: &str, line: usize) -> Option<Vec<String>> {
        let strings = match table.get(key)? {
            toml::Value::Array(items) => items
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>(),
            _ => None,
        };
        if strings.is_none() {
            self.report(line, format!("`{key}` must be a list of strings"));
        }
        strings
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table(text: &str) -> toml::Table {
        text.parse().expect("fixture parses")
    }

    #[test]
    fn line_on_the_first_line() {
        let index = LineIndex::new("a = 1\nb = 2\n");
        assert_eq!(index.line(0), 1);
        assert_eq!(index.line(4), 1);
    }

    #[test]
    fn line_after_the_last_newline_counts_newlines_plus_one() {
        let text = "a = 1\nb = 2\nc = 3\n";
        let index = LineIndex::new(text);
        assert_eq!(index.line(text.len()), 4);
        assert_eq!(index.line(12), 3);
    }

    #[test]
    fn crlf_carriage_return_belongs_to_the_previous_line() {
        let text = "a = 1\r\nb = 2\r\n";
        let index = LineIndex::new(text);
        assert_eq!(index.line(5), 1);
        assert_eq!(index.line(6), 1);
        assert_eq!(index.line(7), 2);
        assert_eq!(index.line(8), 2);
        assert_eq!(index.line(text.len()), 3);
    }

    #[test]
    fn of_none_is_line_one() {
        let index = LineIndex::new("a\nb\nc\n");
        assert_eq!(index.of(None), 1);
        assert_eq!(index.of(Some(4..5)), 3);
    }

    #[test]
    fn line_of_a_spanned_value() {
        let text = "x = 1\ny = 2\n";
        let parsed: std::collections::BTreeMap<String, toml::Spanned<i64>> =
            toml::from_str(text).expect("parses");
        let index = LineIndex::new(text);
        assert_eq!(index.line_of(&parsed["x"]), 1);
        assert_eq!(index.line_of(&parsed["y"]), 2);
    }

    fn unknown_in(text: &str, known: &[&str]) -> Vec<SpanMessage> {
        let document = toml_edit::ImDocument::parse(text).expect("parses");
        let mut reader = Reader::new(text);
        reader.check_keys(document.as_table(), known, "the file");
        reader.messages
    }

    fn message(line: usize, text: &str) -> SpanMessage {
        SpanMessage {
            line,
            message: text.to_string(),
        }
    }

    #[test]
    fn unknown_keys_are_reported_in_order_with_lines() {
        let found = unknown_in("a = 1\nzeta = 2\n\nbeta = 3\n", &["a"]);
        assert_eq!(
            found,
            vec![
                message(2, "unknown key \"zeta\" in the file"),
                message(4, "unknown key \"beta\" in the file"),
            ]
        );
    }

    #[test]
    fn unknown_keys_in_array_of_tables_and_inline_tables() {
        let text = "[[pool]]\nname = \"a\"\nbad = 1\n\n[[pool]]\nname = \"b\"\nworse = 2\n\n[inline]\nvalue = { ok = 1, nope = 2 }\n";
        let document = toml_edit::ImDocument::parse(text).expect("parses");
        let root = document.as_table();
        let mut reader = Reader::new(text);
        let pools = root
            .get("pool")
            .and_then(toml_edit::Item::as_array_of_tables);
        for pool in pools.expect("pools") {
            reader.check_keys(pool, &["name"], "[[pool]]");
        }
        let inline = root
            .get("inline")
            .and_then(toml_edit::Item::as_table)
            .and_then(|table| table.get("value"))
            .and_then(toml_edit::Item::as_inline_table)
            .expect("inline");
        reader.check_keys(inline, &["ok"], "the value");
        assert_eq!(
            reader.messages,
            vec![
                message(3, "unknown key \"bad\" in [[pool]]"),
                message(7, "unknown key \"worse\" in [[pool]]"),
                message(10, "unknown key \"nope\" in the value"),
            ]
        );
    }

    #[test]
    fn each_key_verdict() {
        let text = "keep = 1\nbad = 2\nodd = 3\n";
        let document = toml_edit::ImDocument::parse(text).expect("parses");
        let mut reader = Reader::new(text);
        reader.check_keys_with(document.as_table(), "here", |key| match key {
            "keep" => KeyVerdict::Known,
            "bad" => KeyVerdict::Unknown,
            _ => KeyVerdict::Custom(format!("{key} is odd")),
        });
        assert_eq!(
            reader.messages,
            vec![
                message(2, "unknown key \"bad\" in here"),
                message(3, "odd is odd"),
            ]
        );
    }

    #[test]
    fn report_records_the_line_and_message() {
        let mut reader = Reader::new("");
        reader.report(7, "hello");
        assert_eq!(reader.messages, vec![message(7, "hello")]);
    }

    #[test]
    fn string_getter() {
        let t = table("a = \"x\"\nb = 1\n");
        let mut reader = Reader::new("");
        assert_eq!(reader.string(&t, "a", 3), Some("x".to_string()));
        assert_eq!(reader.string(&t, "missing", 3), None);
        assert!(reader.messages.is_empty());
        assert_eq!(reader.string(&t, "b", 3), None);
        assert_eq!(reader.messages, vec![message(3, "`b` must be a string")]);
    }

    #[test]
    fn boolean_getter() {
        let t = table("a = true\nb = \"yes\"\n");
        let mut reader = Reader::new("");
        assert_eq!(reader.boolean(&t, "a", 2), Some(true));
        assert_eq!(reader.boolean(&t, "missing", 2), None);
        assert!(reader.messages.is_empty());
        assert_eq!(reader.boolean(&t, "b", 2), None);
        assert_eq!(
            reader.messages,
            vec![message(2, "`b` must be true or false")]
        );
    }

    #[test]
    fn count_getter() {
        let t = table("a = 4\nb = -1\nc = \"4\"\nd = 4294967296\n");
        let mut reader = Reader::new("");
        assert_eq!(reader.count(&t, "a", 1), Some(4));
        assert_eq!(reader.count(&t, "missing", 1), None);
        assert!(reader.messages.is_empty());
        assert_eq!(reader.count(&t, "b", 1), None);
        assert_eq!(reader.count(&t, "c", 1), None);
        assert_eq!(reader.count(&t, "d", 1), None);
        assert_eq!(reader.messages.len(), 3);
        assert_eq!(reader.messages[0].message, "`b` must be a whole number");
    }

    #[test]
    fn strings_getter() {
        let t = table("a = [\"x\", \"y\"]\nb = [\"x\", 1]\nc = \"x\"\n");
        let mut reader = Reader::new("");
        assert_eq!(
            reader.strings(&t, "a", 5),
            Some(vec!["x".to_string(), "y".to_string()])
        );
        assert_eq!(reader.strings(&t, "missing", 5), None);
        assert!(reader.messages.is_empty());
        assert_eq!(reader.strings(&t, "b", 5), None);
        assert_eq!(reader.strings(&t, "c", 5), None);
        assert_eq!(
            reader.messages,
            vec![
                message(5, "`b` must be a list of strings"),
                message(5, "`c` must be a list of strings"),
            ]
        );
    }
}
