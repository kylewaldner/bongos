//! The review notes file: one markdown file per pull request, holding the notes written while
//! reviewing it.
//!
//! ````markdown
//! # Review notes: acme/billing#418
//!
//! ## Rounds half-up
//! file: src/money.rs:42-44, new, 9f3c2ab1
//! id: n1 · by: kyle · state: draft
//! ```snippet
//!     let cents = (amount * 100.0).round();
//! ```
//!
//! Rounds half-up, the spec says half-even.
//!
//! ### Verdict
//! by: agent · checked: 5d1c
//! Correct: `round()` rounds half away from zero. Use `round_ties_even()`.
//!
//! ## The migration needs a down step
//! file: pr
//! by: agent
//! The PR adds a table but no down migration.
//! ````
//!
//! A note is a `## ` heading line (at the start of a line, outside a ```` ``` ```` fence) and
//! everything up to the next one. Text before the first note is the preamble, which holds the
//! title line. Directly under the heading come optional header lines: a `file:` line, one line of
//! `id:`, `by:` and `state:` fields separated by ` · `, then a ```` ```snippet ```` block of at
//! most [`SNIPPET_MAX_LINES`] lines. A header line that does not parse ends the header and stays
//! in the body. The body runs to a `### Verdict` line, which starts the verdict subsection.
//!
//! [`NotesDoc::parse`] reads any text, and [`NotesDoc::render`] gives back exactly the bytes it
//! read until an edit touches a note: an edit regenerates only that note's bytes (in the file's
//! line ending style), so every other note, the preamble and the file's quirks stay as they were.
//! Pure data and functions; no file access.

use std::fmt;
use std::ops::Range;

use crate::key::PrKey;
use crate::types::Side;

/// Whose note it is when it has no `by:` field.
pub const DEFAULT_AUTHOR: &str = "agent";
/// The most lines a ```` ```snippet ```` block may hold and still be read as the snippet; a longer
/// block stays in the body.
pub const SNIPPET_MAX_LINES: usize = 8;
/// The start of the title line written at the top of a new notes file.
pub const TITLE_PREFIX: &str = "# Review notes: ";

const NOTE_PREFIX: &str = "## ";
const VERDICT_HEADING: &str = "### Verdict";
const SNIPPET_OPEN: &str = "```snippet";
const SNIPPET_CLOSE: &str = "```";
const FIELD_SEPARATOR: &str = " · ";

/// The title line of the notes file of a pull request, without a line ending.
pub fn title_line(key: &PrKey) -> String {
    format!("{TITLE_PREFIX}{key}")
}

/// The word a `file:` line uses for a side of the diff: `new` for the head, `old` for the base.
pub fn side_word(side: Side) -> &'static str {
    match side {
        Side::Right => "new",
        Side::Left => "old",
    }
}

/// Reads [`side_word`]'s words back.
pub fn parse_side_word(word: &str) -> Option<Side> {
    match word {
        "new" => Some(Side::Right),
        "old" => Some(Side::Left),
        _ => None,
    }
}

/// The short hash a verdict's `checked:` field holds: the body the verdict was written for. It
/// is FNV-1a (64 bits) over the UTF-8 bytes of the body with `\r\n` read as `\n` and surrounding
/// whitespace trimmed, folded to 16 bits by XOR of its four 16-bit parts and written as 4
/// lowercase hex digits. A verdict is for the current body when its `checked` equals
/// `body_hash(note.body())`.
pub fn body_hash(body: &str) -> String {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    let normalized = body.replace("\r\n", "\n");
    let mut hash = OFFSET;
    for byte in normalized.trim().bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    let folded = (hash ^ (hash >> 16) ^ (hash >> 32) ^ (hash >> 48)) & 0xffff;
    format!("{folded:04x}")
}

/// The line ending style of a notes file, taken from its first line break (`\n` when it has
/// none). Regenerated and added notes use it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    Lf,
    CrLf,
}

impl LineEnding {
    pub fn detect(text: &str) -> Self {
        match text.find('\n') {
            Some(index) if text[..index].ends_with('\r') => LineEnding::CrLf,
            _ => LineEnding::Lf,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            LineEnding::Lf => "\n",
            LineEnding::CrLf => "\r\n",
        }
    }
}

