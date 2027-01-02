//! The sync of person alerts with the alert repository: one open issue per need, kept up to
//! date without notifications, followed up by a comment when its evidence changes or its quiet
//! period passed, and closed with a note when its need is gone.
//!
//! The host's open issues are the truth and the [`AlertsRecord`] a cache: each sync lists the
//! open issues with the alert label, keeps those whose hidden marker names this project, and
//! works from them. Every call goes through one [`CallBudget`]; a call over the budget is never
//! made and the rest waits for the next pass. The first [`ForgeError`] ends the sync as
//! unreachable. Nothing here reads the clock: `now` comes from the caller.
//!
//! Before the listing, the sync checks the alert token's reach, at most once a day: a probe of
//! the alert repository and of every repository the caller names, within its own
//! [`CallBudget`] of [`ALERT_PROBE_CALLS_PER_PASS`]. A token that can do more than manage issues
//! anywhere, or cannot list issues on the alert repository, refuses the sync (fail closed): it
//! writes nothing, and the verdict, kept in the returned record only, refuses again until a day
//! passed. A record without a token check probes first, and an ok verdict about another set of
//! repositories probes again. The probes change nothing. The same
//! daily check reads who can see the alert repository.

use std::collections::{BTreeMap, BTreeSet};

use bongos_forge::{
    CallOptions, Forge, ForgeError, IssueInfo, IssueRequest, RepoInfo, RepoRef, TokenScope,
};
use bongos_hosted_model::Alerts;

pub use crate::alert_needs::Collected;
use bongos_hosted_model::alerts::{
    ALERT_LABEL, AlertsRecord, Marker, Need, NeedKind, OpenIssue, Scrub, SyncFacts,
    SyncOutcome as Outcome, TokenCheck, Visibility, comment_due, evidence_hash, marker,
    parse_marker, render_body, render_closing, render_comment, render_duplicate, render_title,
};

/// At most this many open alert issues are listed; a listing of exactly this many opens nothing.
pub const ALERT_LIST_LIMIT: u32 = 200;
/// At most this many calls are made by one sync.
pub const ALERT_CALLS_PER_PASS: u32 = 40;
/// At most this many probe calls (one per probed repository, and the visibility read) are made
/// by one sync, apart from [`ALERT_CALLS_PER_PASS`].
pub const ALERT_PROBE_CALLS_PER_PASS: u32 = 16;
/// How long a token check or a visibility read holds, in seconds.
pub const ALERT_CHECK_EVERY: u64 = 24 * 3600;

/// The reason of a sync whose probe would not fit its budget.
const TOO_MANY: &str = "too many repositories";

/// The reason of a sync whose probe or visibility read failed with a text of the host's own.
const PROBE_FAILED: &str = "the probe failed";

/// Why an issue of a gone need is closed.
const GONE_REASON: &str = "the last pass no longer found this need";

/// A count of the calls a sync may still make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallBudget {
    left: u32,
}

impl CallBudget {
    pub fn new(limit: u32) -> CallBudget {
        CallBudget { left: limit }
    }

    /// Spends one call, or returns `false` when none is left (the call must then not be made).
    pub fn take(&mut self) -> bool {
        if self.left == 0 {
            return false;
        }
        self.left -= 1;
        true
    }

    pub fn left(&self) -> u32 {
        self.left
    }
}

/// What one sync is given.
pub struct SyncInput<'a> {
    pub forge: &'a dyn Forge,
    /// The options of every call (the alert token).
    pub call: &'a CallOptions,
    /// The alert repository.
    pub repo: &'a RepoRef,
    /// The repositories the alert token's reach is probed on besides the alert repository: the
    /// project repository and every code repository.
    pub probe_repos: Vec<RepoRef>,
    /// Whether the project repository is private, read by the caller with the pass's own call
    /// options (the alert token cannot see a private project repository); `None` when it could
    /// not be read, which counts as private.
    pub project_private: Option<bool>,
    pub project_id: &'a str,
    pub collected: &'a Collected,
    /// The last record, if any; one about another repository is ignored.
    pub record: Option<&'a AlertsRecord>,
    pub settings: &'a Alerts,
    /// The scrub of every written text.
    pub scrub: Scrub<'a>,
    /// The pass's time, unix seconds.
    pub now: u64,
}

