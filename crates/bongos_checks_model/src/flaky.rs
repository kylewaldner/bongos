//! The flaky test registry: the file `checks/flaky.toml` (relative to `definitions/`) that names
//! the tests known to fail without a cause in the code, and the signature of a test. Parsing keeps
//! the line of every entry so a problem can be shown where it is.

use std::collections::BTreeSet;

use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use toml::Spanned;

use crate::decl::{Finding, line_of};

/// The registry file, relative to `definitions/`.
pub const REGISTRY_PATH: &str = "checks/flaky.toml";
const REGISTRY_FILE: &str = REGISTRY_PATH;

const TOP_KEYS: &[&str] = &["version", "registry", "test"];
const REGISTRY_KEYS: &[&str] = &["queue"];
const ENTRY_KEYS: &[&str] = &["check", "key", "group", "first_seen", "evidence", "item"];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Registry {
    pub queue: String,
    pub tests: Vec<Entry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Entry {
    pub check: String,
    pub key: String,
    pub group: Option<String>,
    pub first_seen: Option<String>,
    pub evidence: Vec<String>,
    pub item: Option<String>,
    /// The line of the entry's table in the file.
    pub line: usize,
}

impl Registry {
    /// The entry for exactly this check and key: byte-equal, with no trimming, case folding,
    /// prefix match or other normalization.
    pub fn lookup(&self, check: &str, key: &str) -> Option<&Entry> {
        self.tests
            .iter()
            .find(|entry| entry.check == check && entry.key == key)
    }
}

/// `"flaky-"` and the first 16 hex digits of the SHA-256 of `check`, a 0 byte and `key`.
pub fn signature(check: &str, key: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(check.as_bytes());
    hasher.update([0u8]);
    hasher.update(key.as_bytes());
    let digest = hasher.finalize();
    let mut out = String::from("flaky-");
    for byte in digest.iter().take(8) {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[derive(Deserialize)]
struct Raw {
    version: Option<i64>,
    registry: Option<Spanned<toml::Table>>,
    #[serde(default)]
    test: Vec<Spanned<toml::Table>>,
}

fn error(line: usize, message: impl Into<String>) -> Finding {
    Finding::error(REGISTRY_FILE, Some(line), None, message)
}

/// The line of `key` in the text from `start` on, or the line of `start`.
fn key_line(text: &str, start: usize, key: &str) -> usize {
    let start = start.min(text.len());
    let mut offset = start;
    for line in text[start..].split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(rest) = trimmed.strip_prefix(key)
            && rest.trim_start().starts_with('=')
        {
            return line_of(text, offset);
        }
        offset += line.len();
    }
    line_of(text, start)
}

/// Parses the text of the registry file. A file that is not TOML gives an empty registry and one
/// finding; other problems give findings and keep what is valid.
pub fn parse(text: &str) -> (Registry, Vec<Finding>) {
    let raw: Raw = match toml::from_str(text) {
        Ok(raw) => raw,
        Err(err) => {
            let line = err.span().map_or(1, |span| line_of(text, span.start));
            return (
                Registry::default(),
                vec![error(line, err.message().to_string())],
            );
        }
    };
    let mut findings = Vec::new();
    let mut registry = Registry::default();

    if let Ok(top) = toml::from_str::<toml::Table>(text) {
        for key in top.keys().filter(|k| !TOP_KEYS.contains(&k.as_str())) {
            findings.push(error(
                key_line(text, 0, key),
                format!("unknown key `{key}`"),
            ));
        }
    }
    if raw.version != Some(1) {
        let line = key_line(text, 0, "version");
        let found = raw.version.map_or("none".to_string(), |v| v.to_string());
        findings.push(error(line, format!("version must be 1, found {found}")));
    }
    match &raw.registry {
        Some(spanned) => {
            let line = line_of(text, spanned.span().start);
            for key in spanned
                .get_ref()
                .keys()
                .filter(|k| !REGISTRY_KEYS.contains(&k.as_str()))
            {
                findings.push(error(
                    key_line(text, spanned.span().start, key),
                    format!("unknown key `{key}` in [registry]"),
                ));
            }
            match spanned.get_ref().get("queue").and_then(|v| v.as_str()) {
                Some(queue) if !queue.is_empty() => registry.queue = queue.to_string(),
                _ => findings.push(error(line, "[registry] needs a queue")),
            }
        }
        None => findings.push(error(1, "missing [registry] queue")),
    }

    let mut seen = BTreeSet::new();
    for spanned in &raw.test {
        let start = spanned.span().start;
        let line = line_of(text, start);
        let table = spanned.get_ref();
        let mut ok = true;
        for key in table.keys().filter(|k| !ENTRY_KEYS.contains(&k.as_str())) {
            findings.push(error(
                key_line(text, start, key),
                format!("unknown key `{key}` in [[test]]"),
            ));
            ok = false;
        }
        let string = |name: &str, findings: &mut Vec<Finding>, ok: &mut bool| match table.get(name)
        {
            None => None,
            Some(value) => match value.as_str() {
                Some(s) => Some(s.to_string()),
                None => {
                    findings.push(error(
                        key_line(text, start, name),
                        format!("`{name}` must be a string"),
                    ));
                    *ok = false;
                    None
                }
            },
        };
        let check = string("check", &mut findings, &mut ok);
        let key = string("key", &mut findings, &mut ok);
        let group = string("group", &mut findings, &mut ok);
        let first_seen = string("first_seen", &mut findings, &mut ok);
        let item = string("item", &mut findings, &mut ok);
        let mut evidence = Vec::new();
        match table.get("evidence") {
            None => {}
            Some(toml::Value::Array(values)) => {
                for value in values {
                    match value.as_str() {
                        Some(s) => evidence.push(s.to_string()),
                        None => {
                            findings.push(error(
                                key_line(text, start, "evidence"),
                                "`evidence` must be an array of strings",
                            ));
                            ok = false;
                            break;
                        }
                    }
                }
            }
            Some(_) => {
                findings.push(error(
                    key_line(text, start, "evidence"),
                    "`evidence` must be an array of strings",
                ));
                ok = false;
            }
        }
        for (name, value) in [("check", &check), ("key", &key)] {
            match value {
                None if table.get(name).is_none() => {
                    findings.push(error(line, format!("[[test]] needs a `{name}`")));
                    ok = false;
                }
                Some(v) if v.is_empty() => {
                    findings.push(error(
                        key_line(text, start, name),
                        format!("`{name}` is empty"),
                    ));
                    ok = false;
                }
                Some(v) if v.contains('\n') || v.contains('\r') => {
                    findings.push(error(
                        key_line(text, start, name),
                        format!("`{name}` contains a line break"),
                    ));
                    ok = false;
                }
                _ => {}
            }
        }
        let (Some(check), Some(key)) = (check, key) else {
            continue;
        };
        if !ok {
            continue;
        }
        if !seen.insert((check.clone(), key.clone())) {
            findings.push(error(
                line,
                format!("duplicate entry for check `{check}` and key `{key}`"),
            ));
            continue;
        }
        registry.tests.push(Entry {
            check,
            key,
            group,
            first_seen,
            evidence,
            item,
            line,
        });
    }
    (registry, findings)
}