/// Where a note points: the whole pull request, or lines of one file on one side of the diff.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteAnchor {
    Pr,
    Line {
        path: String,
        /// The first line, from 1.
        line: u32,
        /// The last line of a range; never below `line`.
        end_line: Option<u32>,
        side: Side,
        /// The commit the line numbers refer to, as hex.
        sha: String,
    },
}

impl NoteAnchor {
    /// Reads the value of a `file:` line: `pr`, or `<path>:<line>[-<end>], <new|old>, <sha>`.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value.trim();
        if value == "pr" {
            return Some(NoteAnchor::Pr);
        }
        let mut parts = value.rsplitn(3, ',');
        let sha = parts.next()?.trim();
        let side = parse_side_word(parts.next()?.trim())?;
        let location = parts.next()?.trim();
        let (path, range) = location.rsplit_once(':')?;
        if path.is_empty() || sha.is_empty() || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let (line, end_line) = match range.split_once('-') {
            Some((line, end)) => {
                let line = parse_line_number(line)?;
                let end = parse_line_number(end)?;
                if end < line {
                    return None;
                }
                (line, Some(end))
            }
            None => (parse_line_number(range)?, None),
        };
        Some(NoteAnchor::Line {
            path: path.to_string(),
            line,
            end_line,
            side,
            sha: sha.to_string(),
        })
    }
}

impl fmt::Display for NoteAnchor {
    /// The value of the `file:` line.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoteAnchor::Pr => f.write_str("pr"),
            NoteAnchor::Line {
                path,
                line,
                end_line,
                side,
                sha,
            } => {
                write!(f, "{path}:{line}")?;
                if let Some(end) = end_line {
                    write!(f, "-{end}")?;
                }
                write!(f, ", {}, {sha}", side_word(*side))
            }
        }
    }
}

/// Plain decimal digits, above 0 and within `u32`.
fn parse_line_number(text: &str) -> Option<u32> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u32>().ok().filter(|number| *number > 0)
}

/// Where a note is in its life, as its `state:` field says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteState {
    Draft,
    /// Being posted; holds the time the post started, as written.
    Posting(String),
    /// Posted; holds the comment's address.
    Posted(String),
    Stale,
    Discarded,
}

impl NoteState {
    /// Reads `draft`, `posting <time>`, `posted <url>`, `stale` or `discarded`.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        match text {
            "draft" => return Some(NoteState::Draft),
            "stale" => return Some(NoteState::Stale),
            "discarded" => return Some(NoteState::Discarded),
            _ => {}
        }
        let (word, rest) = text.split_once(' ')?;
        let rest = rest.trim();
        if rest.is_empty() {
            return None;
        }
        match word {
            "posting" => Some(NoteState::Posting(rest.to_string())),
            "posted" => Some(NoteState::Posted(rest.to_string())),
            _ => None,
        }
    }
}

impl fmt::Display for NoteState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoteState::Draft => f.write_str("draft"),
            NoteState::Posting(time) => write!(f, "posting {time}"),
            NoteState::Posted(url) => write!(f, "posted {url}"),
            NoteState::Stale => f.write_str("stale"),
            NoteState::Discarded => f.write_str("discarded"),
        }
    }
}

/// The `### Verdict` subsection of a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteVerdict {
    pub by: Option<String>,
    /// The [`body_hash`] of the body the verdict was written for.
    pub checked: Option<String>,
    /// The verdict text, with `\n` line endings and surrounding blank lines dropped.
    pub text: String,
}

/// Who wrote a note: the `by:` field, or [`DEFAULT_AUTHOR`] when there is none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Author<'a> {
    pub name: &'a str,
    /// Whether the note has a `by:` field.
    pub explicit: bool,
}

/// The parsed content of a note; what an edit changes and what must read back unchanged.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fields {
    heading: String,
    file: Option<NoteAnchor>,
    id: Option<String>,
    by: Option<String>,
    state: Option<NoteState>,
    snippet: Option<Vec<String>>,
    body: String,
    verdict: Option<NoteVerdict>,
}

