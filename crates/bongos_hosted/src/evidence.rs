//! The evidence record of a hosted run's stop, and when it is written.
//!
//! A hosted run that stops leaves `hosted/evidence-<run id>` behind, so whoever answers the stop
//! (a heal run, a person) sees what the run saw without the machine it ran on. This module holds
//! the pure part:
//!
//! - [`build`] renders the record from a plain [`EvidenceInput`]: the run's facts (run id,
//!   workflow, task, failure reason and class, failed node, stop item, the text of its
//!   `run.toml`) and the newest lines of its `events.jsonl` that fit `evidence_max_kib`. The
//!   oldest events are dropped first; `events_dropped` says how many (0 when none) and a comment
//!   line in `events` marks the gap. When the facts alone pass the cap, they are cut (at char
//!   boundaries, in a fixed order) and `truncated` names the fields that were cut.
//! - [`Scrub`] runs last, over every string of the rendered record: each secret value the job
//!   holds reads `<secret>`, also in its TOML-escaped and JSON-escaped forms, and, when the
//!   hosted settings name a `workflow_host`, every private repository (the project repository
//!   and every code repository other than the host) reads `<repository N>` by its key, its
//!   `owner/name` slug, its bare name and its URL, matched ASCII case-insensitively; a key or
//!   bare name only as a whole token, so a short key never garbles a longer word.
//! - [`EvidenceWriter`] decides when to write: only with a live or just-ended run, only when the
//!   record changed since the last successful write, at most every `evidence_every_minutes`
//!   (unless forced, at give-back), and never two writes at once.
//! - [`evidence_name`]: the name of the record under `hosted/`.

use crate::progress::WriteResult;

/// The start of the name of an evidence record, `evidence-<run id>`, under `hosted/`.
pub const EVIDENCE_PREFIX: &str = "evidence-";

/// What a secret value reads in the record.
pub const SECRET: &str = "<secret>";

/// The name, under `hosted/`, of the evidence record of the hosted run `run_id`. The name is a
/// valid record segment whatever the id holds: a slash, whitespace or a control character reads
/// `_`, and so does a `.` right after another `.`. A run id without those (every id the engine
/// makes) gives `evidence-<run id>` unchanged, like the run's cancel record.
pub fn evidence_name(run_id: &str) -> String {
    let mut name = String::from(EVIDENCE_PREFIX);
    for c in run_id.chars() {
        let unsafe_char =
            c == '/' || c.is_whitespace() || c.is_control() || (c == '.' && name.ends_with('.'));
        name.push(if unsafe_char { '_' } else { c });
    }
    name
}

/// Whether `run_id` is one whose record name [`evidence_name`] keeps as it is: not empty, with no
/// slash, whitespace or control character, and no `..`. A refused id names no record to read.
pub fn check_run_id(run_id: &str) -> Result<(), String> {
    if run_id.is_empty() {
        return Err("the run id is empty".to_string());
    }
    if evidence_name(run_id) != format!("{EVIDENCE_PREFIX}{run_id}") {
        return Err(format!("{run_id:?} is not a run id"));
    }
    Ok(())
}

/// What the host reads of a stopped run. An empty field is unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EvidenceInput {
    pub run: String,
    pub workflow: String,
    pub task: String,
    /// The failure reason, as a word.
    pub reason: String,
    /// The failure class, as a word.
    pub class: String,
    /// The key of the node that failed.
    pub failed_node: String,
    /// The stop-list item the run met.
    pub stop_item: String,
    /// The text of the run's `run.toml`, as read.
    pub run_toml: String,
    /// The lines of the run's `events.jsonl`, oldest first, each without its newline. Blank
    /// lines are not events and are left out.
    pub events: Vec<String>,
}

/// The fact fields in the order the record lists them.
const FACTS: [&str; 8] = [
    "run",
    "workflow",
    "task",
    "reason",
    "class",
    "failed_node",
    "stop_item",
    "run_toml",
];

/// The order in which facts are cut when they alone pass the cap: the bulkiest and least needed
/// first, the run id last.
const CUT_ORDER: [usize; 8] = [7, 3, 5, 6, 2, 1, 4, 0];

