//! The notes file of a workflow: `healing/<workflow>.md`. Pure text in, pure text out; no model
//! writes it.
//!
//! ```markdown
//! # Healing notes: <workflow>
//!
//! ## State of the running instance
//! <one short block, rewritten by every heal>
//!
//! ## Keys
//! - `<key>`: 3 times, runs <id>, <id>, <id>; last <date>
//!
//! ## Entries
//! ### <date> heal <id>, key `<key>`, <outcome>
//! - Seen: <triage cause>; evidence <pointers>
//! - Tried: round 1 <summary> (review: <findings that sent it back>); round 2 ...
//! - Worked: <final summary>
//! - Suspicions: <list>
//!
//! ## Lessons
//! - <one line per compacted entry: key, cause, what worked>
//! ```
//!
//! [`parse`] keeps what a person wrote: unknown text of each section, lines of an entry it does
//! not know, headings it does not know and any text outside the known sections. [`append`] adds
//! one entry and rewrites the two generated blocks (state and keys). [`compact`] moves the
//! oldest entries into Lessons, one line each. [`render`] is deterministic, and `parse` of its
//! output gives the same notes back (a field is one line: line breaks become spaces, backticks in
//! a key become quotes).

use crate::heal_run::{FixResult, HealEnding, ReviewResult};
use crate::triage::Triage;

const STATE_HEADING: &str = "## State of the running instance";
const KEYS_HEADING: &str = "## Keys";
const ENTRIES_HEADING: &str = "## Entries";
const LESSONS_HEADING: &str = "## Lessons";
const TITLE: &str = "# Healing notes:";

/// One round of a heal's fix: what was tried and the review findings that sent it back.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TriedRound {
    pub summary: String,
    pub review: Vec<String>,
}

/// One heal, as an entry of the file.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NotesEntry {
    pub date: String,
    pub heal_id: String,
    pub key: String,
    /// How the heal ended (`healed`, `proposal`, `escalated`, `refused`, ...).
    pub outcome: String,
    /// The triage cause.
    pub seen: String,
    pub evidence: Vec<String>,
    pub tried: Vec<TriedRound>,
    pub worked: Option<String>,
    pub did_not_work: Option<String>,
    pub suspicions: Vec<String>,
    /// Lines of the entry that a person wrote.
    pub extra: Vec<String>,
}

/// A line of the Keys block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyRow {
    pub key: String,
    pub times: u32,
    pub runs: Vec<String>,
    pub last: String,
}

/// What stands under `## Entries`: an entry, or text under a `###` heading this module does not
/// know (kept whole; compaction leaves it alone).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stored {
    Entry(NotesEntry),
    Foreign(Vec<String>),
}

/// A section this module does not know.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OtherSection {
    pub heading: String,
    pub lines: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Notes {
    pub workflow: String,
    /// Text outside the known sections that comes before them.
    pub head: Vec<String>,
    pub state: Vec<String>,
    pub keys: Vec<KeyRow>,
    /// Lines of the Keys section that are not key rows.
    pub keys_extra: Vec<String>,
    /// Text under `## Entries` before the first entry.
    pub entries_head: Vec<String>,
    /// Oldest first.
    pub entries: Vec<Stored>,
    pub lessons: Vec<String>,
    /// Sections this module does not know, rendered after Lessons.
    pub other: Vec<OtherSection>,
}

#[derive(Clone, Copy)]
enum Place {
    Head,
    State,
    Keys,
    Entries,
    Lessons,
    Other,
}

fn trim_blank_edges(lines: &mut Vec<String>) {
    while lines.last().is_some_and(|line| line.is_empty()) {
        lines.pop();
    }
    let leading = lines.iter().take_while(|line| line.is_empty()).count();
    lines.drain(..leading);
}

