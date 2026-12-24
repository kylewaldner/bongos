use std::fmt;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use rand::Rng;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const ID_ALPHABET: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const ID_SUFFIX_LEN: usize = 6;
const TITLE_SCAN_LIMIT: usize = 64 * 1024;
const TITLE_MAX_CHARS: usize = 80;

/// A note's id, which is also its file stem. Generated ids start with the UTC
/// creation second, so ordering them as strings orders them by creation.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NoteId(String);

impl NoteId {
    pub fn new(now: DateTime<Utc>, rng: &mut impl Rng) -> NoteId {
        let mut id = now.format("%Y%m%d-%H%M%S-").to_string();
        for _ in 0..ID_SUFFIX_LEN {
            id.push(ID_ALPHABET[rng.random_range(0..ID_ALPHABET.len())] as char);
        }
        NoteId(id)
    }

    /// Accepts generated ids and any other file stem, so notes copied into the
    /// directory by hand still get an id.
    pub fn parse(text: &str) -> Option<NoteId> {
        if text.is_empty() || text.starts_with('.') || text.contains(['/', '\\', '\0']) {
            return None;
        }
        Some(NoteId(text.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for NoteId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for NoteId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for NoteId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        NoteId::parse(&text)
            .ok_or_else(|| serde::de::Error::custom(format!("invalid note id {text:?}")))
    }
}

pub fn title_of(text: &str) -> Option<String> {
    let mut end = text.len().min(TITLE_SCAN_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].lines().find_map(|line| {
        let title = line.trim().trim_start_matches('#').trim();
        if title.is_empty() {
            return None;
        }
        let mut chars = title.char_indices();
        match chars.nth(TITLE_MAX_CHARS) {
            Some((cut, _)) => Some(format!("{}…", &title[..cut])),
            None => Some(title.to_string()),
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NoteMeta {
    pub id: NoteId,
    /// The note's name; empty only for a note written without a name since the last open or
    /// reconcile, which names it.
    pub name: String,
    pub title: Option<String>,
    pub created: DateTime<Utc>,
    pub modified: DateTime<Utc>,
    pub opened: Option<DateTime<Utc>>,
}

pub trait ScratchClock: Send + Sync {
    fn now(&self) -> DateTime<Utc>;
}

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl ScratchClock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScratchDirs {
    pub root: PathBuf,
}

impl ScratchDirs {
    pub fn new(root: impl Into<PathBuf>) -> ScratchDirs {
        ScratchDirs { root: root.into() }
    }

    pub fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    pub fn note_path(&self, id: &NoteId) -> PathBuf {
        self.root.join(format!("{id}.md"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use rand::SeedableRng;
    use rand::rngs::StdRng;

    fn at(h: u32, m: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 3, 4, h, m, s).unwrap()
    }

    #[test]
    fn id_round_trip_and_order() {
        let mut rng = StdRng::seed_from_u64(7);
        let early = NoteId::new(at(9, 5, 1), &mut rng);
        let late = NoteId::new(at(10, 0, 0), &mut rng);
        let text = early.to_string();
        assert!(text.starts_with("20260304-090501-"));
        assert_eq!(text.len(), "20260304-090501-".len() + 6);
        assert!(text[16..].bytes().all(|b| ID_ALPHABET.contains(&b)));
        assert_eq!(NoteId::parse(&text), Some(early.clone()));
        let json = serde_json::to_string(&early).unwrap();
        assert_eq!(serde_json::from_str::<NoteId>(&json).unwrap(), early);
        assert!(early < late);
        assert_eq!(NoteId::parse("my notes").unwrap().as_str(), "my notes");
        assert_eq!(NoteId::parse(""), None);
        assert_eq!(NoteId::parse(".hidden"), None);
        assert_eq!(NoteId::parse("a/b"), None);
        assert_eq!(NoteId::parse("a\\b"), None);
    }

    #[test]
    fn ids_in_the_same_second_differ() {
        let mut rng = StdRng::seed_from_u64(42);
        let first = NoteId::new(at(12, 0, 0), &mut rng);
        let second = NoteId::new(at(12, 0, 0), &mut rng);
        assert_ne!(first, second);
    }

    #[test]
    fn title_skips_blank_lines_and_strips_hashes() {
        assert_eq!(
            title_of("\n   \n\t\n## Shopping list  \nmilk\n"),
            Some("Shopping list".to_string())
        );
        assert_eq!(title_of("###\n# \nreal"), Some("real".to_string()));
    }

    #[test]
    fn whitespace_only_text_has_no_title() {
        assert_eq!(title_of(""), None);
        assert_eq!(title_of(" \n\t\r\n   \n"), None);
    }

    #[test]
    fn title_cut_at_80_characters_on_char_boundary() {
        let long = "é".repeat(79) + "日本語";
        let title = title_of(&long).unwrap();
        assert_eq!(title, "é".repeat(79) + "日…");
        assert_eq!(title.chars().count(), 81);
        let exact = "日".repeat(80);
        assert_eq!(title_of(&exact), Some(exact.clone()));
    }
}