/// One note of a notes file: its exact text and what was read from it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    raw: String,
    fields: Fields,
    /// Whether a blank line separates the header lines from the body.
    gap: bool,
}

static PR_ANCHOR: NoteAnchor = NoteAnchor::Pr;

impl Note {
    /// The note's exact text in the file, from its heading line to the next note.
    pub fn raw(&self) -> &str {
        &self.raw
    }

    /// The heading text after `## `, without the line ending.
    pub fn heading(&self) -> &str {
        &self.fields.heading
    }

    /// Where the note points; a note without a `file:` line is a pull request note.
    pub fn anchor(&self) -> &NoteAnchor {
        self.fields.file.as_ref().unwrap_or(&PR_ANCHOR)
    }

    /// Whether the note has a `file:` line.
    pub fn has_file_line(&self) -> bool {
        self.fields.file.is_some()
    }

    pub fn is_pr_note(&self) -> bool {
        matches!(self.anchor(), NoteAnchor::Pr)
    }

    /// The `id:` field as written; notes written outside bongos may have none.
    pub fn id(&self) -> Option<&str> {
        self.fields.id.as_deref()
    }

    /// The `by:` field as written.
    pub fn by(&self) -> Option<&str> {
        self.fields.by.as_deref()
    }

    /// The effective author: the `by:` field, or [`DEFAULT_AUTHOR`].
    pub fn author(&self) -> Author<'_> {
        match &self.fields.by {
            Some(by) => Author {
                name: by,
                explicit: true,
            },
            None => Author {
                name: DEFAULT_AUTHOR,
                explicit: false,
            },
        }
    }

    pub fn state(&self) -> Option<&NoteState> {
        self.fields.state.as_ref()
    }

    /// The lines of the ```` ```snippet ```` block, without line endings.
    pub fn snippet(&self) -> Option<&[String]> {
        self.fields.snippet.as_deref()
    }

    /// The body, with `\n` line endings and surrounding blank lines dropped.
    pub fn body(&self) -> &str {
        &self.fields.body
    }

    pub fn verdict(&self) -> Option<&NoteVerdict> {
        self.fields.verdict.as_ref()
    }

    fn parse(raw: &str) -> Self {
        let lines: Vec<&str> = raw.split_inclusive('\n').map(line_content).collect();
        let heading = lines
            .first()
            .and_then(|line| line.strip_prefix(NOTE_PREFIX))
            .unwrap_or_default()
            .to_string();

        let mut file = None;
        let mut meta: Option<Vec<(&str, &str)>> = None;
        let mut snippet = None;
        let mut index = 1;
        while let Some(line) = lines.get(index) {
            if file.is_none() && line.starts_with("file:") {
                match line.strip_prefix("file:").and_then(NoteAnchor::parse) {
                    Some(anchor) => {
                        file = Some(anchor);
                        index += 1;
                        continue;
                    }
                    None => break,
                }
            }
            if meta.is_none() {
                if let Some(fields) = parse_note_meta(line) {
                    meta = Some(fields);
                    index += 1;
                    continue;
                }
            }
            if line.trim_end() == SNIPPET_OPEN {
                let close = (index + 1..lines.len()).find(|&j| {
                    lines
                        .get(j)
                        .is_some_and(|l| step_fence(Some(3), l).is_none())
                });
                if let Some(close) = close {
                    let inner = lines.get(index + 1..close).unwrap_or_default();
                    if inner.len() <= SNIPPET_MAX_LINES {
                        snippet = Some(inner.iter().map(|l| l.to_string()).collect());
                        index = close + 1;
                    }
                }
            }
            break;
        }

        let rest = lines.get(index..).unwrap_or_default();
        let gap = rest.first().is_some_and(|line| is_blank(line));
        let mut fence = None;
        let mut verdict_at = None;
        for (offset, line) in rest.iter().enumerate() {
            if fence.is_none() && line.trim_end() == VERDICT_HEADING {
                verdict_at = Some(offset);
                break;
            }
            fence = step_fence(fence, line);
        }
        let (body_lines, verdict_lines) = match verdict_at {
            Some(at) => (
                rest.get(..at).unwrap_or_default(),
                Some(rest.get(at + 1..).unwrap_or_default()),
            ),
            None => (rest, None),
        };
        let verdict = verdict_lines.map(|lines| {
            let verdict_meta = lines.first().and_then(|line| parse_verdict_meta(line));
            match verdict_meta {
                Some((by, checked)) => NoteVerdict {
                    by,
                    checked,
                    text: join_trimmed(lines.get(1..).unwrap_or_default()),
                },
                None => NoteVerdict {
                    by: None,
                    checked: None,
                    text: join_trimmed(lines),
                },
            }
        });

        let mut id = None;
        let mut by = None;
        let mut state = None;
        for (key, value) in meta.unwrap_or_default() {
            match key {
                "id" => id = Some(value.to_string()),
                "by" => by = Some(value.to_string()),
                _ => state = NoteState::parse(value),
            }
        }

        Note {
            raw: raw.to_string(),
            fields: Fields {
                heading,
                file,
                id,
                by,
                state,
                snippet,
                body: join_trimmed(body_lines),
                verdict,
            },
            gap,
        }
    }
}

