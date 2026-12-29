//! The token-shape heuristics: text that looks like a secret without being named.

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

/// `text` with secret-looking text replaced by `marker`: assignments first (over the whole text,
/// so a quoted value with spaces is hidden whole), then tokens, then long runs.
pub(crate) fn redact_heuristics(text: &str, marker: &str) -> String {
    redact_long_runs(
        &redact_tokens(&redact_assignments(text, marker), marker),
        marker,
    )
}

fn redact_tokens(text: &str, marker: &str) -> String {
    let mut words: Vec<String> = text
        .split(char::is_whitespace)
        .map(str::to_string)
        .collect();
    let mut index = 0;
    while index < words.len() {
        if words[index].eq_ignore_ascii_case("bearer") {
            let next = (index + 1..words.len()).find(|&i| !words[i].is_empty());
            if let Some(next) = next {
                words[index] = marker.to_string();
                words[next] = marker.to_string();
                index = next + 1;
                continue;
            }
        }
        words[index] = redact_word(&words[index], marker);
        index += 1;
    }
    words.join(" ")
}

fn redact_word(word: &str, marker: &str) -> String {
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
        Some(at) => format!("{}{marker}", &word[..at]),
        None => word.to_string(),
    }
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

fn is_value_end(c: char) -> bool {
    matches!(c, '&' | ',' | ';' | '"' | '\'' | '`')
}

fn is_secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase().replace('-', "_");
    SECRET_NAME_PARTS.iter().any(|part| upper.contains(part))
}

/// The length of a quoted value starting with its opening `quote`: up to its
/// closing quote (a backslash escapes the next character), then on through any
/// text glued after it, up to whitespace, `&`, `,` or `;`. An unclosed quote
/// runs to the end of the line.
fn quoted_value_len(rest: &str, quote: char) -> usize {
    let mut chars = rest.char_indices().skip(1);
    let mut closed_at = None;
    while let Some((at, c)) = chars.next() {
        if c == '\\' {
            chars.next();
        } else if c == quote {
            closed_at = Some(at + c.len_utf8());
            break;
        }
    }
    let Some(closed_at) = closed_at else {
        return rest.len();
    };
    let glued = rest[closed_at..]
        .find(|c: char| c.is_whitespace() || matches!(c, '&' | ',' | ';'))
        .unwrap_or(rest.len() - closed_at);
    closed_at + glued
}

/// For every `=` whose preceding name looks secret (`api_key`, `--api-key`,
/// `TOKEN`), replace the value after it with the hidden marker. The value
/// ends at `&`, `,`, `;`, a quote or whitespace; a quoted value (which may hold
/// spaces and escaped quotes) is hidden with its quotes and any text glued after
/// them ([`quoted_value_len`]).
fn redact_assignments(line: &str, marker: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut copied = 0;
    let mut scan = 0;
    while let Some(offset) = line[scan..].find('=') {
        let eq = scan + offset;
        scan = eq + 1;
        let name_len: usize = line[copied..eq]
            .chars()
            .rev()
            .take_while(|&c| is_name_char(c))
            .map(char::len_utf8)
            .sum();
        if name_len == 0 || !is_secret_name(&line[eq - name_len..eq]) {
            continue;
        }
        let rest = &line[scan..];
        let value_len = match rest.chars().next() {
            Some(quote) if matches!(quote, '"' | '\'' | '`') => quoted_value_len(rest, quote),
            _ => rest
                .find(|c: char| c.is_whitespace() || is_value_end(c))
                .unwrap_or(rest.len()),
        };
        let value_end = scan + value_len;
        out.push_str(&line[copied..scan]);
        out.push_str(marker);
        copied = value_end;
        scan = value_end;
    }
    out.push_str(&line[copied..]);
    out
}

/// Hide any run of 32 or more base64 or hex characters (plus trailing `=`).
fn redact_long_runs(text: &str, marker: &str) -> String {
    let is_run_char = |c: char| c.is_ascii_alphanumeric() || c == '+' || c == '/';
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.chars().filter(|&c| c != '=').count() >= LONG_RUN {
            out.push_str(marker);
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
