//! Which paths a cache may never reach: the places credentials live. A cache is saved as it
//! is and never scrubbed, so a cache path that equals, lies inside or contains a secrets path
//! is refused. Pure text work: both sides are expanded with the same scope and normalized
//! lexically, and nothing touches the filesystem.

use crate::format::Profile;
use crate::tokens::{TokenScope, expand};

/// Paths under `{home}` that hold credentials.
const HOME_SECRETS: [&str; 16] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".config/gcloud",
    ".config/gh",
    ".kube",
    ".docker",
    ".netrc",
    ".git-credentials",
    ".npmrc",
    ".pypirc",
    ".cargo/credentials",
    ".cargo/credentials.toml",
    ".gradle/gradle.properties",
    ".m2/settings.xml",
];

/// The root of a hosted run's files.
const HOSTED_ROOT: &str = "/tmp/bongos-hosted";

/// The directory a profile's env files live in.
const ENV_FILES_DIR: &str = "{home}/.config/bongos/env";

/// File names refused anywhere in a path, as the patterns are written.
const SECRET_NAMES: [&str; 9] = [
    ".env",
    ".env.*",
    "*.env",
    "*.pem",
    "*.key",
    "*.p12",
    "id_rsa*",
    "id_ed25519*",
    "id_ecdsa*",
];

/// The pattern of `SECRET_NAMES` a file name matches, if any.
fn secret_name(name: &str) -> Option<&'static str> {
    SECRET_NAMES.iter().copied().find(|pattern| {
        match (pattern.strip_prefix('*'), pattern.strip_suffix('*')) {
            (Some(suffix), _) => name.ends_with(suffix),
            (_, Some(prefix)) => name.starts_with(prefix),
            _ => name == *pattern,
        }
    })
}

/// Splits `path` at `/`, resolving `.` and `..` without touching the filesystem. The first
/// component of an absolute path is empty. A `..` at the root is dropped; one at the start of
/// a relative path stays.
fn normalize(path: &str) -> Vec<String> {
    let absolute = path.starts_with('/');
    let mut parts: Vec<String> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| last != "..") {
                    parts.pop();
                } else if !absolute {
                    parts.push("..".to_string());
                }
            }
            other => parts.push(other.to_string()),
        }
    }
    if absolute {
        parts.insert(0, String::new());
    }
    parts
}

fn is_glob_part(part: &str) -> bool {
    part.contains(['*', '?', '['])
}

/// The components before the first glob component.
fn literal_part(parts: &[String]) -> &[String] {
    let end = parts
        .iter()
        .position(|part| is_glob_part(part))
        .unwrap_or(parts.len());
    &parts[..end]
}

/// The secrets path the cache path `path` reaches, as the profile writes it, or `None`. An
/// `!` exclude pattern caches nothing, so it is never judged. A path whose tokens do not
/// expand is left to the token check.
pub fn reached_secret(profile: &Profile, scope: &TokenScope, path: &str) -> Option<String> {
    if path.starts_with('!') {
        return None;
    }
    let expanded = expand(path, scope).ok()?;
    let parts = normalize(&expanded);
    let literal = literal_part(&parts);

    if let Some(pattern) = parts.iter().find_map(|part| secret_name(part)) {
        return Some(pattern.to_string());
    }

    let fixed = HOME_SECRETS
        .iter()
        .map(|rest| format!("{{home}}/{rest}"))
        .chain([HOSTED_ROOT.to_string(), ENV_FILES_DIR.to_string()]);
    let files = profile
        .secrets
        .values()
        .flat_map(|secret| &secret.from)
        .filter_map(|source| source.strip_prefix("file:"))
        .map(str::to_string);
    let listed = profile.secret_paths.iter().cloned();

    fixed.chain(files).chain(listed).find(|secret| {
        let Ok(text) = expand(secret, scope) else {
            return false;
        };
        let secret_parts = normalize(&text);
        let shared = literal.len().min(secret_parts.len());
        literal[..shared] == secret_parts[..shared]
    })
}