/// A line without its `\n` or `\r\n`.
fn line_content(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

/// The lines without leading and trailing blank lines, joined with `\n`.
fn join_trimmed(lines: &[&str]) -> String {
    let start = lines.iter().position(|line| !is_blank(line));
    let end = lines.iter().rposition(|line| !is_blank(line));
    match (start, end) {
        (Some(start), Some(end)) => lines.get(start..=end).unwrap_or_default().join("\n"),
        _ => String::new(),
    }
}

/// Text as a body is stored: `\n` line endings, surrounding blank lines dropped.
fn normalize_block(text: &str) -> String {
    let text = text.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    join_trimmed(&lines)
}

/// Reads a line of `key: value` fields separated by `·`, each key from `keys` at most once and
/// each value non-empty.
fn parse_fields<'a>(line: &'a str, keys: &[&str]) -> Option<Vec<(&'a str, &'a str)>> {
    let mut fields: Vec<(&str, &str)> = Vec::new();
    for part in line.split('·') {
        let (key, value) = part.split_once(':')?;
        let key = key.trim();
        let value = value.trim();
        if value.is_empty() || !keys.contains(&key) || fields.iter().any(|(k, _)| *k == key) {
            return None;
        }
        fields.push((key, value));
    }
    Some(fields)
}

/// The `id:`, `by:` and `state:` header line; `None` when it does not parse.
fn parse_note_meta(line: &str) -> Option<Vec<(&str, &str)>> {
    let fields = parse_fields(line, &["id", "by", "state"])?;
    for (key, value) in &fields {
        if *key == "state" {
            NoteState::parse(value)?;
        }
    }
    Some(fields)
}

/// The `by:` and `checked:` line under `### Verdict`.
fn parse_verdict_meta(line: &str) -> Option<(Option<String>, Option<String>)> {
    let fields = parse_fields(line, &["by", "checked"])?;
    let get = |name: &str| {
        fields
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| value.to_string())
    };
    Some((get("by"), get("checked")))
}

/// The fence state after `line`: `Some(n)` inside a fence opened by `n` backticks.
fn step_fence(fence: Option<usize>, line: &str) -> Option<usize> {
    let text = line.trim_start();
    let ticks = text.bytes().take_while(|b| *b == b'`').count();
    match fence {
        None if ticks >= 3 => Some(ticks),
        None => None,
        Some(open) if ticks >= open && text.get(ticks..).is_some_and(|r| r.trim().is_empty()) => {
            None
        }
        Some(open) => Some(open),
    }
}

/// Where the notes of a text start.
struct Split {
    starts: Vec<usize>,
    /// Whether the text ends inside an unclosed fence.
    open_fence: bool,
}

fn split_notes(text: &str) -> Split {
    let mut starts = Vec::new();
    let mut fence = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let content = line_content(line);
        if fence.is_none() && content.starts_with(NOTE_PREFIX) {
            starts.push(offset);
        } else {
            fence = step_fence(fence, content);
        }
        offset += line.len();
    }
    Split {
        starts,
        open_fence: fence.is_some(),
    }
}