/// Reads a notes file. `workflow` names the workflow when the text has no title (an absent file
/// is the empty text).
pub fn parse(text: &str, workflow: &str) -> Notes {
    let mut notes = Notes {
        workflow: workflow.to_string(),
        ..Notes::default()
    };
    let mut place = Place::Head;
    let mut title_seen = false;
    let mut keys_lines: Vec<String> = Vec::new();
    let mut blocks: Vec<Vec<String>> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim_end();
        if line.starts_with("## ") || line == "##" {
            place = match line.trim() {
                STATE_HEADING => Place::State,
                KEYS_HEADING => Place::Keys,
                ENTRIES_HEADING => Place::Entries,
                LESSONS_HEADING => Place::Lessons,
                other => {
                    notes.other.push(OtherSection {
                        heading: other.to_string(),
                        lines: Vec::new(),
                    });
                    Place::Other
                }
            };
            continue;
        }
        match place {
            Place::Head => {
                if !title_seen && let Some(name) = line.strip_prefix(TITLE) {
                    title_seen = true;
                    let name = name.trim();
                    if !name.is_empty() {
                        notes.workflow = name.to_string();
                    }
                } else {
                    notes.head.push(line.to_string());
                }
            }
            Place::State => notes.state.push(line.to_string()),
            Place::Keys => keys_lines.push(line.to_string()),
            Place::Entries => {
                if line.starts_with("### ") {
                    blocks.push(vec![line.to_string()]);
                } else if let Some(block) = blocks.last_mut() {
                    block.push(line.to_string());
                } else {
                    notes.entries_head.push(line.to_string());
                }
            }
            Place::Lessons => notes.lessons.push(line.to_string()),
            Place::Other => {
                if let Some(section) = notes.other.last_mut() {
                    section.lines.push(line.to_string());
                }
            }
        }
    }
    trim_blank_edges(&mut notes.head);
    trim_blank_edges(&mut notes.state);
    trim_blank_edges(&mut notes.entries_head);
    trim_blank_edges(&mut notes.lessons);
    for section in &mut notes.other {
        trim_blank_edges(&mut section.lines);
    }
    for line in keys_lines.into_iter().filter(|line| !line.is_empty()) {
        match parse_key_row(&line) {
            Some(row) => notes.keys.push(row),
            None => notes.keys_extra.push(line),
        }
    }
    for mut block in blocks {
        trim_blank_edges(&mut block);
        notes.entries.push(match parse_entry(&block) {
            Some(entry) => Stored::Entry(entry),
            None => Stored::Foreign(block),
        });
    }
    notes
}

fn parse_key_row(line: &str) -> Option<KeyRow> {
    let rest = line.strip_prefix("- `")?;
    let (key, rest) = rest.split_once("`: ")?;
    let (left, last) = rest.split_once("; last ")?;
    let (count, runs) = match left.split_once(", runs ") {
        Some((count, runs)) => (count, runs.split(", ").map(str::to_string).collect()),
        None => (left, Vec::new()),
    };
    let times = count
        .strip_suffix(" times")
        .or_else(|| count.strip_suffix(" time"))?
        .parse()
        .ok()?;
    Some(KeyRow {
        key: key.to_string(),
        times,
        runs,
        last: last.to_string(),
    })
}

fn parse_entry(block: &[String]) -> Option<NotesEntry> {
    let head = block.first()?.strip_prefix("### ")?;
    let (date, rest) = head.split_once(' ')?;
    let rest = rest.strip_prefix("heal ")?;
    let (heal_id, rest) = rest.split_once(", key `")?;
    let (key, rest) = rest.split_once('`')?;
    let outcome = match rest {
        "" => "",
        _ => rest.strip_prefix(", ")?,
    };
    let mut entry = NotesEntry {
        date: date.to_string(),
        heal_id: heal_id.to_string(),
        key: key.to_string(),
        outcome: outcome.to_string(),
        ..NotesEntry::default()
    };
    let (mut seen, mut tried, mut result, mut suspicions) = (false, false, false, false);
    for line in &block[1..] {
        let field = |prefix: &str| line.strip_prefix(prefix).map(str::trim);
        if let (Some(text), false) = (field("- Seen:"), seen) {
            seen = true;
            match text.rsplit_once("; evidence ") {
                Some((cause, evidence)) => {
                    entry.seen = cause.to_string();
                    entry.evidence = evidence.split(", ").map(str::to_string).collect();
                }
                None => entry.seen = text.to_string(),
            }
        } else if let (false, Some(rounds)) = (tried, field("- Tried:").and_then(parse_rounds)) {
            tried = true;
            entry.tried = rounds;
        } else if let (Some(text), false) = (field("- Worked:"), result) {
            result = true;
            entry.worked = Some(text.to_string());
        } else if let (Some(text), false) = (field("- Did not work:"), result) {
            result = true;
            entry.did_not_work = Some(text.to_string());
        } else if let (Some(text), false) = (field("- Suspicions:"), suspicions) {
            suspicions = true;
            entry.suspicions = text.split("; ").map(str::to_string).collect();
        } else {
            entry.extra.push(line.clone());
        }
    }
    trim_blank_edges(&mut entry.extra);
    Some(entry)
}

