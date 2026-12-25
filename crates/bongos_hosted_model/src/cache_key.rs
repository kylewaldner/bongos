//! The keys of keyed project caches, as pure functions of the files that enter them.
//!
//! A key is the cache's namespace, `bongos.<profile>.<cache>.`, followed by the first 32 hex
//! digits of the SHA-256 of its key lines: one `file <path> <git blob sha>` line per key file,
//! sorted and joined with newlines. Only paths and blob shas enter a key, never an environment
//! value, so the same tree gives the same key on every runner, in any order the files are listed.
//! A cache with `key_toolchain` commands (under the cache limits setting) adds one
//! `tool <command> <sha256 of its output>` line per command and names the toolchain in the key,
//! `<namespace>t<12 hex>.<32 hex>` ([`key_with_tools`]); with no command the key is as above.
//!
//! [`restore_list`] is the prefixes a restore tries when the exact key is missing, [`parse`] reads
//! a key back (and refuses every other shape, such as the older dash-joined keys), [`key_set`]
//! names the keys of one profile at once, and [`github_repo`] reads the GitHub repository a warm
//! run's key files come from.

use std::collections::BTreeMap;
use std::fmt;

use bongos_forge::RepoRef;
use bongos_project_profile_model::format::Cache;
use sha2::{Digest, Sha256};

/// The start of every key.
pub const KEY_PREFIX: &str = "bongos.";
/// The token at the start of a restore prefix that stands for the cache's own namespace.
pub const CACHE_TOKEN: &str = "{cache}";
/// How many hex digits of the hash a key keeps.
pub const KEY_HEX: usize = 32;
/// How many hex digits of the hash a key set keeps.
pub const KEY_SET_HEX: usize = 12;
/// The longest profile or cache name a key may hold.
const NAME_MAX: usize = 64;

/// Why a key cannot be computed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyError {
    /// A declared key file, or a `key_files_in` entry that is neither a file nor a folder
    /// holding a file, is absent from the tree.
    MissingFile { cache: String, file: String },
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            KeyError::MissingFile { cache, file } => write!(
                f,
                "cache `{cache}`: key file `{file}` is missing from the warm repository"
            ),
        }
    }
}

impl std::error::Error for KeyError {}

/// Whether a cache uses the keyed fields: a key folder, restore prefixes, a writer, a number
/// of versions kept or a budget.
pub fn is_keyed(cache: &Cache) -> bool {
    !cache.key_files_in.is_empty()
        || !cache.restore_prefixes.is_empty()
        || cache.writer.is_some()
        || cache.keep.is_some()
        || cache.budget.is_some()
}

/// `bongos.<profile>.<cache>.`
pub fn namespace(profile: &str, cache: &str) -> String {
    format!("{KEY_PREFIX}{profile}.{cache}.")
}

fn sha256_hex(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

/// The key of a cache from its key files, as `(path, git blob sha)` pairs in any order.
pub fn key<'a>(
    profile: &str,
    cache: &str,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> String {
    key_with_tools(profile, cache, files, &[])
}

/// The SHA-256 of a toolchain command's output, in hex.
pub fn output_sha(output: &[u8]) -> String {
    format!("{:x}", Sha256::digest(output))
}

/// The sorted `tool <command> <sha256>` lines of `tools`, as `(command, output sha)` pairs.
fn tool_lines(tools: &[(String, String)]) -> Vec<String> {
    let mut lines: Vec<String> = tools
        .iter()
        .map(|(command, sha)| format!("tool {command} {sha}"))
        .collect();
    lines.sort();
    lines
}

/// The part of a namespace that names a toolchain: `<namespace>t<12 hex>.`, the hex the first
/// [`KEY_SET_HEX`] digits of the SHA-256 of the tool lines joined with newlines. With no tool the
/// namespace alone.
pub fn toolchain_namespace(namespace: &str, tools: &[(String, String)]) -> String {
    if tools.is_empty() {
        return namespace.to_string();
    }
    let tag = sha256_hex(&tool_lines(tools).join("\n"));
    format!("{namespace}t{}.", &tag[..KEY_SET_HEX])
}

/// The key of a cache from its key files and the outputs of its `key_toolchain` commands, as
/// `(command, output sha)` pairs. The 32 hex digits hash the file lines alone and the tool lines
/// enter the toolchain tag, so the key is `<namespace>t<12 hex>.<32 hex>`
/// ([`toolchain_namespace`]) and the files part is the same as the key with no tool
/// ([`same_files_any_toolchain`]). With no tool it is [`key`].
pub fn key_with_tools<'a>(
    profile: &str,
    cache: &str,
    files: impl IntoIterator<Item = (&'a str, &'a str)>,
    tools: &[(String, String)],
) -> String {
    let mut lines: Vec<String> = files
        .into_iter()
        .map(|(path, blob)| format!("file {path} {blob}"))
        .collect();
    lines.sort();
    let hash = sha256_hex(&lines.join("\n"));
    format!(
        "{}{}",
        toolchain_namespace(&namespace(profile, cache), tools),
        &hash[..KEY_HEX]
    )
}