/// The trailing blank lines of a note's text, kept when the note is regenerated.
fn trailing_blank_lines(raw: &str) -> &str {
    let mut start = raw.len();
    for line in raw.split_inclusive('\n').rev() {
        if !is_blank(line) {
            break;
        }
        start -= line.len();
    }
    raw.get(start..).unwrap_or_default()
}

/// Whether text that ends with a line break ends with a blank line (or is a single blank line).
fn ends_with_blank_line(text: &str) -> bool {
    let text = text.strip_suffix('\n').unwrap_or(text);
    let text = text.strip_suffix('\r').unwrap_or(text);
    text.rsplit('\n').next().map_or(true, is_blank)
}

/// The text of a note with these fields.
fn generate(fields: &Fields, gap: bool, eol: &str, tail: &str) -> String {
    let mut lines = vec![format!("{NOTE_PREFIX}{}", fields.heading)];
    if let Some(file) = &fields.file {
        lines.push(format!("file: {file}"));
    }
    let mut meta = Vec::new();
    if let Some(id) = &fields.id {
        meta.push(format!("id: {id}"));
    }
    if let Some(by) = &fields.by {
        meta.push(format!("by: {by}"));
    }
    if let Some(state) = &fields.state {
        meta.push(format!("state: {state}"));
    }
    if !meta.is_empty() {
        lines.push(meta.join(FIELD_SEPARATOR));
    }
    if let Some(snippet) = &fields.snippet {
        lines.push(SNIPPET_OPEN.to_string());
        lines.extend(snippet.iter().cloned());
        lines.push(SNIPPET_CLOSE.to_string());
    }
    if !fields.body.is_empty() {
        if gap {
            lines.push(String::new());
        }
        lines.extend(fields.body.split('\n').map(str::to_string));
    }
    if let Some(verdict) = &fields.verdict {
        if !fields.body.is_empty() {
            lines.push(String::new());
        }
        lines.push(VERDICT_HEADING.to_string());
        let mut verdict_meta = Vec::new();
        if let Some(by) = &verdict.by {
            verdict_meta.push(format!("by: {by}"));
        }
        if let Some(checked) = &verdict.checked {
            verdict_meta.push(format!("checked: {checked}"));
        }
        if !verdict_meta.is_empty() {
            lines.push(verdict_meta.join(FIELD_SEPARATOR));
        } else if verdict
            .text
            .split('\n')
            .next()
            .is_some_and(|line| parse_verdict_meta(line).is_some())
        {
            // Text that reads like the `by:` line is kept apart from the heading.
            lines.push(String::new());
        }
        if !verdict.text.is_empty() {
            lines.extend(verdict.text.split('\n').map(str::to_string));
        }
    }
    let mut text = String::new();
    for line in lines {
        text.push_str(&line);
        text.push_str(eol);
    }
    text.push_str(tail);
    text
}

/// A note with these fields, whose text reads back as exactly these fields and as one whole
/// note (no `## ` line or unclosed fence in its content).
fn build_note(fields: &Fields, gap: bool, eol: &str, tail: &str) -> Result<Note, NoteEditError> {
    for gap in [gap, true] {
        let raw = generate(fields, gap, eol, tail);
        let split = split_notes(&raw);
        if split.starts != [0] || split.open_fence {
            continue;
        }
        let note = Note::parse(&raw);
        if note.fields == *fields {
            return Ok(note);
        }
    }
    Err(NoteEditError::NotRepresentable)
}

/// Which note an edit is for: its index, checked against the id and heading it had when the edit
/// was made, so an edit never lands on another note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteRef {
    pub index: usize,
    pub id: Option<String>,
    pub heading: String,
    /// FNV-1a of the note's exact text, so two notes with the same id and heading differ.
    pub(crate) fingerprint: u64,
}

fn fingerprint(raw: &str) -> u64 {
    raw.bytes().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// A note bongos adds at the end of the file. It gets the next id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewNote {
    /// Written as the `by:` field.
    pub author: String,
    pub heading: String,
    /// Written as the `file:` line (`file: pr` for [`NoteAnchor::Pr`]).
    pub anchor: NoteAnchor,
    /// At most [`SNIPPET_MAX_LINES`] lines, without line endings.
    pub snippet: Option<Vec<String>>,
    pub state: Option<NoteState>,
    pub body: String,
}

