//! Notes on boxes: the text operations of a box note, all pure (strings in, strings out). A note
//! starts with a `# <Title>` heading, then a header line that says which diagram and box it is
//! about, then the body the owner writes. Only the header line is ever rewritten.

use std::ops::Range;

use bongos_review_model::Clock;

/// Between the parts of a header line.
const SEPARATOR: &str = " \u{b7} ";

/// The header line of a box note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteHeader {
    /// The path of the diagram file.
    pub diagram: String,
    /// The id of the box.
    pub box_id: String,
    /// The bound code: path, first line and last line.
    pub code: Option<(String, u32, u32)>,
    /// The bound hunks, each as the text it was written as.
    pub hunks: Vec<String>,
}

impl NoteHeader {
    /// The header line, without a newline.
    pub fn render(&self) -> String {
        let mut line = format!("diagram: {}{SEPARATOR}box: {}", self.diagram, self.box_id);
        if let Some((path, start, end)) = &self.code {
            line.push_str(&format!("{SEPARATOR}code: {path}:{start}-{end}"));
        }
        if !self.hunks.is_empty() {
            line.push_str(&format!("{SEPARATOR}hunks: {}", self.hunks.join("; ")));
        }
        line
    }

    /// The header a line holds; `None` when the line is not a header.
    pub fn parse(line: &str) -> Option<NoteHeader> {
        let mut parts = line.split(SEPARATOR);
        let diagram = parts.next()?.strip_prefix("diagram: ")?.to_string();
        let box_id = parts.next()?.strip_prefix("box: ")?.to_string();
        if diagram.is_empty() || box_id.is_empty() {
            return None;
        }
        let mut code = None;
        let mut hunks = Vec::new();
        for part in parts {
            if let Some(rest) = part.strip_prefix("code: ") {
                if code.is_some() {
                    return None;
                }
                let (path, range) = rest.rsplit_once(':')?;
                let (start, end) = range.split_once('-')?;
                code = Some((path.to_string(), start.parse().ok()?, end.parse().ok()?));
            } else if let Some(rest) = part.strip_prefix("hunks: ") {
                if !hunks.is_empty() {
                    return None;
                }
                hunks = rest.split("; ").map(str::to_string).collect();
            } else {
                return None;
            }
        }
        Some(NoteHeader {
            diagram,
            box_id,
            code,
            hunks,
        })
    }
}

/// The lines of a text with the byte span of each, without its line ending (`\n` or `\r\n`).
fn lines_with_spans(text: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    let mut start = 0;
    text.split_inclusive('\n').map(move |raw| {
        let begin = start;
        start += raw.len();
        let line = raw.strip_suffix('\n').unwrap_or(raw);
        let line = line.strip_suffix('\r').unwrap_or(line);
        (begin..begin + line.len(), line)
    })
}

/// The byte span of the header line and the header: the first line after the `# ` title heading
/// (blank lines may come between), when it parses.
pub fn find_header(text: &str) -> Option<(Range<usize>, NoteHeader)> {
    let mut lines = lines_with_spans(text);
    let (_, title) = lines.next()?;
    if !title.starts_with("# ") {
        return None;
    }
    let (span, line) = lines.find(|(_, line)| !line.trim().is_empty())?;
    let header = NoteHeader::parse(line)?;
    Some((span, header))
}

/// The text with its header line replaced by `new`; every other byte is unchanged. `None` when
/// the text has no header; one is never invented.
pub fn rewrite_header(text: &str, new: &NoteHeader) -> Option<String> {
    let (span, _) = find_header(text)?;
    let before = text.get(..span.start)?;
    let after = text.get(span.end..)?;
    Some(format!("{before}{}{after}", new.render()))
}

/// A new note: the title heading and the header line.
pub fn new_note(title: &str, header: &NoteHeader) -> String {
    format!("# {title}\n{}\n", header.render())
}

/// The path of the note of a box in a diagram: `notes/<slug>/<box id>.md`.
pub fn note_path(slug: &str, box_id: &str) -> String {
    format!("notes/{slug}/{box_id}.md")
}

/// The UTC date of the clock as `YYYY-MM-DD`. A time before 1970 gives 1970-01-01.
pub fn civil_date(clock: &dyn Clock) -> String {
    let seconds = clock
        .now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|since| since.as_secs())
        .unwrap_or(0);
    let days = (seconds / 86_400) as i64;
    // Days since 1970-01-01 to a civil date (proleptic Gregorian).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// The text with a `## <date>` heading (`## <date> (agent)` for an agent) added at the end, after
/// one blank line, and an empty line for the cursor. Also the byte offset of the cursor. The old
/// text is a prefix of the new one, except that a missing final newline is added.
pub fn append_dated_heading(text: &str, clock: &dyn Clock, agent: bool) -> (String, usize) {
    let mut out = text.to_string();
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    let blank_already = out.is_empty() || out.ends_with("\n\n") || out.ends_with("\n\r\n");
    if !blank_already {
        out.push('\n');
    }
    out.push_str("## ");
    out.push_str(&civil_date(clock));
    if agent {
        out.push_str(" (agent)");
    }
    out.push('\n');
    let cursor = out.len();
    out.push('\n');
    (out, cursor)
}

/// The byte span and id of every `[[box-id]]` in the text. An id is not empty and holds no `[`,
/// `]` or newline.
pub fn box_links(text: &str) -> Vec<(Range<usize>, String)> {
    let bytes = text.as_bytes();
    let mut links = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes.get(at) == Some(&b'[') && bytes.get(at + 1) == Some(&b'[') {
            let id_start = at + 2;
            let mut end = id_start;
            while let Some(&byte) = bytes.get(end) {
                if matches!(byte, b'[' | b']' | b'\n') {
                    break;
                }
                end += 1;
            }
            let closed = bytes.get(end) == Some(&b']') && bytes.get(end + 1) == Some(&b']');
            if closed && end > id_start {
                if let Some(id) = text.get(id_start..end) {
                    links.push((at..end + 2, id.to_string()));
                    at = end + 2;
                    continue;
                }
            }
        }
        at += 1;
    }
    links
}

#[cfg(test)]
#[path = "notes_tests.rs"]
mod tests;