/// What one sync did: the record to write and notes for the pass's report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SyncOutcome {
    pub record: AlertsRecord,
    pub notes: Vec<String>,
}

/// Syncs the alert repository with the pass's needs, within [`ALERT_CALLS_PER_PASS`] calls and
/// [`ALERT_PROBE_CALLS_PER_PASS`] probe calls.
pub fn sync(input: &SyncInput<'_>) -> SyncOutcome {
    sync_within(
        input,
        &mut CallBudget::new(ALERT_CALLS_PER_PASS),
        &mut CallBudget::new(ALERT_PROBE_CALLS_PER_PASS),
    )
}

/// [`sync`] within budgets the caller holds: `budget` for the issue calls and `probe` for the
/// daily token probe and visibility read.
///
/// The record's sync counts the passes in a row whose sync did not go well (a sync stopped by
/// its budget went well).
pub fn sync_within(
    input: &SyncInput<'_>,
    budget: &mut CallBudget,
    probe: &mut CallBudget,
) -> SyncOutcome {
    let prev = input
        .record
        .filter(|record| record.repository == input.repo.as_str())
        .map_or(0, |record| record.sync.failed_passes);
    let mut outcome = sync_once(input, budget, probe);
    outcome.record.sync.failed_passes = next_failed_passes(prev, outcome.record.sync.outcome);
    outcome
}

/// The failed passes in a row after one of `outcome`, `prev` before it.
fn next_failed_passes(prev: u64, outcome: Outcome) -> u64 {
    match outcome {
        Outcome::Ok => 0,
        Outcome::Unreachable | Outcome::Refused => prev.saturating_add(1),
    }
}

fn sync_once(
    input: &SyncInput<'_>,
    budget: &mut CallBudget,
    probe: &mut CallBudget,
) -> SyncOutcome {
    let mut record = input
        .record
        .filter(|record| record.repository == input.repo.as_str())
        .cloned()
        .unwrap_or_default();
    record.repository = input.repo.to_string();
    let mut notes = Vec::new();
    if let Some(end) = check_reach(input, &mut record, probe, &mut notes) {
        record.sync = end;
        return SyncOutcome { record, notes };
    }
    let mut run = Run {
        input,
        budget,
        notes,
        open: BTreeMap::new(),
        budget_noted: false,
    };
    let listed = match run
        .call(|forge| forge.issue_list(input.call, input.repo, Some(ALERT_LABEL), ALERT_LIST_LIMIT))
    {
        Ok(listed) => listed,
        Err(stop) => {
            record.sync = run.facts(Some(stop));
            return SyncOutcome {
                record,
                notes: run.notes,
            };
        }
    };
    let work = plan(input, &record, &listed, &mut run);
    let stop = run.execute(work).err();
    record.sync = run.facts(stop);
    record.open = run.open.into_values().collect();
    SyncOutcome {
        record,
        notes: run.notes,
    }
}

/// The record of a pass whose alert configuration is unusable (no usable alert repository or
/// token), so no sync ran: `prev` as it was, with a refused sync of `reason` that counts as a
/// failed pass.
pub fn unusable_record(prev: Option<&AlertsRecord>, reason: &str, now: u64) -> AlertsRecord {
    let mut record = prev.cloned().unwrap_or_default();
    record.sync = SyncFacts {
        at: now,
        outcome: Outcome::Refused,
        reason: reason.to_string(),
        failed_passes: next_failed_passes(record.sync.failed_passes, Outcome::Refused),
    };
    record
}

/// Why the sync stopped before its work was done.
enum Stop {
    Budget,
    Error(ForgeError),
}

/// One write to the alert repository.
enum Work {
    /// Close a second issue of one marker in favor of `keep`.
    Fold {
        number: u64,
        keep: u64,
    },
    Open {
        need: Need,
    },
    Close {
        /// The need key the record holds it under; `None` for an issue the record never knew.
        key: Option<String>,
        number: u64,
    },
    Comment {
        key: String,
        number: u64,
        text: String,
        hash: String,
    },
    Edit {
        key: String,
        number: u64,
        body: String,
    },
}

