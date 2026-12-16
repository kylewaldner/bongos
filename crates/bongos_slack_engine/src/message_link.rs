//! A Slack message link (`https://<workspace>/archives/<channel>/p<ts>`) as the conversation,
//! message and thread it names. Parsing fetches nothing.

use bongos_slack_model::types::{ConversationId, Ts};

/// The conversation, message and thread a message link points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageLink {
    pub conversation: ConversationId,
    pub ts: Ts,
    pub thread_ts: Option<Ts>,
}

impl MessageLink {
    /// Parses `https://<workspace>/archives/<channel>/p<ts without the dot>[?thread_ts=..]`.
    /// Nothing is fetched; the link only names a message.
    pub fn parse(link: &str) -> Option<Self> {
        let url = url::Url::parse(link.trim()).ok()?;
        let mut parts = url.path_segments()?;
        if parts.next()? != "archives" {
            return None;
        }
        let conversation = ConversationId::parse(parts.next()?).ok()?;
        let compact = parts.next()?.strip_prefix('p')?;
        if compact.len() <= 6 || !compact.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        let (seconds, fraction) = compact.split_at(compact.len() - 6);
        let ts = Ts::parse(&format!("{seconds}.{fraction}")).ok()?;
        let thread_ts = url
            .query_pairs()
            .find(|(key, _)| key == "thread_ts")
            .and_then(|(_, value)| Ts::parse(&value).ok());
        Some(Self {
            conversation,
            ts,
            thread_ts,
        })
    }

    /// The thread the link points into: its thread, else the message itself.
    pub fn thread(&self) -> Ts {
        self.thread_ts.clone().unwrap_or_else(|| self.ts.clone())
    }
}