/// A change to a notes file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteEdit {
    Add(NewNote),
    SetBody {
        target: NoteRef,
        body: String,
    },
    /// Also gives the note the next id when it has none. A note without `by:` keeps none.
    SetState {
        target: NoteRef,
        state: NoteState,
    },
    SetAnchor {
        target: NoteRef,
        anchor: NoteAnchor,
    },
    Remove {
        target: NoteRef,
    },
}

/// Why an edit was refused; the file is unchanged.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NoteEditError {
    #[error("note {index} does not exist")]
    NoSuchNote { index: usize },
    #[error("note {index} is no longer the note the edit was made for")]
    TargetMismatch { index: usize },
    #[error("a snippet keeps at most {SNIPPET_MAX_LINES} lines")]
    SnippetTooLong,
    #[error("the note cannot be written so that it reads back the same")]
    NotRepresentable,
    #[error("the highest note id is the largest number, so there is no next id")]
    IdOverflow,
    #[error("the notes file ends inside an unclosed code fence")]
    OpenFence,
}

/// A notes file: the preamble, then the notes, each keeping its exact text until edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotesDoc {
    preamble: String,
    notes: Vec<Note>,
    line_ending: LineEnding,
    title: Option<PrKey>,
}

impl NotesDoc {
    /// Reads any text; never fails. `NotesDoc::parse(text).render() == text`.
    pub fn parse(text: &str) -> Self {
        let split = split_notes(text);
        let mut bounds = split.starts.clone();
        bounds.push(text.len());
        let preamble_end = split.starts.first().copied().unwrap_or(text.len());
        let notes = bounds
            .windows(2)
            .filter_map(|pair| match pair {
                [start, end] => text.get(*start..*end).map(Note::parse),
                _ => None,
            })
            .collect();
        NotesDoc {
            preamble: text.get(..preamble_end).unwrap_or_default().to_string(),
            notes,
            line_ending: LineEnding::detect(text),
            title: None,
        }
    }

    /// The pull request whose title line [`NoteEdit::Add`] writes when the file is empty.
    pub fn with_title(mut self, key: PrKey) -> Self {
        self.title = Some(key);
        self
    }

    pub fn title(&self) -> Option<&PrKey> {
        self.title.as_ref()
    }

    /// The text before the first note.
    pub fn preamble(&self) -> &str {
        &self.preamble
    }

    pub fn notes(&self) -> &[Note] {
        &self.notes
    }

    pub fn note(&self, index: usize) -> Option<&Note> {
        self.notes.get(index)
    }

    pub fn line_ending(&self) -> LineEnding {
        self.line_ending
    }

    /// No preamble and no notes (an empty file).
    pub fn is_empty(&self) -> bool {
        self.preamble.is_empty() && self.notes.is_empty()
    }

    /// The file's text: the preamble and each note's text, unchanged unless edited.
    pub fn render(&self) -> String {
        let mut text = self.preamble.clone();
        for note in &self.notes {
            text.push_str(&note.raw);
        }
        text
    }

    /// The byte range of a note in [`Self::render`]'s text (in the parsed text, until an edit).
    pub fn note_span(&self, index: usize) -> Option<Range<usize>> {
        let note = self.notes.get(index)?;
        let start = self.preamble.len()
            + self
                .notes
                .get(..index)?
                .iter()
                .map(|note| note.raw.len())
                .sum::<usize>();
        Some(start..start + note.raw.len())
    }

    /// The reference an edit of the note at `index` names.
    pub fn note_ref(&self, index: usize) -> Option<NoteRef> {
        let note = self.notes.get(index)?;
        Some(NoteRef {
            index,
            id: note.fields.id.clone(),
            heading: note.fields.heading.clone(),
            fingerprint: fingerprint(&note.raw),
        })
    }