impl Work {
    /// The order work is done in: folds and opens first, so that silent body updates never
    /// crowd out an open or a close when the budget runs short.
    fn rank(&self) -> u8 {
        match self {
            Work::Fold { .. } => 0,
            Work::Open { .. } => 1,
            Work::Close { .. } => 2,
            Work::Comment { .. } => 3,
            Work::Edit { .. } => 4,
        }
    }
}

struct Run<'a, 'b> {
    input: &'a SyncInput<'a>,
    budget: &'b mut CallBudget,
    notes: Vec<String>,
    /// The open issues the record will hold, by need key.
    open: BTreeMap<String, OpenIssue>,
    budget_noted: bool,
}

impl Run<'_, '_> {
    /// Makes one call within the budget.
    fn call<T>(
        &mut self,
        call: impl FnOnce(&dyn Forge) -> Result<T, ForgeError>,
    ) -> Result<T, Stop> {
        if !self.budget.take() {
            if !self.budget_noted {
                self.budget_noted = true;
                self.notes.push(format!(
                    "alerts: the sync reached its limit of {ALERT_CALLS_PER_PASS} calls; the rest waits for the next pass"
                ));
            }
            return Err(Stop::Budget);
        }
        call(self.input.forge).map_err(Stop::Error)
    }

    fn facts(&mut self, stop: Option<Stop>) -> SyncFacts {
        let (outcome, reason) = match stop {
            None | Some(Stop::Budget) => (Outcome::Ok, String::new()),
            Some(Stop::Error(error)) => {
                let word = error_word(&error, self.input.scrub);
                self.notes.push(format!(
                    "alerts: the alert repository is unreachable: {word}"
                ));
                (Outcome::Unreachable, word)
            }
        };
        SyncFacts {
            at: self.input.now,
            outcome,
            reason,
            failed_passes: 0,
        }
    }

    fn execute(&mut self, mut work: Vec<Work>) -> Result<(), Stop> {
        work.sort_by_key(Work::rank);
        let input = self.input;
        for item in work {
            match item {
                Work::Fold { number, keep } => {
                    let note = (input.scrub)(&render_duplicate(keep));
                    self.call(|forge| {
                        forge.issue_close(input.call, input.repo, number, Some(&note))
                    })?;
                }
                Work::Open { need } => self.open_issue(&need)?,
                Work::Close { key, number } => {
                    let note = render_closing(GONE_REASON, input.scrub);
                    self.call(|forge| {
                        forge.issue_close(input.call, input.repo, number, Some(&note))
                    })?;
                    if let Some(key) = key {
                        self.open.remove(&key);
                    }
                }
                Work::Comment {
                    key,
                    number,
                    text,
                    hash,
                } => {
                    self.call(|forge| forge.issue_comment(input.call, input.repo, number, &text))?;
                    if let Some(issue) = self.open.get_mut(&key) {
                        issue.last_comment_at = input.now;
                        issue.evidence_hash = hash;
                    }
                }
                Work::Edit { key, number, body } => {
                    if !body.ends_with(&marker(input.project_id, &key)) {
                        self.notes.push(format!(
                            "alerts: the body of issue #{number} lost its marker; it is not written"
                        ));
                        continue;
                    }
                    self.call(|forge| {
                        forge.issue_edit_body(input.call, input.repo, number, &body)
                    })?;
                }
            }
        }
        Ok(())
    }