/// Whether `entry` is `key` (a key computed with no tool, `<namespace><32 hex>`) or the key of the
/// same files under some toolchain, `<namespace>t<12 hex>.<32 hex>`. The warm dispatcher reads
/// no toolchain, so this is how it finds the entry a warm run of any toolchain saved.
pub fn same_files_any_toolchain(namespace: &str, key: &str, entry: &str) -> bool {
    if entry == key {
        return true;
    }
    let (Some(files), Some(rest)) = (key.strip_prefix(namespace), entry.strip_prefix(namespace))
    else {
        return false;
    };
    let Some((tag, entry_files)) = rest.strip_prefix('t').and_then(|rest| rest.split_once('.'))
    else {
        return false;
    };
    tag.len() == KEY_SET_HEX
        && tag.bytes().all(|byte| byte.is_ascii_hexdigit())
        && entry_files == files
}

/// The restore prefixes narrowed to one toolchain: a prefix under the cache's `namespace` moves
/// under [`toolchain_namespace`], and any other prefix becomes that toolchain namespace, so neither
/// the exact key nor a fallback crosses toolchains. With no tool the list as given.
pub fn toolchain_restore(
    namespace: &str,
    restore: &[String],
    tools: &[(String, String)],
) -> Vec<String> {
    if tools.is_empty() {
        return restore.to_vec();
    }
    let own = toolchain_namespace(namespace, tools);
    let mut out: Vec<String> = Vec::new();
    for prefix in restore {
        let narrowed = match prefix.strip_prefix(namespace) {
            Some(rest) => format!("{own}{rest}"),
            None => own.clone(),
        };
        if !out.contains(&narrowed) {
            out.push(narrowed);
        }
    }
    if out.is_empty() {
        out.push(own);
    }
    out
}

/// The key of `cache` from a tree's blob shas by path: every `key_files` entry must be in
/// `blobs`, and every `key_files_in` entry must name a file of it (that file enters the key) or a
/// folder holding at least one file of it (every file under it enters the key).
pub fn cache_key(
    profile: &str,
    cache: &Cache,
    blobs: &BTreeMap<String, String>,
) -> Result<String, KeyError> {
    cache_key_with_tools(profile, cache, blobs, &[])
}

/// [`cache_key`] with the outputs of the cache's `key_toolchain` commands ([`key_with_tools`]).
pub fn cache_key_with_tools(
    profile: &str,
    cache: &Cache,
    blobs: &BTreeMap<String, String>,
    tools: &[(String, String)],
) -> Result<String, KeyError> {
    Ok(key_with_tools(
        profile,
        &cache.name,
        key_files(cache, blobs)?,
        tools,
    ))
}