impl EvidenceInput {
    fn facts(&self) -> [&str; 8] {
        [
            &self.run,
            &self.workflow,
            &self.task,
            &self.reason,
            &self.class,
            &self.failed_node,
            &self.stop_item,
            &self.run_toml,
        ]
    }
}

/// One repository form the scrub looks for.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pattern {
    text: String,
    /// What the form reads; `None` for a form of the workflow host, which keeps the text as it
    /// stands.
    replacement: Option<String>,
    /// Whether the form matches only on token boundaries (a key or a bare name); a slug or URL
    /// form, which holds a `/` or a `:`, matches anywhere.
    bounded: bool,
}

/// One repository as the scrub knows it: the forms it may stand in, and what identifies it.
#[derive(Clone, Debug)]
struct Repository {
    forms: Vec<String>,
    /// Its `owner/name` slug, lowercased, when known.
    slug: Option<String>,
    /// Its key or bare name, lowercased.
    name: String,
}

impl Repository {
    /// The repository `item` names: a key, an `owner/name` slug or a URL. A slug also stands as
    /// its bare name; a URL as its slug and bare name (when it gives one) and as written.
    fn of(item: &str) -> Self {
        let mut forms = vec![item.to_string()];
        let slug = if item.contains(':') {
            crate::requirements::repo_ref_of_url(item).map(|slug| slug.to_string())
        } else if item.contains('/') {
            Some(item.to_string())
        } else {
            None
        };
        let name = match &slug {
            Some(slug) => {
                let name = slug.rsplit('/').next().unwrap_or(slug).to_string();
                forms.push(slug.clone());
                forms.push(name.clone());
                name
            }
            None => item.to_string(),
        };
        forms.retain(|form| !form.is_empty());
        Self {
            forms,
            slug: slug.map(|slug| slug.to_ascii_lowercase()),
            name: name.to_ascii_lowercase(),
        }
    }

    /// The code repository declared under `key` with the clone URL `url`.
    fn of_code(key: &str, url: &str) -> Self {
        let mut repository = Self::of(url);
        if !key.is_empty() {
            repository.forms.push(key.to_string());
        }
        repository.name = key.to_ascii_lowercase();
        repository
    }

    /// Whether `self` and `other` are the same repository: by slug when both have one, else by
    /// key or bare name.
    fn same(&self, other: &Self) -> bool {
        match (&self.slug, &other.slug) {
            (Some(a), Some(b)) => a == b,
            _ => self.name == other.name,
        }
    }
}

/// The values the record must not show, and what each reads instead.
///
/// Secrets are found first: every place where any form of any secret starts is marked, and
/// marks that overlap or touch merge into one span that reads `<secret>`, so no secret is hidden
/// by an earlier match. Repository forms (key, `owner/name` slug, bare name, URL) are matched
/// only in the text outside those spans, ASCII case-insensitively, longest first at each place,
/// left to right, and a replacement is never matched again. A slug or URL form matches
/// anywhere; a key or bare name only on token boundaries (the characters before and after the
/// match are not ASCII letters, digits, `-` or `_`), so the key `app` never touches "apply" or
/// "my_app". An owner alone is never replaced. The workflow host's forms are kept whole, as
/// written, even when another repository's name is part of them, but never shield a secret.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scrub {
    /// Every form of every secret.
    secrets: Vec<String>,
    /// The repository forms and the workflow host's (kept as written), longest first.
    names: Vec<Pattern>,
}

