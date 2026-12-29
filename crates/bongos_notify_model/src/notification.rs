use std::sync::LazyLock;

use bongos_redact::Redactor;

use crate::event::{Event, Source, Target};

const TITLE_LIMIT: usize = 60;
const BODY_LIMIT: usize = 120;
const DEFAULT_TITLE: &str = "bongos";
const HIDDEN: &str = "[hidden]";

static REDACTOR: LazyLock<Redactor> =
    LazyLock::new(|| Redactor::default().with_marker(HIDDEN).with_heuristics());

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
    let redacted = REDACTOR.redact_str(line.trim());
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

#[cfg(test)]
#[path = "notification_tests.rs"]
mod tests;