    fn open_issue(&mut self, need: &Need) -> Result<(), Stop> {
        let input = self.input;
        let key = need.key();
        let body = match render_body(input.project_id, need, 1, input.now, input.scrub) {
            Ok(body) if body.ends_with(&marker(input.project_id, &key)) => body,
            _ => {
                self.notes.push(format!(
                    "alerts: the text of a need lost its marker; no issue is opened for it ({})",
                    (input.scrub)(&key)
                ));
                return Ok(());
            }
        };
        let mut request = IssueRequest {
            title: render_title(need, input.scrub),
            body,
            labels: vec![ALERT_LABEL.to_string()],
            assignees: input.settings.assignees.clone(),
        };
        // A missing label is made and the open tried once more; a refused assignee opens the
        // issue unassigned. Any other failure, or a second missing label, ends the sync.
        let mut label_made = false;
        let opened = loop {
            match self.call(|forge| forge.issue_open(input.call, input.repo, &request)) {
                Ok(opened) => break opened,
                Err(Stop::Error(ForgeError::NotFound)) if !label_made => {
                    label_made = true;
                    self.call(|forge| forge.label_ensure(input.call, input.repo, ALERT_LABEL))?;
                }
                Err(Stop::Error(ForgeError::Other(text)))
                    if !request.assignees.is_empty() && refuses_assignee(&text) =>
                {
                    self.notes.push(format!(
                        "alerts: the host refused an assignee ({}); the issue of {} is opened unassigned",
                        (input.scrub)(&text),
                        (input.scrub)(&key)
                    ));
                    request.assignees.clear();
                }
                Err(stop) => return Err(stop),
            }
        };
        self.open.insert(
            key.clone(),
            OpenIssue {
                key,
                number: opened.number,
                url: opened.url,
                title: request.title,
                clear: (input.scrub)(&need.clear),
                opened_at: input.now,
                seen: 1,
                last_comment_at: input.now,
                evidence_hash: scrubbed_hash(need, input.scrub),
            },
        );
        Ok(())
    }
}

/// The work of one sync over the listed issues, and the open issues the record starts from.
fn plan(
    input: &SyncInput<'_>,
    record: &AlertsRecord,
    listed: &[IssueInfo],
    run: &mut Run<'_, '_>,
) -> Vec<Work> {
    let mut work = Vec::new();
    let at_limit = listed.len() >= ALERT_LIST_LIMIT as usize;
    if at_limit {
        run.notes.push(format!(
            "alerts: the listing holds {ALERT_LIST_LIMIT} issues, its limit; no issue is opened this pass"
        ));
    }

    // This project's listed issues by the need hash of their marker, lowest number first.
    let project = Marker::of(input.project_id, "").project;
    let mut groups: BTreeMap<String, Vec<&IssueInfo>> = BTreeMap::new();
    for issue in listed {
        if let Some(found) = parse_marker(&issue.body)
            && found.project == project
        {
            groups.entry(found.need).or_default().push(issue);
        }
    }
    for issues in groups.values_mut() {
        issues.sort_by_key(|issue| issue.number);
        let keep = issues[0].number;
        for duplicate in &issues[1..] {
            work.push(Work::Fold {
                number: duplicate.number,
                keep,
            });
        }
    }
    let need_hash = |key: &str| Marker::of(input.project_id, key).need;

    let mut handled: BTreeSet<String> = BTreeSet::new();
    let mut seen_keys: BTreeSet<String> = BTreeSet::new();
    for need in &input.collected.needs {
        let key = need.key();
        if !seen_keys.insert(key.clone()) {
            continue;
        }
        let hash = need_hash(&key);
        let recorded = record.open_issue(&key);
        let Some(issue) = groups.get(&hash).map(|issues| issues[0]) else {
            // At the limit its issue may be past the listing's end; the record's entry is kept
            // below.
            if !at_limit {
                work.push(Work::Open { need: need.clone() });
            }
            continue;
        };
        handled.insert(hash);
        let mut entry = match recorded {
            Some(recorded) => recorded.clone(),
            // Opened by a sync whose record was never saved: adopt it as told already.
            None => OpenIssue {
                key: key.clone(),
                opened_at: input.now,
                seen: 0,
                last_comment_at: input.now,
                evidence_hash: scrubbed_hash(need, input.scrub),
                ..OpenIssue::default()
            },
        };
        entry.number = issue.number;
        entry.url = issue.url.clone();
        entry.title = render_title(need, input.scrub);
        entry.clear = (input.scrub)(&need.clear);
        entry.seen += 1;
        let evidence = scrubbed_hash(need, input.scrub);
        if comment_due(
            entry.last_comment_at,
            &entry.evidence_hash,
            &evidence,
            input.now,
            u64::from(input.settings.update_every_hours),
        ) {
            work.push(Work::Comment {
                key: key.clone(),
                number: issue.number,
                text: render_comment(need, input.scrub),
                hash: evidence,
            });
        }
        match render_body(input.project_id, need, entry.seen, input.now, input.scrub) {
            Ok(body) if body != issue.body => work.push(Work::Edit {
                key: key.clone(),
                number: issue.number,
                body,
            }),
            Ok(_) => {}
            Err(_) => run.notes.push(format!(
                "alerts: the body of issue #{} lost its marker; it is not written",
                issue.number
            )),
        }
        run.open.insert(key, entry);
    }

    // A recorded issue past the listing's end may still be open: keep it, so that a later pass
    // whose listing reaches it can still close it.
    if at_limit {
        for recorded in &record.open {
            if !groups.contains_key(&need_hash(&recorded.key)) {
                run.open
                    .entry(recorded.key.clone())
                    .or_insert_with(|| recorded.clone());
            }
        }
    }

    // The listed issues of this project that no need of this pass has.
    let known: BTreeMap<String, &OpenIssue> = record
        .open
        .iter()
        .map(|issue| (need_hash(&issue.key), issue))
        .collect();
    let all_complete = NeedKind::ALL
        .iter()
        .all(|kind| input.collected.complete.contains(kind));
    for (hash, issues) in &groups {
        if handled.contains(hash) {
            continue;
        }
        let issue = issues[0];
        let Some(recorded) = known.get(hash) else {
            if all_complete {
                // Every kind was read and no need has this hash, so its need is gone.
                work.push(Work::Close {
                    key: None,
                    number: issue.number,
                });
            } else {
                run.notes.push(format!(
                    "alerts: issue #{} names a need the record does not know; it is left open",
                    issue.number
                ));
            }
            continue;
        };
        let kind = recorded
            .key
            .split_once('/')
            .and_then(|(word, _)| NeedKind::from_word(word));
        let mut kept = (*recorded).clone();
        kept.number = issue.number;
        kept.url = issue.url.clone();
        run.open.insert(kept.key.clone(), kept);
        if kind.is_some_and(|kind| input.collected.complete.contains(&kind)) {
            work.push(Work::Close {
                key: Some(recorded.key.clone()),
                number: issue.number,
            });
        }
    }
    work
}