impl Scrub {
    /// A scrub of `secrets` (every secret value the job holds; empty ones are ignored) and, when
    /// `workflow_host` is set, of every repository in `repositories` other than the host. Each
    /// item names one repository by its key, its `owner/name` slug or a URL (a URL that gives no
    /// slug is scrubbed as written). `workflow_host` may be given in any of those forms, and is
    /// skipped among `repositories` whatever form it stands in there. The n-th distinct such
    /// repository, counting from 1 and skipping the host, reads `<repository n>` in every form.
    /// Without a workflow host no repository is replaced.
    pub fn new<S, R>(
        secrets: impl IntoIterator<Item = S>,
        repositories: impl IntoIterator<Item = R>,
        workflow_host: Option<&str>,
    ) -> Self
    where
        S: AsRef<str>,
        R: AsRef<str>,
    {
        let Some(host) = workflow_host.filter(|host| !host.is_empty()) else {
            return Self::of(secrets, None, Vec::new());
        };
        let host = Repository::of(host);
        let private = repositories
            .into_iter()
            .filter(|item| !item.as_ref().is_empty())
            .map(|item| Repository::of(item.as_ref()))
            .filter(|repository| !repository.same(&host))
            .collect();
        Self::of(secrets, Some(host), private)
    }

    /// A scrub of `secrets` and of the project's private repositories: `project_repository` (its
    /// slug or URL) and `code_repositories` (each `(key, url)`, in their declared order).
    /// `workflow_host` is the key of the code repository that hosts the workflows; with one
    /// named, the project repository and every code repository other than the host are private
    /// and read `<repository N>` in every form (key, slug, bare name, URL), N counting the
    /// project repository first, then the code repositories; the host's forms are kept. A
    /// project repository whose slug is the host's is skipped. Without a workflow host no
    /// repository is replaced.
    ///
    /// The caller passes the project repository as the checkout's `origin` remote gives it.
    /// With no `origin` (`None`), it passes the project repository URL the hosted settings hold
    /// (the value of `tokens.project_repository`) when the job has it; with neither, the project
    /// repository goes unscrubbed.
    pub fn for_project<S: AsRef<str>>(
        secrets: impl IntoIterator<Item = S>,
        project_repository: Option<&str>,
        code_repositories: &[(&str, &str)],
        workflow_host: Option<&str>,
    ) -> Self {
        let Some(host_key) = workflow_host.filter(|host| !host.is_empty()) else {
            return Self::of(secrets, None, Vec::new());
        };
        let host = code_repositories
            .iter()
            .find(|(key, _)| *key == host_key)
            .map_or_else(
                || Repository::of(host_key),
                |(key, url)| Repository::of_code(key, url),
            );
        let mut private = Vec::new();
        if let Some(project) = project_repository.filter(|project| !project.is_empty()) {
            let project = Repository::of(project);
            if project.slug.is_none() || project.slug != host.slug {
                private.push(project);
            }
        }
        private.extend(
            code_repositories
                .iter()
                .filter(|(key, _)| *key != host_key)
                .map(|(key, url)| Repository::of_code(key, url)),
        );
        Self::of(secrets, Some(host), private)
    }

    /// The scrub of `secrets`, keeping the forms of `host` and numbering the distinct
    /// repositories of `private` in order.
    fn of<S: AsRef<str>>(
        secrets: impl IntoIterator<Item = S>,
        host: Option<Repository>,
        private: Vec<Repository>,
    ) -> Self {
        let mut secret_forms: Vec<String> = Vec::new();
        for secret in secrets {
            let secret = secret.as_ref();
            if secret.is_empty() {
                continue;
            }
            secret_forms.extend(forms(secret));
        }
        secret_forms.sort();
        secret_forms.dedup();
        // (pattern, kind, replacement); kind orders ties: the host wins over other names.
        let mut all: Vec<(String, u8, Option<String>)> = Vec::new();
        if let Some(host) = host {
            for form in &host.forms {
                all.extend(forms(form).into_iter().map(|text| (text, 0, None)));
            }
        }
        let mut named: Vec<Repository> = Vec::new();
        for repository in private {
            if named.iter().any(|seen| seen.same(&repository)) {
                continue;
            }
            let replacement = format!("<repository {}>", named.len() + 1);
            for form in &repository.forms {
                all.extend(
                    forms(form)
                        .into_iter()
                        .map(|text| (text, 1, Some(replacement.clone()))),
                );
            }
            named.push(repository);
        }
        all.retain(|(text, _, _)| !text.is_empty());
        all.sort_by(|a, b| {
            b.0.len()
                .cmp(&a.0.len())
                .then(a.1.cmp(&b.1))
                .then(a.0.cmp(&b.0))
        });
        let mut names: Vec<Pattern> = Vec::new();
        for (text, _, replacement) in all {
            if !names
                .iter()
                .any(|pattern| pattern.text.eq_ignore_ascii_case(&text))
            {
                let bounded = !text.contains(['/', ':']);
                names.push(Pattern {
                    text,
                    replacement,
                    bounded,
                });
            }
        }
        Self {
            secrets: secret_forms,
            names,
        }
    }