fn parse_rounds(text: &str) -> Option<Vec<TriedRound>> {
    let mut rest = text;
    let mut rounds = Vec::new();
    for n in 1.. {
        rest = rest.strip_prefix(&format!("round {n} "))?;
        let next = format!("; round {} ", n + 1);
        let (piece, tail) = match rest.find(&next) {
            Some(at) => (&rest[..at], Some(&rest[at + 2..])),
            None => (rest, None),
        };
        let mut round = TriedRound {
            summary: piece.to_string(),
            review: Vec::new(),
        };
        if let Some(open) = piece.rfind(" (review: ")
            && let Some(inner) = piece[open + " (review: ".len()..].strip_suffix(')')
        {
            round.summary = piece[..open].to_string();
            round.review = inner.split("; ").map(str::to_string).collect();
        }
        rounds.push(round);
        match tail {
            Some(tail) => rest = tail,
            None => break,
        }
    }
    Some(rounds)
}

fn one_line(text: &str) -> String {
    text.split(['\n', '\r'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn join(items: &[String], separator: &str) -> String {
    items
        .iter()
        .map(|item| one_line(item))
        .collect::<Vec<_>>()
        .join(separator)
}

fn key_text(key: &str) -> String {
    one_line(key).replace('`', "'")
}

fn entry_lines(entry: &NotesEntry) -> Vec<String> {
    let mut head = format!(
        "### {} heal {}, key `{}`",
        one_line(&entry.date),
        one_line(&entry.heal_id),
        key_text(&entry.key)
    );
    if !entry.outcome.trim().is_empty() {
        head.push_str(&format!(", {}", one_line(&entry.outcome)));
    }
    let mut lines = vec![head];
    let mut seen = format!("- Seen: {}", one_line(&entry.seen));
    if !entry.evidence.is_empty() {
        seen.push_str(&format!("; evidence {}", join(&entry.evidence, ", ")));
    }
    lines.push(seen);
    if !entry.tried.is_empty() {
        let rounds = entry
            .tried
            .iter()
            .enumerate()
            .map(|(index, round)| {
                let summary = match one_line(&round.summary) {
                    summary if summary.is_empty() => "(no summary)".to_string(),
                    summary => summary,
                };
                let mut text = format!("round {} {summary}", index + 1);
                if !round.review.is_empty() {
                    text.push_str(&format!(" (review: {})", join(&round.review, "; ")));
                }
                text
            })
            .collect::<Vec<_>>()
            .join("; ");
        lines.push(format!("- Tried: {rounds}"));
    }
    if let Some(worked) = &entry.worked {
        lines.push(format!("- Worked: {}", one_line(worked)));
    } else if let Some(why) = &entry.did_not_work {
        lines.push(format!("- Did not work: {}", one_line(why)));
    }
    if !entry.suspicions.is_empty() {
        lines.push(format!("- Suspicions: {}", join(&entry.suspicions, "; ")));
    }
    lines.extend(entry.extra.iter().cloned());
    lines
}

fn key_line(row: &KeyRow) -> String {
    let unit = if row.times == 1 { "time" } else { "times" };
    let mut line = format!("- `{}`: {} {unit}", key_text(&row.key), row.times);
    if !row.runs.is_empty() {
        line.push_str(&format!(", runs {}", join(&row.runs, ", ")));
    }
    line.push_str(&format!("; last {}", one_line(&row.last)));
    line
}

fn push_section(lines: &mut Vec<String>, heading: &str, body: &[String]) {
    lines.push(String::new());
    lines.push(heading.to_string());
    lines.extend(body.iter().cloned());
}

/// The text of one entry, as the file holds it.
pub fn entry_text(entry: &NotesEntry) -> String {
    entry_lines(entry).join("\n")
}

/// The text of the file. Deterministic.
pub fn render(notes: &Notes) -> String {
    let mut lines = vec![format!("{TITLE} {}", one_line(&notes.workflow))];
    if !notes.head.is_empty() {
        lines.push(String::new());
        lines.extend(notes.head.iter().cloned());
    }
    push_section(&mut lines, STATE_HEADING, &notes.state);
    let mut keys: Vec<String> = notes.keys.iter().map(key_line).collect();
    keys.extend(notes.keys_extra.iter().cloned());
    push_section(&mut lines, KEYS_HEADING, &keys);
    let mut entries = notes.entries_head.clone();
    for stored in &notes.entries {
        if !entries.is_empty() {
            entries.push(String::new());
        }
        match stored {
            Stored::Entry(entry) => entries.extend(entry_lines(entry)),
            Stored::Foreign(block) => entries.extend(block.iter().cloned()),
        }
    }
    push_section(&mut lines, ENTRIES_HEADING, &entries);
    push_section(&mut lines, LESSONS_HEADING, &notes.lessons);
    for other in &notes.other {
        push_section(&mut lines, &other.heading, &other.lines);
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

/// Adds `entry` after the last one and rewrites the generated blocks: the state block becomes
/// `state` (or, with `None`, one line about this heal) and the key's row counts this heal, its
/// `run` (once) and its date. Nothing else changes.
pub fn append(notes: &Notes, entry: NotesEntry, run: &str, state: Option<&str>) -> Notes {
    let mut next = notes.clone();
    next.state = match state {
        Some(text) => {
            let mut lines: Vec<String> = text
                .lines()
                .map(|line| line.trim_end().to_string())
                .collect();
            trim_blank_edges(&mut lines);
            lines
        }
        None => vec![format!(
            "Last heal {} on {}: {}, key `{}`.",
            one_line(&entry.heal_id),
            one_line(&entry.date),
            if entry.outcome.trim().is_empty() {
                "no outcome"
            } else {
                entry.outcome.trim()
            },
            key_text(&entry.key)
        )],
    };
    let key = key_text(&entry.key);
    let run = one_line(run);
    let at = match next.keys.iter().position(|row| row.key == key) {
        Some(at) => at,
        None => {
            next.keys.push(KeyRow {
                key,
                times: 0,
                runs: Vec::new(),
                last: String::new(),
            });
            next.keys.len() - 1
        }
    };
    let row = &mut next.keys[at];
    row.times += 1;
    if !run.is_empty() && !row.runs.contains(&run) {
        row.runs.push(run);
    }
    row.last = one_line(&entry.date);
    next.entries.push(Stored::Entry(entry));
    next
}

fn lesson_line(entry: &NotesEntry) -> String {
    let mut line = format!("- `{}`: {}", key_text(&entry.key), one_line(&entry.seen));
    if let Some(worked) = &entry.worked {
        line.push_str(&format!("; worked: {}", one_line(worked)));
    } else if let Some(why) = &entry.did_not_work {
        line.push_str(&format!("; did not work: {}", one_line(why)));
    }
    let extra = join(&entry.extra, " ");
    if !extra.is_empty() {
        line.push_str(&format!(" (note: {extra})"));
    }
    line
}

/// Moves the oldest entries into Lessons, one line each (key, cause, what worked), until the
/// rendered file has at most `max_lines` lines or no entry is left to move. Text under a heading
/// this module does not know stays where it is.
pub fn compact(notes: &Notes, max_lines: usize) -> Notes {
    let mut next = notes.clone();
    while render(&next).lines().count() > max_lines {
        let Some(at) = next
            .entries
            .iter()
            .position(|stored| matches!(stored, Stored::Entry(_)))
        else {
            break;
        };
        if let Stored::Entry(entry) = next.entries.remove(at) {
            next.lessons.push(lesson_line(&entry));
        }
    }
    next
}

/// The rounds of a heal from what its fix and review nodes returned, oldest first: round `n`
/// is the `n`th fix summary with the findings of the `n`th review, when it has any.
pub fn rounds_from_results(fixes: &[FixResult], reviews: &[ReviewResult]) -> Vec<TriedRound> {
    fixes
        .iter()
        .enumerate()
        .map(|(index, fix)| TriedRound {
            summary: fix.summary.clone(),
            review: reviews
                .get(index)
                .map(|review| review.findings.clone())
                .unwrap_or_default(),
        })
        .collect()
}

/// The facts of a heal that reached triage.
pub struct HealRecord<'a> {
    pub date: &'a str,
    pub heal_id: &'a str,
    pub key: &'a str,
    /// How it ended, as the file says it (`healed`, `proposal`, `escalated`, `refused`,
    /// `recurring proposal`, ...).
    pub outcome: &'a str,
    pub triage: &'a Triage,
    pub rounds: Vec<TriedRound>,
    pub ending: &'a HealEnding,
}

/// The entry of a heal from its structured results. A landable ending worked (the last round's
/// summary); a proposal, an escalation or a refusal did not, and says why.
pub fn entry_from_heal(record: HealRecord<'_>) -> NotesEntry {
    let (worked, did_not_work) = match record.ending {
        HealEnding::Landable => (
            Some(
                record
                    .rounds
                    .last()
                    .map(|round| round.summary.clone())
                    .filter(|summary| !summary.trim().is_empty())
                    .unwrap_or_else(|| "the fix landed".to_string()),
            ),
            None,
        ),
        HealEnding::Proposal { why }
        | HealEnding::Escalated { why }
        | HealEnding::Refused { why } => (None, Some(why.clone())),
        HealEnding::Running => (None, None),
    };
    NotesEntry {
        date: record.date.to_string(),
        heal_id: record.heal_id.to_string(),
        key: record.key.to_string(),
        outcome: record.outcome.to_string(),
        seen: record.triage.cause.clone(),
        evidence: record.triage.evidence.clone(),
        tried: record.rounds,
        worked,
        did_not_work,
        suspicions: record.triage.suspicions.clone(),
        extra: Vec::new(),
    }
}
