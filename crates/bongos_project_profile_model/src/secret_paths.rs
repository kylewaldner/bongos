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

/// File names refused anywhere in a path, as the patterns are written. Compared without case.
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

/// Names a glob component of a cache path is tried against: one glob that matches any of
/// them would cache a secret file.
const SAMPLE_SECRET_NAMES: [&str; 10] = [
    ".env",
    ".env.x",
    "x.env",
    "x.pem",
    "x.key",
    "x.p12",
    "id_rsa",
    "id_ed25519",
    "id_ecdsa",
    "id_rsa.pub",
];

/// Absolute paths whose every user's home lies below, or is: a cache that equals or contains
/// one of them reaches every credential folder.
const HOME_ROOTS: [&str; 3] = ["home", "root", "Users"];

/// What a cache whose `..` climbs out of a token that is only resolved later may reach.
const UNKNOWN_REACH: &str = "{home}";

/// The pattern of `SECRET_NAMES` a file name matches, if any, ignoring case.
fn secret_name(name: &str) -> Option<&'static str> {
    let name = name.to_lowercase();
    SECRET_NAMES.iter().copied().find(|pattern| {
        match (pattern.strip_prefix('*'), pattern.strip_suffix('*')) {
            (Some(suffix), _) => name.ends_with(suffix),
            (_, Some(prefix)) => name.starts_with(prefix),
            _ => name == *pattern,
        }
    })
}

/// The pattern of `SECRET_NAMES` a glob component could match, if any. A component that is
/// only `*` or `**` is left alone: it says "everything here", and the folder it sits in is
/// what is judged.
fn secret_glob(part: &str) -> Option<&'static str> {
    if !is_glob_part(part) || part == "*" || part == "**" {
        return None;
    }
    SAMPLE_SECRET_NAMES
        .iter()
        .find(|sample| glob_matches(part, sample))
        .and_then(|sample| secret_name(sample))
}

/// Whether the glob `pattern` (`*`, `?` and `[...]`, with `!` or `^` to negate and `a-z`
/// ranges) matches all of `name`, ignoring case.
fn glob_matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.to_lowercase().chars().collect();
    let name: Vec<char> = name.to_lowercase().chars().collect();
    glob_from(&pattern, &name)
}

fn glob_from(pattern: &[char], name: &[char]) -> bool {
    let Some((&first, rest)) = pattern.split_first() else {
        return name.is_empty();
    };
    match first {
        '*' => (0..=name.len()).any(|skip| glob_from(rest, &name[skip..])),
        '?' => !name.is_empty() && glob_from(rest, &name[1..]),
        '[' => match bracket(rest) {
            Some((set, negated, after)) => name
                .first()
                .is_some_and(|&c| in_set(set, c) != negated && glob_from(after, &name[1..])),
            None => name.first() == Some(&'[') && glob_from(rest, &name[1..]),
        },
        literal => name.first() == Some(&literal) && glob_from(rest, &name[1..]),
    }
}

/// The members of a `[...]` read from just after its `[`, whether it is negated, and the
/// pattern after its `]`. A `]` right after the opening is a member. `None` when it never
/// closes, so the `[` is a plain character.
fn bracket(pattern: &[char]) -> Option<(&[char], bool, &[char])> {
    let (negated, body) = match pattern.first() {
        Some('!' | '^') => (true, &pattern[1..]),
        _ => (false, pattern),
    };
    let close = 1 + body.get(1..)?.iter().position(|c| *c == ']')?;
    Some((&body[..close], negated, &body[close + 1..]))
}

/// Whether `c` is one of `set`, where `a-z` is a range.
fn in_set(set: &[char], c: char) -> bool {
    let mut index = 0;
    while index < set.len() {
        if index + 2 < set.len() && set[index + 1] == '-' {
            if set[index] <= c && c <= set[index + 2] {
                return true;
            }
            index += 3;
        } else {
            if set[index] == c {
                return true;
            }
            index += 1;
        }
    }
    false
}