    fn is_empty(&self) -> bool {
        self.secrets.is_empty() && self.names.is_empty()
    }

    /// The spans of `value` that hold part of a secret: every occurrence of every secret form,
    /// at every start, with overlapping or touching ones merged. In order, never overlapping.
    fn secret_spans(&self, value: &str) -> Vec<(usize, usize)> {
        let mut spans: Vec<(usize, usize)> = Vec::new();
        for form in &self.secrets {
            let mut from = 0;
            while let Some(found) = value[from..].find(form.as_str()) {
                let start = from + found;
                spans.push((start, start + form.len()));
                from = start + value[start..].chars().next().map_or(1, char::len_utf8);
            }
        }
        spans.sort();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in spans {
            match merged.last_mut() {
                Some(last) if start <= last.1 => last.1 = last.1.max(end),
                _ => merged.push((start, end)),
            }
        }
        merged
    }

    /// Whether `pattern` stands at `at` in `value[..to]`: its text, ASCII case-insensitively,
    /// and for a bounded form with no letter, digit, `-` or `_` of `value` on either side.
    fn stands_at(pattern: &Pattern, value: &str, at: usize, to: usize) -> bool {
        let end = at + pattern.text.len();
        if end > to
            || !value.as_bytes()[at..end].eq_ignore_ascii_case(pattern.text.as_bytes())
            || !value.is_char_boundary(end)
        {
            return false;
        }
        let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        !pattern.bounded
            || (!value[..at].chars().next_back().is_some_and(word)
                && !value[end..].chars().next().is_some_and(word))
    }

    /// The places of `value[from..to]` where a repository form or the host's stands, matched
    /// longest first, left to right.
    fn name_matches<'a>(
        &'a self,
        value: &str,
        from: usize,
        to: usize,
        found: &mut Vec<(usize, usize, Option<&'a str>)>,
    ) {
        let mut at = from;
        while at < to {
            match self
                .names
                .iter()
                .find(|pattern| Self::stands_at(pattern, value, at, to))
            {
                Some(pattern) => {
                    let end = at + pattern.text.len();
                    found.push((at, end, pattern.replacement.as_deref()));
                    at = end;
                }
                None => at += value[at..to].chars().next().map_or(1, char::len_utf8),
            }
        }
    }

    /// The places of `value` the scrub matches: `(start, end, replacement)`, in order and never
    /// overlapping; a `None` replacement (the workflow host) keeps the text as it stands. Secret
    /// spans come first; names are matched only between them.
    fn matches<'a>(&'a self, value: &str) -> Vec<(usize, usize, Option<&'a str>)> {
        let mut found = Vec::new();
        let mut copied = 0;
        for (start, end) in self.secret_spans(value) {
            self.name_matches(value, copied, start, &mut found);
            found.push((start, end, Some(SECRET)));
            copied = end;
        }
        self.name_matches(value, copied, value.len(), &mut found);
        found
    }

    /// `value` with every secret and private repository form replaced.
    pub fn text(&self, value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        let mut copied = 0;
        for (start, end, replacement) in self.matches(value) {
            out.push_str(&value[copied..start]);
            out.push_str(replacement.unwrap_or(&value[start..end]));
            copied = end;
        }
        out.push_str(&value[copied..]);
        out
    }

    /// The largest place at or before `at` (a char boundary of `value`) that does not split a
    /// replaced value, so a cut there leaves no part of a secret behind.
    pub(crate) fn safe_cut(&self, value: &str, at: usize) -> usize {
        self.matches(value)
            .into_iter()
            .find(|(start, end, _)| *start < at && at < *end)
            .map_or(at, |(start, _, _)| start)
    }

    /// Scrubs every basic string of `document`, a TOML text as [`build`] renders it (bare keys,
    /// numbers, basic strings and comments without quotes): each string is decoded, scrubbed with
    /// [`Self::text`] and escaped again, so a secret split across an escape is still caught and
    /// the text stays valid TOML.
    pub fn document(&self, document: &str) -> String {
        if self.is_empty() {
            return document.to_string();
        }
        let mut out = String::with_capacity(document.len());
        let mut chars = document.chars();
        while let Some(c) = chars.next() {
            out.push(c);
            if c != '"' {
                continue;
            }
            let mut value = String::new();
            while let Some(c) = chars.next() {
                match c {
                    '"' => break,
                    '\\' => decode_escape(&mut chars, &mut value),
                    c => value.push(c),
                }
            }
            out.push_str(&toml_escape(&self.text(&value)));
            out.push('"');
        }
        out
    }
}