/// The key files of `cache` in a tree, by path, as [`cache_key`] reads them.
pub fn key_files<'a>(
    cache: &Cache,
    blobs: &'a BTreeMap<String, String>,
) -> Result<BTreeMap<&'a str, &'a str>, KeyError> {
    let missing = |file: &str| KeyError::MissingFile {
        cache: cache.name.clone(),
        file: file.to_string(),
    };
    let mut files: BTreeMap<&str, &str> = BTreeMap::new();
    for file in &cache.key_files {
        let (file, blob) = blobs.get_key_value(file).ok_or_else(|| missing(file))?;
        files.insert(file, blob);
    }
    for folder in &cache.key_files_in {
        let path = folder.trim_end_matches('/');
        let mut found = false;
        // An entry that names one file of the tree is that file.
        if let Some((path, blob)) = blobs.get_key_value(path) {
            found = true;
            files.insert(path, blob);
        }
        let inside = format!("{path}/");
        for (path, blob) in blobs.range(inside.clone()..) {
            if !path.starts_with(&inside) {
                break;
            }
            found = true;
            files.insert(path, blob);
        }
        if !found {
            return Err(missing(folder));
        }
    }
    Ok(files)
}

/// The prefixes a restore tries, in order: `restore_prefixes` with a leading `{cache}` expanded
/// to the cache's namespace, or the namespace alone when none is declared.
pub fn restore_list(profile: &str, cache: &Cache) -> Vec<String> {
    let own = namespace(profile, &cache.name);
    if cache.restore_prefixes.is_empty() {
        return vec![own];
    }
    cache
        .restore_prefixes
        .iter()
        .map(|prefix| match prefix.strip_prefix(CACHE_TOKEN) {
            Some(rest) => format!("{own}{rest}"),
            None => prefix.clone(),
        })
        .collect()
}

fn is_name(part: &str) -> bool {
    (1..=NAME_MAX).contains(&part.len())
        && part
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn is_hex(text: &str, len: usize) -> bool {
    text.len() == len
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reads a key back into `(profile, cache, hash)`. Only `bongos.<profile>.<cache>.<32 hex>`
/// with names of `[a-z0-9-]`, 1 to 64 characters, is a key, and so is the same with a toolchain
/// part `t<12 hex>.` before the hash ([`key_with_tools`]).
pub fn parse(key: &str) -> Option<(&str, &str, &str)> {
    let rest = key.strip_prefix(KEY_PREFIX)?;
    let mut parts = rest.split('.');
    let profile = parts.next()?;
    let cache = parts.next()?;
    let mut hash = parts.next()?;
    if let Some(tag) = hash.strip_prefix('t')
        && is_hex(tag, KEY_SET_HEX)
    {
        hash = parts.next()?;
    }
    if parts.next().is_some() || !is_name(profile) || !is_name(cache) {
        return None;
    }
    is_hex(hash, KEY_HEX).then_some((profile, cache, hash))
}

/// The name of the keys of every keyed cache of one profile at once: the first 12 hex digits
/// of the SHA-256 of the sorted keys, joined with newlines.
pub fn key_set<S: AsRef<str>>(keys: &[S]) -> String {
    let mut keys: Vec<&str> = keys.iter().map(AsRef::as_ref).collect();
    keys.sort_unstable();
    sha256_hex(&keys.join("\n"))[..KEY_SET_HEX].to_string()
}

/// The GitHub repository of a clone URL: `https://github.com/<o>/<n>`,
/// `ssh://git@github.com/<o>/<n>` or `git@github.com:<o>/<n>`, each with an optional `.git`.
/// Any other host, a bare path or extra path segments give `None`.
pub fn github_repo(url: &str) -> Option<RepoRef> {
    let slug = [
        "https://github.com/",
        "ssh://git@github.com/",
        "git@github.com:",
    ]
    .iter()
    .find_map(|prefix| url.strip_prefix(prefix))?;
    let slug = slug.strip_suffix(".git").unwrap_or(slug);
    if slug
        .chars()
        .any(|c| matches!(c, ':' | '@' | '?' | '#' | '\\'))
    {
        return None;
    }
    let (_, name) = slug.split_once('/')?;
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }
    RepoRef::parse(slug)
}