/// Splits `path` at `/`, resolving `.` and `..` without touching the filesystem. The first
/// component of an absolute path is empty. A `..` at the root is dropped; one at the start of
/// a relative path stays. The flag says whether a `..` removed a component holding a token
/// left for later, whose real depth is unknown.
fn normalize(path: &str) -> (Vec<String>, bool) {
    let absolute = path.starts_with('/');
    let mut parts: Vec<String> = Vec::new();
    let mut climbed_token = false;
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|last| last != "..") {
                    let popped = parts.pop().unwrap_or_default();
                    climbed_token |= popped.contains('{');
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
    (parts, climbed_token)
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

/// Whether the cache component `part` names the secret component `secret`: the same text
/// without case, or a glob other than a bare `*` or `**` that matches it.
fn names_component(part: &str, secret: &str) -> bool {
    if is_glob_part(part) {
        part != "*" && part != "**" && glob_matches(part, secret)
    } else {
        part.eq_ignore_ascii_case(secret)
    }
}

/// The `HOME_SECRETS` entry the cache reaches wherever its home is, if any: the entry's
/// components appear in a row anywhere in `parts`, or `literal` ends with the entry's first
/// components (a folder that holds it).
fn home_secret_anywhere(parts: &[String], literal: &[String]) -> Option<&'static str> {
    HOME_SECRETS.iter().copied().find(|entry| {
        let run: Vec<&str> = entry.split('/').collect();
        let inside = parts.windows(run.len()).any(|window| {
            window
                .iter()
                .zip(&run)
                .all(|(part, secret)| names_component(part, secret))
        });
        let holds = (1..run.len()).any(|count| {
            literal.len() >= count
                && literal[literal.len() - count..]
                    .iter()
                    .zip(&run[..count])
                    .all(|(part, secret)| part.eq_ignore_ascii_case(secret))
        });
        inside || holds
    })
}

/// The home folder an absolute cache path equals or contains, if any: `/home`, `/root`,
/// `/Users`, or one user's home right below `/home` or `/Users`. `/` itself already contains
/// every fixed secrets path.
fn home_root(literal: &[String]) -> Option<String> {
    if literal.first().is_none_or(|first| !first.is_empty()) {
        return None;
    }
    match literal {
        [_, root] => HOME_ROOTS
            .iter()
            .find(|name| root.eq_ignore_ascii_case(name))
            .map(|name| format!("/{name}")),
        [_, root, user] if root == "home" || root == "Users" => Some(format!("/{root}/{user}")),
        _ => None,
    }
}

/// The secrets path the cache path `path` reaches, as the profile writes it, or `None`. An
/// `!` exclude pattern caches nothing, so it is never judged. A path whose tokens do not
/// expand is left to the token check, as is a `secret_paths` entry whose tokens do not.
pub fn reached_secret(profile: &Profile, scope: &TokenScope, path: &str) -> Option<String> {
    if path.starts_with('!') {
        return None;
    }
    let expanded = expand(path, scope).ok()?;
    let (parts, climbed_token) = normalize(&expanded);
    if climbed_token {
        return Some(UNKNOWN_REACH.to_string());
    }
    let literal = literal_part(&parts);

    if let Some(pattern) = parts
        .iter()
        .filter(|part| !is_glob_part(part))
        .find_map(|part| secret_name(part))
    {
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

    let reached = fixed.chain(files).chain(listed).find(|secret| {
        let Ok(text) = expand(secret, scope) else {
            return false;
        };
        let (secret_parts, _) = normalize(&text);
        let shared = literal.len().min(secret_parts.len());
        literal[..shared] == secret_parts[..shared]
    });
    if reached.is_some() {
        return reached;
    }
    if let Some(pattern) = parts.iter().find_map(|part| secret_glob(part)) {
        return Some(pattern.to_string());
    }

    if let Some(entry) = home_secret_anywhere(&parts, literal) {
        return Some(format!("{{home}}/{entry}"));
    }
    home_root(literal)
}