/// The forms in which `value` may stand in a decoded string of the record: as itself, escaped
/// inside a TOML basic string (in `run.toml`), and escaped inside a JSON string (in an event).
fn forms(value: &str) -> Vec<String> {
    let mut forms = vec![value.to_string(), toml_escape(value), json_escape(value)];
    forms.sort();
    forms.dedup();
    forms
}

/// `value` escaped for a TOML basic string, without the quotes.
fn toml_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{8}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// `value` escaped for a JSON string, without the quotes.
fn json_escape(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or(&quoted)
        .to_string()
}

/// Reads one escape of a TOML basic string (after its backslash) into `value`.
fn decode_escape(chars: &mut std::str::Chars<'_>, value: &mut String) {
    let hex = |chars: &mut std::str::Chars<'_>, digits: usize, value: &mut String| {
        let code: String = chars.take(digits).collect();
        match u32::from_str_radix(&code, 16).ok().and_then(char::from_u32) {
            Some(c) => value.push(c),
            None => value.push(char::REPLACEMENT_CHARACTER),
        }
    };
    match chars.next() {
        Some('b') => value.push('\u{8}'),
        Some('t') => value.push('\t'),
        Some('n') => value.push('\n'),
        Some('f') => value.push('\u{c}'),
        Some('r') => value.push('\r'),
        Some('u') => hex(chars, 4, value),
        Some('U') => hex(chars, 8, value),
        Some(c) => value.push(c),
        None => {}
    }
}

/// The record before the scrub.
fn render(facts: &[&str; 8], truncated: &[&str], events: &[&str], dropped: usize) -> String {
    let mut out = String::new();
    for (key, value) in FACTS.iter().zip(facts) {
        out.push_str(&format!("{key} = \"{}\"\n", toml_escape(value)));
    }
    let truncated: Vec<String> = truncated.iter().map(|key| format!("\"{key}\"")).collect();
    out.push_str(&format!("truncated = [{}]\n", truncated.join(", ")));
    out.push_str(&format!("events_dropped = {dropped}\n"));
    if events.is_empty() && dropped == 0 {
        out.push_str("events = []\n");
        return out;
    }
    out.push_str("events = [\n");
    if dropped > 0 {
        out.push_str(&format!("    # {dropped} earlier events dropped\n"));
    }
    for event in events {
        out.push_str(&format!("    \"{}\",\n", toml_escape(event)));
    }
    out.push_str("]\n");
    out
}

/// The first `at` bytes of `value` (a char boundary), less any part of a replaced value.
fn cut<'a>(scrub: &Scrub, value: &'a str, at: usize) -> &'a str {
    &value[..scrub.safe_cut(value, at)]
}

