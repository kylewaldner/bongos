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

/// Absolute paths whose every user's home lies below, or is: a cache that equals or contains
/// one of them reaches every credential folder.
const HOME_ROOTS: [&str; 3] = ["home", "root", "Users"];

/// What a cache whose `..` climbs out of a token that is only resolved later may reach.
const UNKNOWN_REACH: &str = "{home}";

/// One piece of a glob, lowercased: a run of `*`, a `?`, a `[...]` class or a plain character.
#[derive(Clone, PartialEq)]
enum Token {
    Star,
    Any,
    Char(char),
    Class { set: Vec<char>, negated: bool },
}

/// The tokens of the glob `pattern` (`*`, `?` and `[...]`, with `!` or `^` to negate and
/// `a-z` ranges), ignoring case. A run of `*` is one `Star`; an unclosed `[` is a character.
fn glob_tokens(pattern: &str) -> Vec<Token> {
    let chars: Vec<char> = pattern.to_lowercase().chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let token = match chars[index] {
            '*' => Token::Star,
            '?' => Token::Any,
            '[' => match bracket(&chars[index + 1..]) {
                Some((set, negated, after)) => {
                    tokens.push(Token::Class {
                        set: set.to_vec(),
                        negated,
                    });
                    index = chars.len() - after.len();
                    continue;
                }
                None => Token::Char('['),
            },
            other => Token::Char(other),
        };
        index += 1;
        if !(token == Token::Star && tokens.last() == Some(&Token::Star)) {
            tokens.push(token);
        }
    }
    tokens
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

/// The tokens of a plain name, every character literal, ignoring case.
fn literal_tokens(name: &str) -> Vec<Token> {
    name.to_lowercase().chars().map(Token::Char).collect()
}

fn without_stars(tokens: &[Token]) -> Vec<Token> {
    tokens
        .iter()
        .filter(|token| **token != Token::Star)
        .cloned()
        .collect()
}

/// Whether one character is accepted by both single-character tokens. Two classes, or a
/// class and a `?`, are taken to share one.
fn chars_overlap(first: &Token, second: &Token) -> bool {
    match (first, second) {
        (Token::Char(a), Token::Char(b)) => a == b,
        (Token::Char(c), Token::Class { set, negated })
        | (Token::Class { set, negated }, Token::Char(c)) => in_set(set, *c) != *negated,
        _ => true,
    }
}

/// Whether some string matches both token lists: a search over the pairs of positions, each
/// visited once, so it takes time in proportion to the product of their lengths.
fn overlap(first: &[Token], second: &[Token]) -> bool {
    let width = second.len() + 1;
    let mut seen = vec![false; (first.len() + 1) * width];
    let mut pending = vec![(0, 0)];
    while let Some((i, j)) = pending.pop() {
        if std::mem::replace(&mut seen[i * width + j], true) {
            continue;
        }
        if i == first.len() && j == second.len() {
            return true;
        }
        match (first.get(i), second.get(j)) {
            (Some(Token::Star), _) => {
                pending.push((i + 1, j));
                if j < second.len() {
                    pending.push((i, j + 1));
                }
            }
            (_, Some(Token::Star)) => {
                pending.push((i, j + 1));
                if i < first.len() {
                    pending.push((i + 1, j));
                }
            }
            (Some(a), Some(b)) if chars_overlap(a, b) => pending.push((i + 1, j + 1)),
            _ => {}
        }
    }
    false
}

/// Whether the glob `pattern` matches all of `name`, ignoring case.
fn glob_matches(pattern: &str, name: &str) -> bool {
    overlap(&glob_tokens(pattern), &literal_tokens(name))
}

/// Whether a path component is only `*` or `**` (or a longer run of `*`).
fn is_bare_star(part: &str) -> bool {
    !part.is_empty() && part.chars().all(|c| c == '*')
}

/// The pattern of `SECRET_NAMES` a file name matches, if any, ignoring case.
fn secret_name(name: &str) -> Option<&'static str> {
    SECRET_NAMES
        .iter()
        .copied()
        .find(|pattern| glob_matches(pattern, name))
}