/// Whether a check made at `checked_at` is due again by `now`: never made, a day old, or from a
/// time after `now`.
fn check_due(checked_at: u64, now: u64) -> bool {
    checked_at == 0 || now < checked_at || now - checked_at >= ALERT_CHECK_EVERY
}

/// The repositories the token is probed on: the alert repository first, then each of
/// `probe_repos` once. A refusal names one as `<repository N>`, counted from 1 in this order.
fn probed_repos(input: &SyncInput<'_>) -> Vec<RepoRef> {
    let mut repos = vec![input.repo.clone()];
    for repo in &input.probe_repos {
        if !repos.contains(repo) {
            repos.push(repo.clone());
        }
    }
    repos
}

/// A hash of the set of probed repositories, in any order; the record keeps it so that a
/// changed set is probed again, and never names them.
fn probed_hash(repos: &[RepoRef]) -> String {
    let names: BTreeSet<String> = repos.iter().map(RepoRef::to_string).collect();
    let names: Vec<String> = names.into_iter().collect();
    evidence_hash(&names)
}

/// Checks the alert token's reach and reads the visibility when they are due, and refuses
/// again within a day of a refusal. Returns the facts of a sync this ends, which then writes
/// nothing.
fn check_reach(
    input: &SyncInput<'_>,
    record: &mut AlertsRecord,
    probe: &mut CallBudget,
    notes: &mut Vec<String>,
) -> Option<SyncFacts> {
    let end = |outcome, reason: String| {
        Some(SyncFacts {
            at: input.now,
            outcome,
            reason,
            failed_passes: 0,
        })
    };
    let probed = probed_repos(input);
    let probed_hash = probed_hash(&probed);
    // An ok verdict holds only for the repositories it probed; a changed set probes again.
    let token_due = check_due(record.token.checked_at, input.now)
        || (record.token.ok && record.token.probed != probed_hash);
    if !token_due && !record.token.ok {
        notes.push(format!(
            "alerts: the alert token was refused within the last day ({}); nothing is written",
            record.token.reason
        ));
        return end(Outcome::Refused, record.token.reason.clone());
    }
    let visibility_due = check_due(record.visibility.checked_at, input.now);
    let repos = if token_due { probed } else { Vec::new() };
    let needed = repos.len() + usize::from(visibility_due);
    if needed > probe.left() as usize {
        notes.push(format!(
            "alerts: the token check needs {needed} probe calls, over its limit of {}; nothing is written",
            probe.left()
        ));
        return end(Outcome::Refused, TOO_MANY.to_string());
    }

    // A probe's own failure text may name a repository, so it is recorded as a fixed word.
    let unreachable = |error: ForgeError, notes: &mut Vec<String>| {
        let word = match error {
            ForgeError::Other(_) => PROBE_FAILED.to_string(),
            error => error_word(&error, input.scrub),
        };
        notes.push(format!(
            "alerts: the token check is unreachable: {word}; nothing is written"
        ));
        end(Outcome::Unreachable, word)
    };
    if token_due {
        let mut refusal = None;
        for (index, repo) in repos.iter().enumerate() {
            if !probe.take() {
                return end(Outcome::Refused, TOO_MANY.to_string());
            }
            let scope = match input.forge.token_probe(input.call, repo) {
                Ok(scope) => scope,
                Err(error) => return unreachable(error, notes),
            };
            if let Some(permission) = refused_permission(&scope, index == 0) {
                refusal = Some(format!("{permission} on <repository {}>", index + 1));
                break;
            }
        }
        if let Some(reason) = refusal {
            let reason = (input.scrub)(&reason);
            record.token = TokenCheck {
                checked_at: input.now,
                ok: false,
                reason: reason.clone(),
                probed: probed_hash,
            };
            notes.push(format!(
                "alerts: the alert token is refused: {reason}; nothing is written"
            ));
            return end(Outcome::Refused, reason);
        }
        record.token = TokenCheck {
            checked_at: input.now,
            ok: true,
            reason: String::new(),
            probed: probed_hash,
        };
    }

    if visibility_due {
        if !probe.take() {
            return end(Outcome::Refused, TOO_MANY.to_string());
        }
        let info = match input.forge.repo_view(input.call, input.repo) {
            Ok(info) => info,
            Err(error) => return unreachable(error, notes),
        };
        record.visibility = Visibility {
            checked_at: input.now,
            alert_public: reads_public(&info),
            project_private: input.project_private.unwrap_or(true),
        };
    }
    None
}

