use serde::{Deserialize, Serialize};

/// Where an event came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Source {
    Inbox,
    LaneGates,
    Runs,
}

/// What a notification opens when the user clicks it.
///
/// Ids (inbox item names, run and node ids) must be non-empty. [`Target::url`]
/// still returns a string for an empty id, but [`Target::from_url`] rejects
/// it, so such a target does not round trip.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    InboxItem(String),
    Inbox,
    Gate {
        run: String,
        node: String,
    },
    Lanes,
    Run(String),
    /// A hosted-window need, by its need key.
    HostedNeed(String),
}

/// A thing that happened and may deserve a notification.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub source: Source,
    pub kind: Option<String>,
    pub title: String,
    pub body: String,
    pub target: Option<Target>,
    pub key: String,
}

const URL_PREFIX: &str = "bongos://notification/";

impl Target {
    /// The `bongos://notification/...` URL for this target.
    pub fn url(&self) -> String {
        match self {
            Target::InboxItem(name) => format!("{URL_PREFIX}inbox-item/{}", encode(name)),
            Target::Inbox => format!("{URL_PREFIX}inbox"),
            Target::Gate { run, node } => {
                format!("{URL_PREFIX}gate/{}/{}", encode(run), encode(node))
            }
            Target::Lanes => format!("{URL_PREFIX}lanes"),
            Target::Run(run) => format!("{URL_PREFIX}run/{}", encode(run)),
            Target::HostedNeed(key) => format!("{URL_PREFIX}hosted-need/{}", encode(key)),
        }
    }

    /// Parse a URL made by [`Target::url`]. Anything else is `None`.
    pub fn from_url(url: &str) -> Option<Target> {
        let rest = url.strip_prefix(URL_PREFIX)?;
        let segments: Vec<&str> = rest.split('/').collect();
        let (kind, ids) = segments.split_first()?;
        let ids = ids
            .iter()
            .map(|segment| decode(segment))
            .collect::<Option<Vec<String>>>()?;
        match (*kind, ids.as_slice()) {
            ("inbox-item", [name]) => Some(Target::InboxItem(name.clone())),
            ("inbox", []) => Some(Target::Inbox),
            ("gate", [run, node]) => Some(Target::Gate {
                run: run.clone(),
                node: node.clone(),
            }),
            ("lanes", []) => Some(Target::Lanes),
            ("run", [run]) => Some(Target::Run(run.clone())),
            ("hosted-need", [key]) => Some(Target::HostedNeed(key.clone())),
            _ => None,
        }
    }
}

fn is_unreserved(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~')
}

fn encode(text: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(text.len());
    for &byte in text.as_bytes() {
        if is_unreserved(byte) {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 0x0f)] as char);
        }
    }
    out
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decode one percent-encoded segment. Empty, malformed or non-UTF-8 is `None`.
fn decode(segment: &str) -> Option<String> {
    if segment.is_empty() {
        return None;
    }
    let bytes = segment.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_value(*bytes.get(index + 1)?)?;
            let low = hex_value(*bytes.get(index + 2)?)?;
            out.push(high << 4 | low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The dedupe key of a run's outcome, shared by every source that reports it so one finished or
/// failed run notifies once.
pub fn run_key(run: &str, failed: bool) -> String {
    let outcome = if failed { "failed" } else { "finished" };
    format!("run:{run}:{outcome}")
}

#[cfg(test)]
#[path = "event_tests.rs"]
mod tests;
