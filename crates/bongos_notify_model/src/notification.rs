use crate::event::{Event, Source, Target};

const TITLE_LIMIT: usize = 60;
const BODY_LIMIT: usize = 120;
const DEFAULT_TITLE: &str = "bongos";
const HIDDEN: &str = "[hidden]";

const SECRET_PREFIXES: [&str; 8] = [
    "ghp_",
    "gho_",
    "github_pat_",
    "glpat-",
    "sk-",
    "xoxb-",
    "xoxp-",
    "AKIA",
];
const SECRET_NAME_PARTS: [&str; 5] = ["TOKEN", "SECRET", "PASSWORD", "PASSWD", "KEY"];
const LONG_RUN: usize = 32;

/// What the user sees: short, single-line, with secret-looking text hidden.
/// Only [`Notification::from_event`] and [`Notification::test`] build one.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    source: Source,
    title: String,
    body: String,
    target: Option<Target>,
    sound: bool,
}

impl Notification {
    pub fn from_event(event: &Event, sound: bool) -> Notification {
        let mut title = clean(&event.title, TITLE_LIMIT);
        if title.is_empty() {
            title = DEFAULT_TITLE.to_string();
        }
        Notification {
            source: event.source,
            title,
            body: clean(&event.body, BODY_LIMIT),
            target: event.target.clone(),
            sound,
        }
    }

    /// The notification sent to check that delivery works.
    pub fn test() -> Notification {
        Notification {
            source: Source::Inbox,
            title: DEFAULT_TITLE.to_string(),
            body: "Test notification: notifications are working".to_string(),
            target: None,
            sound: false,
        }
    }

    pub fn source(&self) -> Source {
        self.source
    }

    pub fn title(&self) -> &str {
        &self.title
    }

    pub fn body(&self) -> &str {
        &self.body
    }

    pub fn target(&self) -> Option<&Target> {
        self.target.as_ref()
    }

    pub fn sound(&self) -> bool {
        self.sound
    }
}

/// Characters that are invisible or break lines in ways a terminal or
/// notification daemon may honor: Unicode format and separator characters.
pub(crate) fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{E0100}'..='\u{E01EF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{3164}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{FFA0}'
            |
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{034F}'
            | '\u{180B}'..='\u{180D}'
            | '\u{180F}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{2065}'
            | '\u{1BCA0}'..='\u{1BCA3}'
    )
}

/// First non-blank line, no control or invisible characters, secrets hidden,
/// then truncated. Characters are dropped first so they cannot split a secret
/// or fake a blank line.
fn clean(raw: &str, limit: usize) -> String {
    let stripped: String = raw
        .chars()
        .filter_map(|c| match c {
            '\n' | '\r' => Some(c),
            '\t' => Some(' '),
            c if c.is_control() || is_invisible(c) => None,
            c => Some(c),
        })
        .collect();
    let line = stripped
        .split(['\n', '\r'])
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    // Assignments go first, over the whole line, so a quoted value with spaces is hidden whole.
    let redacted = redact_long_runs(&redact_tokens(&redact_assignments(line.trim())));
    truncate(redacted.trim(), limit)
}

fn truncate(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut out: String = text.chars().take(limit.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn redact_tokens(text: &str) -> String {
    let mut words: Vec<String> = text
        .split(char::is_whitespace)
        .map(str::to_string)
        .collect();
    let mut index = 0;
    while index < words.len() {
        if words[index].eq_ignore_ascii_case("bearer") {
            let next = (index + 1..words.len()).find(|&i| !words[i].is_empty());
            if let Some(next) = next {
                words[index] = HIDDEN.to_string();
                words[next] = HIDDEN.to_string();
                index = next + 1;
                continue;
            }
        }
        words[index] = redact_word(&words[index]);
        index += 1;
    }
    words.join(" ")
}

fn redact_word(word: &str) -> String {
    let hit = SECRET_PREFIXES
        .iter()
        .flat_map(|prefix| word.match_indices(prefix).map(|(at, _)| at))
        .filter(|&at| {
            word[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_alphanumeric())
        })
        .min();
    match hit {
        Some(at) => format!("{}{HIDDEN}", &word[..at]),
        None => word.to_string(),
    }
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn is_value_end(c: char) -> bool {
    matches!(c, '&' | ',' | ';' | '"' | '\'' | '`')
}

fn is_secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase().replace('-', "_");
    SECRET_NAME_PARTS.iter().any(|part| upper.contains(part))
}

/// The length of a quoted value starting with its opening `quote`: up to its
/// closing quote (a backslash escapes the next character), then on through any
/// text glued after it, up to whitespace, `&`, `,` or `;`. An unclosed quote
/// runs to the end of the line.
fn quoted_value_len(rest: &str, quote: char) -> usize {
    let mut chars = rest.char_indices().skip(1);
    let mut closed_at = None;
    while let Some((at, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == quote {
            closed_at = Some(at + c.len_utf8());
            break;
        }
    }
    let Some(closed_at) = closed_at else {
        return rest.len();
    };
    let glued = rest[closed_at..]
        .find(|c: char| c.is_whitespace() || matches!(c, '&' | ',' | ';'))
        .unwrap_or(rest.len() - closed_at);
    closed_at + glued
}

/// For every `=` whose preceding name looks secret (`api_key`, `--api-key`,
/// `TOKEN`), replace the value after it with the hidden marker. The value
/// ends at `&`, `,`, `;`, a quote or whitespace; a quoted value (which may hold
/// spaces and escaped quotes) is hidden with its quotes and any text glued after
/// them ([`quoted_value_len`]).
fn redact_assignments(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut scan = 0;
    while let Some(offset) = line[scan..].find('=') {
        let eq = scan + offset;
        scan = eq + 1;
        let name_len: usize = line[copied..eq]
            .chars()
            .rev()
            .take_while(|&c| is_name_char(c))
            .map(char::len_utf8)
            .sum();
        if name_len == 0 || !is_secret_name(&line[eq - name_len..eq]) {
            continue;
        }
        let rest = &line[scan..];
        let value_len = match rest.chars().next() {
            Some(quote) if matches!(quote, '"' | '\'' | '`') => quoted_value_len(rest, quote),
            _ => rest
                .find(|c: char| c.is_whitespace() || is_value_end(c))
                .unwrap_or(rest.len()),
        };
        let value_end = scan + value_len;
        out.push_str(&line[copied..scan]);
        out.push_str(HIDDEN);
        copied = value_end;
        scan = value_end;
    }
    out.push_str(&line[copied..]);
    out
}

/// Hide any run of 32 or more base64 or hex characters (plus trailing `=`).
fn redact_long_runs(text: &str) -> String {
    let is_run_char = |c: char| c.is_ascii_alphanumeric() || c == '+' || c == '/';
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.chars().filter(|&c| c != '=').count() >= LONG_RUN {
            out.push_str(HIDDEN);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in text.chars() {
        if is_run_char(c) || (c == '=' && !run.is_empty()) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

#[cfg(test)]
#[path = "notification_tests.rs"]
mod tests;