/// The evidence record of `input`, scrubbed by `scrub`, never longer than `max_kib` KiB (1024
/// bytes each; below 1 reads as 1). It keeps the newest events that fit, and cuts the facts only
/// when they alone do not fit.
pub fn build(input: &EvidenceInput, scrub: &Scrub, max_kib: u32) -> String {
    let cap = max_kib.max(1) as usize * 1024;
    let events: Vec<&str> = input
        .events
        .iter()
        .map(String::as_str)
        .filter(|line| !line.trim().is_empty())
        .collect();
    let mut facts = input.facts();
    // The `truncated` list holds field names only: it is added after the scrub, so a secret
    // or repository name that matches a field name never changes it.
    let finished = |facts: &[&str; 8], truncated: &[&str], dropped: usize| {
        let scrubbed = scrub.document(&render(facts, &[], &events[dropped..], dropped));
        if truncated.is_empty() {
            return scrubbed;
        }
        let names: Vec<String> = truncated.iter().map(|key| format!("\"{key}\"")).collect();
        scrubbed.replacen(
            "\ntruncated = []\n",
            &format!("\ntruncated = [{}]\n", names.join(", ")),
            1,
        )
    };
    let fits = |text: &String| text.len() <= cap;

    let whole = finished(&facts, &[], 0);
    if fits(&whole) {
        return whole;
    }
    let all = events.len();
    let facts_only = finished(&facts, &[], all);
    if all > 0 && fits(&facts_only) {
        // Dropping none does not fit, dropping all does: find the fewest to drop.
        let (mut lo, mut hi) = (0, all);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if fits(&finished(&facts, &[], mid)) {
                hi = mid;
            } else {
                lo = mid;
            }
        }
        return finished(&facts, &[], hi);
    }

    // The facts alone pass the cap: cut them, one field at a time, in a fixed order.
    let mut truncated: Vec<&str> = Vec::new();
    for index in CUT_ORDER {
        let full = facts[index];
        if full.is_empty() {
            continue;
        }
        truncated.push(FACTS[index]);
        truncated.sort_by_key(|key| FACTS.iter().position(|fact| fact == key));
        let bounds: Vec<usize> = full
            .char_indices()
            .map(|(at, _)| at)
            .chain([full.len()])
            .collect();
        let prefix = |chars: usize| cut(scrub, full, bounds[chars]);
        let with = |facts: &[&str; 8], chars: usize| {
            let mut facts = *facts;
            facts[index] = prefix(chars);
            finished(&facts, &truncated, all)
        };
        if !fits(&with(&facts, 0)) {
            facts[index] = "";
            continue;
        }
        // Keeping no char fits, keeping all does not: find a long prefix that fits.
        let (mut lo, mut hi) = (0, bounds.len() - 1);
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if fits(&with(&facts, mid)) {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        facts[index] = prefix(lo);
        return finished(&facts, &truncated, all);
    }
    // Every fact is empty: the frame alone is far below 1 KiB.
    finished(&facts, &truncated, all)
}

/// What the host answers for a tick while self-healing is off; the job's detail file does not
/// record it.
pub const OFF_TEXT: &str = "self-healing is off: no evidence written";

/// What one tick of the writer did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// No live or just-ended run: nothing is written.
    NoRun,
    /// The record is what the last successful write carried.
    Unchanged,
    /// It changed, but the last attempt was less than the interval ago.
    NotDue,
    /// An earlier write has not ended yet.
    InFlight,
    Written,
    BudgetSpent,
    NoClaim,
    Failed(String),
}

impl Outcome {
    /// One line for the job's detail file; no task text.
    pub fn text(&self) -> String {
        match self {
            Outcome::NoRun => "no live run: no evidence to write".to_string(),
            Outcome::Unchanged => "evidence unchanged: nothing written".to_string(),
            Outcome::NotDue => "evidence changed, not due yet".to_string(),
            Outcome::InFlight => "the last evidence write is still running".to_string(),
            Outcome::Written => "evidence written".to_string(),
            Outcome::BudgetSpent => "the write budget is spent: evidence skipped".to_string(),
            Outcome::NoClaim => "the lane holds no claim: no evidence written".to_string(),
            Outcome::Failed(error) => format!("the evidence write failed: {error}"),
        }
    }
}