    /// The id the next note bongos writes gets: `n<k>`, `k` one above the highest `n<digits>` id
    /// in the file (other ids are ignored), `n1` when there is none. Fails with
    /// [`NoteEditError::IdOverflow`] when the highest id is `u64::MAX`.
    pub fn next_id(&self) -> Result<String, NoteEditError> {
        let highest = self
            .notes
            .iter()
            .filter_map(|note| note.fields.id.as_deref())
            .filter_map(|id| {
                let digits = id.strip_prefix('n')?;
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                digits.parse::<u64>().ok()
            })
            .max()
            .unwrap_or(0);
        let next = highest.checked_add(1).ok_or(NoteEditError::IdOverflow)?;
        Ok(format!("n{next}"))
    }

    /// Applies an edit; on an error the file is unchanged. Only the touched note's bytes change,
    /// except that [`NoteEdit::Add`] may end the previous text with a line break and a blank line
    /// before the new note.
    pub fn apply(&mut self, edit: NoteEdit) -> Result<(), NoteEditError> {
        match edit {
            NoteEdit::Add(new) => self.add(new),
            NoteEdit::SetBody { target, body } => {
                self.change(&target, |fields| fields.body = normalize_block(&body))
            }
            NoteEdit::SetState { target, state } => {
                let id = self.next_id()?;
                self.change(&target, |fields| {
                    fields.id.get_or_insert(id);
                    fields.state = Some(state);
                })
            }
            NoteEdit::SetAnchor { target, anchor } => {
                self.change(&target, |fields| fields.file = Some(anchor))
            }
            NoteEdit::Remove { target } => {
                let index = self.check(&target)?;
                self.notes.remove(index);
                Ok(())
            }
        }
    }

    fn check(&self, target: &NoteRef) -> Result<usize, NoteEditError> {
        let note = self
            .notes
            .get(target.index)
            .ok_or(NoteEditError::NoSuchNote {
                index: target.index,
            })?;
        if note.fields.id != target.id
            || note.fields.heading != target.heading
            || fingerprint(&note.raw) != target.fingerprint
        {
            return Err(NoteEditError::TargetMismatch {
                index: target.index,
            });
        }
        Ok(target.index)
    }

    fn change(
        &mut self,
        target: &NoteRef,
        change: impl FnOnce(&mut Fields),
    ) -> Result<(), NoteEditError> {
        let index = self.check(target)?;
        let eol = self.line_ending.as_str();
        let slot = self
            .notes
            .get_mut(index)
            .ok_or(NoteEditError::NoSuchNote { index })?;
        let mut fields = slot.fields.clone();
        change(&mut fields);
        let note = build_note(&fields, slot.gap, eol, trailing_blank_lines(&slot.raw))?;
        *slot = note;
        Ok(())
    }

    fn add(&mut self, new: NewNote) -> Result<(), NoteEditError> {
        if new
            .snippet
            .as_ref()
            .is_some_and(|snippet| snippet.len() > SNIPPET_MAX_LINES)
        {
            return Err(NoteEditError::SnippetTooLong);
        }
        if split_notes(&self.render()).open_fence {
            return Err(NoteEditError::OpenFence);
        }
        let gap = new.snippet.is_some();
        let fields = Fields {
            heading: new.heading,
            file: Some(new.anchor),
            id: Some(self.next_id()?),
            by: Some(new.author),
            state: new.state,
            snippet: new.snippet,
            body: normalize_block(&new.body),
            verdict: None,
        };
        let eol = self.line_ending.as_str();
        let note = build_note(&fields, gap, eol, "")?;
        if self.is_empty() {
            if let Some(key) = &self.title {
                self.preamble = format!("{}{eol}{eol}", title_line(key));
            }
        } else {
            let last = match self.notes.last_mut() {
                Some(note) => &mut note.raw,
                None => &mut self.preamble,
            };
            if !last.ends_with('\n') {
                last.push_str(eol);
            }
            if !ends_with_blank_line(last) {
                last.push_str(eol);
            }
        }
        self.notes.push(note);
        Ok(())
    }
}

/// Parses `text`, applies one edit and returns the new text. `title` is written at the top when
/// the text is empty.
pub fn edit_notes_text(
    text: &str,
    title: Option<&PrKey>,
    edit: NoteEdit,
) -> Result<String, NoteEditError> {
    let mut doc = NotesDoc::parse(text);
    if let Some(key) = title {
        doc = doc.with_title(key.clone());
    }
    doc.apply(edit)?;
    Ok(doc.render())
}