/// The pattern of `SECRET_NAMES` a glob component could match, if any: a name matched by
/// both, found with the stars of one side or the other matching nothing. Letting both sides'
/// stars stretch at once would refuse every `*.ext` (`*.rlib` and `id_rsa*` share
/// `id_rsa.rlib`). A component that is only `*` or `**` is left alone: it says "everything
/// here", and the folder it sits in is what is judged.
fn secret_glob(part: &str) -> Option<&'static str> {
    if !is_glob_part(part) || is_bare_star(part) {
        return None;
    }
    let cache = glob_tokens(part);
    let cache_bare = without_stars(&cache);
    SECRET_NAMES.iter().copied().find(|pattern| {
        let secret = glob_tokens(pattern);
        overlap(&cache_bare, &secret) || overlap(&cache, &without_stars(&secret))
    })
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
        !is_bare_star(part) && glob_matches(part, secret)
    } else {
        part.eq_ignore_ascii_case(secret)
    }
}

/// Whether `base` is a home folder: `{home}` as expanded, `/root`, or one user's folder
/// right below `/home` or `/Users`, ignoring case.
fn is_home_base(base: &[String], home: Option<&[String]>) -> bool {
    match base {
        [first, root] if first.is_empty() && root.eq_ignore_ascii_case("root") => true,
        [first, root, _] if first.is_empty() => {
            root.eq_ignore_ascii_case("home") || root.eq_ignore_ascii_case("Users")
        }
        _ => home.is_some_and(|home| base == home),
    }
}

/// The `HOME_SECRETS` entry the cache reaches wherever its home is, if any: the entry's
/// components appear in a row anywhere in `parts`, a bare `*` or `**` standing for any but
/// the first; or `parts`, less any trailing bare `*` or `**`, ends with the entry's first
/// components (a folder that holds it). A folder holding an entry counts only right below a
/// home folder (`home`), or for `.cargo`, which is refused wherever it is because
/// `.cargo/credentials` lives in it; a repo's own `.config` or `.gradle` is left alone.
fn home_secret_anywhere(parts: &[String], home: Option<&[String]>) -> Option<&'static str> {
    let stem_len = parts.len()
        - parts
            .iter()
            .rev()
            .take_while(|part| is_bare_star(part))
            .count();
    let stem = &parts[..stem_len];
    HOME_SECRETS.iter().copied().find(|entry| {
        let run: Vec<&str> = entry.split('/').collect();
        let inside = parts.windows(run.len()).any(|window| {
            window
                .iter()
                .zip(&run)
                .enumerate()
                .all(|(index, (part, secret))| {
                    (index > 0 && is_bare_star(part)) || names_component(part, secret)
                })
        });
        let holds = (1..run.len()).any(|count| {
            stem.len() >= count
                && stem[stem.len() - count..]
                    .iter()
                    .zip(&run[..count])
                    .all(|(part, secret)| names_component(part, secret))
                && (run[0] == ".cargo" || is_home_base(&stem[..stem.len() - count], home))
        });
        inside || holds
    })
}

/// The home folder an absolute cache path equals or contains, if any: `/home`, `/root`,
/// `/Users`, or one user's home right below `/home` or `/Users`, all ignoring case. `/`
/// itself already contains every fixed secrets path.
fn home_root(literal: &[String]) -> Option<String> {
    if literal.first().is_none_or(|first| !first.is_empty()) {
        return None;
    }
    let root_named = |root: &str| {
        HOME_ROOTS
            .iter()
            .copied()
            .find(|name| root.eq_ignore_ascii_case(name))
    };
    match literal {
        [_, root] => root_named(root).map(|name| format!("/{name}")),
        [_, root, user] => root_named(root)
            .filter(|name| *name != "root")
            .map(|name| format!("/{name}/{user}")),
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
    // The cache action expands a leading `~` to the runner's home, so it is judged as `{home}`.
    let path = match path.strip_prefix('~') {
        Some(rest) => format!("{{home}}{rest}"),
        None => path.to_string(),
    };
    let expanded = expand(&path, scope).ok()?;
    let (parts, climbed_token) = normalize(&expanded);
    // A relative path whose `..` climbs out of the folder it is resolved in may reach anything.
    if climbed_token || parts.first().is_some_and(|first| first == "..") {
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

    let home = expand("{home}", scope).ok().map(|home| normalize(&home).0);
    if let Some(entry) = home_secret_anywhere(&parts, home.as_deref()) {
        return Some(format!("{{home}}/{entry}"));
    }
    home_root(literal)
}