/// Whether anyone may read the repository; anything not plainly private counts as public.
fn reads_public(info: &RepoInfo) -> bool {
    !info.private || info.visibility == "public"
}

/// The permission that refuses the token on one repository, if any: anything beyond managing
/// issues, an answer the probe does not know, or (on the alert repository) no issue access.
pub(crate) fn refused_permission(scope: &TokenScope, alert_repo: bool) -> Option<String> {
    if scope.unknown {
        return Some("an answer the probe does not know".to_string());
    }
    if scope.contents_write {
        return Some("contents write".to_string());
    }
    if scope.secrets_read {
        return Some("secrets read".to_string());
    }
    if scope.administration {
        return Some("administration".to_string());
    }
    let broad_classic = scope.classic_scopes.iter().find(|name| {
        TokenScope {
            classic_scopes: vec![(*name).clone()],
            ..TokenScope::default()
        }
        .broader()
    });
    if let Some(name) = broad_classic {
        return Some(format!("the classic scope {name}"));
    }
    if scope.broader() {
        return Some("a permission beyond issues".to_string());
    }
    if alert_repo && !scope.usable() {
        return Some("cannot list issues".to_string());
    }
    None
}

/// Whether an open's failure is the host refusing an assignee (`gh issue create` says
/// "could not assign user: 'x' not found").
fn refuses_assignee(text: &str) -> bool {
    text.to_ascii_lowercase().contains("could not assign")
}

/// The hash of a need's evidence after the scrub.
fn scrubbed_hash(need: &Need, scrub: Scrub<'_>) -> String {
    let lines: Vec<String> = need.evidence.iter().map(|line| scrub(line)).collect();
    evidence_hash(&lines)
}

/// The word an error is recorded with.
fn error_word(error: &ForgeError, scrub: Scrub<'_>) -> String {
    match error {
        ForgeError::Offline => "offline".to_string(),
        ForgeError::NotFound => "not found".to_string(),
        ForgeError::Denied | ForgeError::Forbidden => "denied".to_string(),
        ForgeError::RateLimited { .. } => "rate limited".to_string(),
        ForgeError::Unsupported => "unsupported".to_string(),
        ForgeError::Other(text) => scrub(text),
    }
}
