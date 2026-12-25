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

/// First line, no control characters, secrets hidden, then truncated.
fn clean(raw: &str, limit: usize) -> String {
    let line = raw
        .split(['\n', '\r'])
        .find(|line| !line.trim().is_empty())
        .unwrap_or("");
    let line: String = line
        .chars()
        .filter_map(|c| match c {
            '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect();
    let redacted = redact_long_runs(&redact_tokens(line.trim()));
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
    if is_secret_assignment(word) {
        return HIDDEN.to_string();
    }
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

fn is_secret_assignment(word: &str) -> bool {
    let Some((name, _value)) = word.split_once('=') else {
        return false;
    };
    let name = name.trim_start_matches('-');
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return false;
    }
    let upper = name.to_ascii_uppercase();
    SECRET_NAME_PARTS.iter().any(|part| upper.contains(part))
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
