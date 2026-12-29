//! The scrub of printed text: the secret values a job or window holds read `<secret>`, and, with a
//! workflow host, every other repository reads `<repository N>`.
//!
//! - [`Scrub`] does the replacing, over plain text ([`Scrub::text`]) or a rendered TOML record
//!   ([`Scrub::document`]).
//! - [`for_plan`] builds the scrub of a loaded hosted plan from the environment it is given: the
//!   values of the secrets the plan names, the `owner/name` slugs of the project repository and
//!   of every code repository, and the workflow host's slug.
//! - [`for_alerts`] builds the scrub of the texts written to the alert repository: the same
//!   secrets and the alert token's value, and every repository but the alert repository.

use bongos_forge::{RepoRef, Token};
use bongos_hosted_model::generate::{ACTIONS_API_ENV, GITHUB_TOKEN_ENV};
use bongos_hosted_model::plan::{HostedPlan, SecretRole, WorkflowHost};

use crate::requirements::repo_ref_of_url;

/// What a secret value reads in the record.
pub const SECRET: &str = "<secret>";

/// The scrub of the lines printed for `plan`. `env` gives the value of a variable (the
/// environment of the caller, passed in), and `project_repository` is the project repository,
/// which the plan does not name; without it, the URL `env` gives for `tokens.project_repository`
/// stands for it, and with neither it goes unscrubbed.
///
/// The secrets are the values `env` gives for every secret the plan names (unset or empty ones
/// are skipped), except the project repository's URL, which is a name, not a credential. The
/// repositories are the project repository's slug and every code repository's slug (its URL as
/// written when it gives none), never a bare key. The workflow host is a code repository's slug,
/// or the project repository's when it hosts the workflows (unknown, it keeps no name, and every
/// code repository is private).
/// Variable names are never scrubbed.
pub fn for_plan(
    plan: &HostedPlan,
    project_repository: Option<&RepoRef>,
    env: impl Fn(&str) -> Option<String>,
) -> Scrub {
    let secrets = plan_secrets(plan, &env);
    let project = project_slug(plan, project_repository, &env);
    let repositories = plan_repositories(plan, project.as_deref());
    let host = match &plan.host {
        // The project repository hosts the workflows, and is unknown: every code repository is
        // still private, and no host form is kept.
        WorkflowHost::ProjectRepository if project.is_none() => {
            let private = repositories
                .iter()
                .filter(|item| !item.is_empty())
                .map(|item| Repository::of(item))
                .collect();
            return Scrub::of(secrets, None, private);
        }
        WorkflowHost::ProjectRepository => project,
        WorkflowHost::Repository(key) => plan
            .repositories
            .iter()
            .find(|repository| &repository.name == key)
            .map(|repository| slug_of(&repository.url)),
    };
    Scrub::new(secrets, repositories, host.as_deref())
}

/// The scrub of the texts written to the alert repository `alert_repository` (`owner/name`):
/// the values `env` gives for every secret the plan names (as [`for_plan`] finds them) and for
/// the alert token, named `alert_token` (its secret NAME, never its value); and every
/// repository of the project (the project repository, found as [`for_plan`] finds it, and every
/// code repository) reads `<repository N>`, whatever the workflow host. The alert repository is
/// the one name kept, even when it is also one of the project's repositories.
pub fn for_alerts(
    plan: &HostedPlan,
    project_repository: Option<&RepoRef>,
    alert_repository: &str,
    alert_token: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Scrub {
    let mut secrets = plan_secrets(plan, &env);
    if let Some(value) = alert_token.and_then(&env).filter(|value| !value.is_empty()) {
        secrets.push(value);
    }
    let project = project_slug(plan, project_repository, &env);
    let repositories = plan_repositories(plan, project.as_deref());
    Scrub::new(secrets, repositories, Some(alert_repository))
}

/// The values `env` gives for every secret the plan names, except the project repository's
/// URL (a name, not a credential); unset or empty ones are skipped. The actions token is among
/// them unless it is the job token, which the plan leaves out; its value is scrubbed all the
/// same, from the variables the generated workflows set for it.
fn plan_secrets(plan: &HostedPlan, env: &impl Fn(&str) -> Option<String>) -> Vec<String> {
    let job_token_names = if plan.tokens.actions_uses_job_token() {
        vec![GITHUB_TOKEN_ENV, ACTIONS_API_ENV]
    } else {
        Vec::new()
    };
    plan.secrets
        .iter()
        .filter(|secret| secret.role != SecretRole::ProjectRepository)
        .map(|secret| secret.name.as_str())
        .chain(job_token_names)
        .filter_map(env)
        .filter(|value| !value.is_empty())
        .collect()
}

/// The project repository's slug: `project_repository`, else the one of the URL `env` gives for
/// `tokens.project_repository`.
fn project_slug(
    plan: &HostedPlan,
    project_repository: Option<&RepoRef>,
    env: &impl Fn(&str) -> Option<String>,
) -> Option<String> {
    project_repository.map(RepoRef::to_string).or_else(|| {
        let url = env(plan.tokens.project_repository.as_deref()?)?;
        repo_ref_of_url(&url).map(|slug| slug.to_string())
    })
}

/// The slug of a code repository's URL, or the URL as written when it gives none.
fn slug_of(url: &str) -> String {
    repo_ref_of_url(url).map_or_else(|| url.to_string(), |slug| slug.to_string())
}

/// The project repository's slug, when known, then every code repository's.
fn plan_repositories(plan: &HostedPlan, project: Option<&str>) -> Vec<String> {
    let mut repositories: Vec<String> = project.iter().map(|slug| slug.to_string()).collect();
    repositories.extend(
        plan.repositories
            .iter()
            .map(|repository| slug_of(&repository.url)),
    );
    repositories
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

    /// This scrub, with the value of `token` as one more secret (an empty token, or one that is
    /// already a secret here, changes nothing): a forge error that echoes the token of the call
    /// reads `<secret>`.
    pub fn with_secret(mut self, token: &Token) -> Self {
        let value = token.expose();
        if value.is_empty() {
            return self;
        }
        self.secrets.extend(forms(value));
        self.secrets.sort();
        self.secrets.dedup();
        self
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

    /// `value` with every secret replaced and every repository form kept: the content of a
    /// document a hosted job lands in the project repository, which may name its own
    /// repositories but never holds a secret.
    pub fn secrets(&self, value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        let mut copied = 0;
        for (start, end) in self.secret_spans(value) {
            out.push_str(&value[copied..start]);
            out.push_str(SECRET);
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

    /// Scrubs every basic string of `document`, a TOML text as [`crate::evidence::build`]
    /// renders it (bare keys, numbers, basic strings and comments without quotes): each string is
    /// decoded, scrubbed with [`Self::text`] and escaped again, so a secret split across an escape
    /// is still caught and the text stays valid TOML.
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
pub(crate) fn toml_escape(value: &str) -> String {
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