impl From<WriteResult> for Outcome {
    fn from(result: WriteResult) -> Self {
        match result {
            WriteResult::Written => Outcome::Written,
            WriteResult::BudgetSpent => Outcome::BudgetSpent,
            WriteResult::NoClaim => Outcome::NoClaim,
            WriteResult::Failed(error) => Outcome::Failed(error),
        }
    }
}

/// What [`EvidenceWriter::begin`] decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Begin {
    /// Nothing to write (the reason).
    Skip(Outcome),
    /// Write this record; end it with [`EvidenceWriter::finish`].
    Write(String),
}

/// The write of an evidence record through the store, for [`EvidenceWriter::tick`].
pub trait EvidenceSink {
    fn write(&mut self, record: &str) -> WriteResult;
}

/// Decides when the evidence of a run is written. `now` is Unix seconds, passed in by the caller.
#[derive(Debug)]
pub struct EvidenceWriter {
    /// Seconds between attempts.
    interval: u64,
    /// What the last successful write carried.
    written: Option<String>,
    /// When the last write was handed out, whatever it gave.
    last_attempt: Option<u64>,
    in_flight: bool,
}

impl EvidenceWriter {
    /// A writer that writes at most every `every_minutes` (at least one).
    pub fn new(every_minutes: u32) -> Self {
        Self {
            interval: Self::seconds(every_minutes),
            written: None,
            last_attempt: None,
            in_flight: false,
        }
    }

    fn seconds(every_minutes: u32) -> u64 {
        u64::from(every_minutes.max(1)) * 60
    }

    /// The interval follows the settings.
    pub fn set_interval(&mut self, every_minutes: u32) {
        self.interval = Self::seconds(every_minutes);
    }

    /// Whether a write is handed out and not ended yet.
    pub fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// Whether an unforced [`Self::begin`] at `now` could hand out a write: none is in flight and
    /// the interval from the last attempt has passed. A caller that is not due skips building the
    /// record.
    pub fn due(&self, now: u64) -> bool {
        !self.in_flight
            && self
                .last_attempt
                .is_none_or(|last| now.saturating_sub(last) >= self.interval)
    }

    /// Decides at `now` what to do with `current`, the record of the live or just-ended run
    /// (`None` when there is none). `force` (at give-back) skips the interval only: an unchanged
    /// record is still not written, and never while a write is in flight. A [`Begin::Write`]
    /// marks a write in flight until [`Self::finish`], and counts as an attempt for the interval.
    pub fn begin(&mut self, now: u64, current: Option<&str>, force: bool) -> Begin {
        let Some(current) = current else {
            // No run: the next run starts from nothing written.
            self.written = None;
            self.last_attempt = None;
            return Begin::Skip(Outcome::NoRun);
        };
        if self.in_flight {
            return Begin::Skip(Outcome::InFlight);
        }
        if self.written.as_deref() == Some(current) {
            return Begin::Skip(Outcome::Unchanged);
        }
        if !force
            && self
                .last_attempt
                .is_some_and(|last| now.saturating_sub(last) < self.interval)
        {
            return Begin::Skip(Outcome::NotDue);
        }
        self.in_flight = true;
        self.last_attempt = Some(now);
        Begin::Write(current.to_string())
    }

    /// Ends the write [`Self::begin`] handed out, whatever it gave: only a written record is
    /// remembered, so one that was skipped or failed is offered again once the interval from
    /// its attempt has passed.
    pub fn finish(&mut self, record: String, result: &WriteResult) {
        self.in_flight = false;
        if *result == WriteResult::Written {
            self.written = Some(record);
        }
    }

    /// [`Self::begin`], the write through `sink` and [`Self::finish`], for a caller that writes
    /// in line.
    pub fn tick(
        &mut self,
        now: u64,
        current: Option<&str>,
        force: bool,
        sink: &mut dyn EvidenceSink,
    ) -> Outcome {
        match self.begin(now, current, force) {
            Begin::Skip(outcome) => outcome,
            Begin::Write(record) => {
                let result = sink.write(&record);
                self.finish(record, &result);
                result.into()
            }
        }
    }
}
