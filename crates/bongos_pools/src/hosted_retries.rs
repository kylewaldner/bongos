//! The retry rounds of self-healing's exhausted fixes, swept by the dispatcher pass.
//!
//! While retries are on, each pass reads the fix queue's record fresh and looks at every root of
//! a repair chain (a self-healing item with no subject) that is exhausted, keeps a retry record
//! and has no repair still open or claimed:
//!
//! - A root whose record misses what it exhausted under gets it filled in from what the pass
//!   runs under (the commit and tree of its definitions, the release of this engine). Filling in
//!   starts no round; the next pass decides from the filled-in record.
//! - A root exhausted under an older release than this engine's (semantic version order) starts
//!   a round after that release, while `retry_on_release` is on, change rounds are left and the
//!   release has not been tried at these definitions before.
//! - Otherwise a root exhausted under a different definitions tree than the pass's starts a round
//!   after that change, while `retry_on_definitions` is on, change rounds are left and the pair of
//!   this engine's release and the new tree has not been tried.
//! - Otherwise a root whose next scheduled round is due (its `next_at` is at or before the pass's
//!   time) starts that round while scheduled rounds are left (`retry_rounds`; 0 schedules
//!   none). Change rounds do not limit it, and a root with no `next_at` waits for a change. The
//!   exhaustion that ended the chain wrote the `next_at`; a parked root gets one only while both
//!   change switches are off.
//!
//! A release round is checked first, then a definitions round, then a scheduled one; a root
//! starts at most one round per sweep.
//!
//! A round is one swap of the record ([`start_round`]): it checks again that the root is still
//! exhausted under what the pass read, with the same counters and schedule (so one `next_at`
//! starts one round), then opens the root again, closes the exhausted repairs of its chain and
//! counts the round. A lost swap decides again on the new read, so of two passes only one starts
//! the round; a read or swap that fails opens nothing and the next pass decides again. Tasks the
//! chain holds stay held until the root is done.
//!
//! A root a diagnosis parked (its reason `Diagnosis` with nothing `filed` yet) that starts no
//! round is filed ([`file_diagnosis`]): a diagnosis of the definitions into the fix queue, one of
//! the engine into `engine_queue` (none set: nothing is filed, the recorded target shows what it
//! blamed). The push and the `filed` mark are two swaps; a crash between them leaves `filed`
//! empty, and the next pass files again and folds into the same item by its dedupe value. A
//! queue that is not declared, declares no dedupe field or refuses the fields files nothing: the
//! refusal is shown on the root as a note and `filed` stays empty.

use std::collections::BTreeMap;

use anyhow::Result;
use bongos_hosted_model::{DefinitionsAt, SelfHealing};
use bongos_pools_model::{
    DIAGNOSIS_DEFINITIONS, DIAGNOSIS_ENGINE, Ended, ExhaustReason, ItemState, QueueDecl,
    ReleaseVersion, Retried, Target, Under,
};
use chrono::{DateTime, Utc};

use crate::queues::{Dedupe, REPAIR_BY, reopen};
use crate::remote_queues::{QueueRecord, RemoteQueueStore, root_index};
use crate::triggers::stamp;

/// The refusal of a diagnosis queue that declares no dedupe field.
pub const DEDUPE_REQUIRED: &str = "a diagnosis queue must declare dedupe";

/// Why a diagnosis was not filed: the queue is not declared, declares no dedupe field or refuses
/// the fields. Shown on the parked root; nothing is pushed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiagnosisRefusal(pub String);

impl std::fmt::Display for DiagnosisRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for DiagnosisRefusal {}

/// What a parked root's diagnosis files: the root's id and what the diagnosis blamed.
#[derive(Clone, Copy, Debug)]
pub struct DiagnosisFacts<'a> {
    pub subject: &'a str,
    pub target: Target,
}

/// What a filed diagnosis came to: the item written (`queue#seq`), and whether the push folded
/// into a live item with the same dedupe value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Filed {
    pub name: String,
    pub folded: bool,
}

/// The word for `target` in a diagnosis item's fields and dedupe value.
fn target_word(target: Target) -> &'static str {
    match target {
        Target::Engine => "engine",
        Target::Definitions => "definitions",
    }
}

/// The fields a diagnosis of `facts` files into `decl`: `target`, `reason` (the declared
/// diagnosis name), `subject` (the root's id) and, in the field `decl` dedupes on,
/// `diagnosis-<root id>-<target>`. A refusal when `decl` declares no dedupe field or its fields
/// refuse these.
fn diagnosis_fields(
    decl: &QueueDecl,
    facts: &DiagnosisFacts<'_>,
) -> Result<BTreeMap<String, String>, DiagnosisRefusal> {
    let Some(dedupe) = decl.dedupe.as_deref() else {
        return Err(DiagnosisRefusal(DEDUPE_REQUIRED.to_string()));
    };
    let target = target_word(facts.target);
    let reason = match facts.target {
        Target::Engine => DIAGNOSIS_ENGINE,
        Target::Definitions => DIAGNOSIS_DEFINITIONS,
    };
    let mut fields = BTreeMap::from([
        ("target".to_string(), target.to_string()),
        ("reason".to_string(), reason.to_string()),
        ("subject".to_string(), facts.subject.to_string()),
    ]);
    fields.insert(
        dedupe.to_string(),
        format!("diagnosis-{}-{target}", facts.subject),
    );
    // No field of a diagnosis is a task, so no task is ever looked up.
    bongos_pools_model::check_fields(decl, &fields, |_| false).map_err(DiagnosisRefusal)?;
    Ok(fields)
}

/// Files the diagnosis of `facts` into the queue `decl` declares, in `store`'s own swap: a plain
/// item (no seed, no heal, no repair chain, no retry record, so a diagnosis never files one of
/// its own) that folds by its dedupe value into a live item filed before, keeping `kept` stops.
/// A [`DiagnosisRefusal`] when the queue declares no dedupe field or refuses the fields, with
/// nothing pushed; another error when the swap failed.
pub async fn file_diagnosis(
    store: &RemoteQueueStore,
    decl: &QueueDecl,
    facts: &DiagnosisFacts<'_>,
    kept: usize,
) -> Result<Filed> {
    let fields = diagnosis_fields(decl, facts)?;
    let dedupe = Dedupe {
        decl,
        kept,
        seed: None,
        heal: None,
    };
    let pushed = store
        .enqueue_folding(
            &decl.name,
            &bongos_work_model::new_id(),
            fields,
            None,
            REPAIR_BY,
            Some(dedupe),
            |_, _, _| Ok(()),
        )
        .await?;
    Ok(Filed {
        name: bongos_pools_model::links::item_name(&pushed.item),
        folded: pushed.folded,
    })
}

/// A parked root whose diagnosis is not filed yet, as the sweep read it.
#[derive(Clone, Debug)]
struct Unfiled {
    id: String,
    seq: u64,
    name: String,
    target: Target,
}

/// The root at `index` as a parked root still to file: exhausted by a diagnosis with nothing
/// `filed`. `None` for any other item.
fn unfiled_root(record: &QueueRecord, index: usize) -> Option<Unfiled> {
    let item = &record.items[index].item;
    let retry = item.healing.as_ref()?.retry.as_ref()?;
    let ExhaustReason::Diagnosis {
        target,
        filed: None,
    } = retry.reason
    else {
        return None;
    };
    exhausted_root(record, index)?;
    Some(Unfiled {
        id: item.id.clone(),
        seq: item.seq,
        name: bongos_pools_model::links::item_name(item),
        target,
    })
}

/// The index of `root` in `record` while it is still parked with nothing filed.
fn still_unfiled(record: &QueueRecord, root: &Unfiled) -> Option<usize> {
    let index = record
        .items
        .iter()
        .position(|remote| remote.item.id == root.id && remote.item.seq == root.seq)?;
    unfiled_root(record, index)
        .filter(|now| now.target == root.target)
        .map(|_| index)
}

/// Writes `filed` on `root` of `queue` in one swap, while it is still parked with nothing filed;
/// whether it wrote (a second filer that wrote first leaves nothing to write).
async fn mark_filed(
    store: &RemoteQueueStore,
    queue: &str,
    root: &Unfiled,
    filed: &str,
) -> Result<bool> {
    let written = store
        .change(queue, "recording the filed diagnosis in", |record| {
            let Some(index) = still_unfiled(record, root) else {
                return Ok(None);
            };
            let retry = record.items[index]
                .item
                .healing
                .as_mut()
                .and_then(|healing| healing.retry.as_mut());
            if let Some(retry) = retry {
                retry.reason = ExhaustReason::Diagnosis {
                    target: root.target,
                    filed: Some(filed.to_string()),
                };
            }
            Ok(Some(()))
        })
        .await?;
    Ok(written.is_some())
}

/// Shows `refusal` on `root` of `queue` as a note, in one swap, while it is still parked with
/// nothing filed and its latest note does not say it already; whether it wrote.
async fn show_refusal(
    store: &RemoteQueueStore,
    queue: &str,
    root: &Unfiled,
    refusal: &DiagnosisRefusal,
    at: &str,
) -> Result<bool> {
    let text = format!("the diagnosis was not filed: {refusal}");
    let written = store
        .change(queue, "showing a diagnosis refusal in", |record| {
            let Some(index) = still_unfiled(record, root) else {
                return Ok(None);
            };
            let item = &mut record.items[index].item;
            if item.link_notes.last().is_some_and(|note| note.text == text) {
                return Ok(None);
            }
            item.push_note(text.clone(), at);
            Ok(Some(()))
        })
        .await?;
    Ok(written.is_some())
}

/// Files the diagnosis of `root`, parked in the fix queue `queue`, and records what it filed; the
/// note line it made, if any. A definitions diagnosis files into `queue`, an engine one into
/// `settings.engine_queue` (none set: nothing). A refusal is shown on the root; a failed swap is
/// logged and leaves `filed` empty for the next pass.
async fn file_root(
    store: &RemoteQueueStore,
    decls: &[QueueDecl],
    settings: &SelfHealing,
    queue: &str,
    root: &Unfiled,
    at: &str,
) -> Option<String> {
    let into = match root.target {
        Target::Definitions => queue,
        Target::Engine => settings.engine_queue.as_deref()?,
    };
    let facts = DiagnosisFacts {
        subject: &root.id,
        target: root.target,
    };
    let kept = usize::try_from(settings.stops_kept).unwrap_or(usize::MAX);
    let filed = match decls.iter().find(|decl| decl.name == into) {
        Some(decl) => file_diagnosis(store, decl, &facts, kept).await,
        None => Err(DiagnosisRefusal(format!("queue {into} is not declared")).into()),
    };
    let outcome = match filed {
        Ok(filed) => match mark_filed(store, queue, root, &filed.name).await {
            Ok(true) => Ok(Some(format!(
                "filed the diagnosis of {} as {}",
                root.name, filed.name
            ))),
            Ok(false) => Ok(None),
            Err(error) => Err(error),
        },
        Err(error) => match error.downcast::<DiagnosisRefusal>() {
            Ok(refusal) => match show_refusal(store, queue, root, &refusal, at).await {
                Ok(true) => Ok(Some(format!(
                    "the diagnosis of {} was not filed: {refusal}",
                    root.name
                ))),
                Ok(false) => Ok(None),
                Err(error) => Err(error),
            },
            Err(error) => Err(error),
        },
    };
    outcome.unwrap_or_else(|error| {
        log::warn!(
            "queues: the diagnosis of {} was not filed ({error:#}); the next pass files it",
            root.name
        );
        None
    })
}

/// An exhausted root as the sweep read it: which item, and the record a round re-checks.
#[derive(Clone, Debug)]
struct Seen {
    id: String,
    seq: u64,
    name: String,
    under: Under,
    rounds: u32,
    change_rounds: u32,
    next_at: Option<u64>,
    tried: Vec<Under>,
}

/// A round to start: what started it, the release it must run on, and the release and
/// definitions it runs under (recorded as tried).
struct Round {
    kind: Retried,
    round_release: Option<String>,
    pair: Under,
}

impl Round {
    /// What started the round, in words: `release 0.44.0`.
    fn words(&self) -> String {
        match &self.kind {
            Retried::Release { release, .. } => format!("release {release}"),
            Retried::Definitions { tree, .. } => {
                format!("definitions {}", tree.chars().take(7).collect::<String>())
            }
            Retried::Schedule { round, .. } => format!("scheduled round {round}"),
        }
    }
}

/// Whether an engine running `own_release` may take `item`: one with no `round_release` always,
/// one with a `round_release` only when `own_release` parses and is not older than it. An engine
/// with no release (a dev build) or an unparsable one skips a round's root, and so does one older
/// than the release the round must run on.
pub fn may_take(item: &bongos_pools_model::Item, own_release: Option<&str>) -> bool {
    let Some(required) = item
        .healing
        .as_ref()
        .and_then(|healing| healing.retry.as_ref())
        .and_then(|retry| retry.round_release.as_deref())
    else {
        return true;
    };
    let Some(own) = own_release.and_then(ReleaseVersion::parse) else {
        return false;
    };
    match ReleaseVersion::parse(required) {
        Some(required) => own >= required,
        None => false,
    }
}

/// Whether the chain of the root at `index` has a repair still open or claimed.
fn live_repair(record: &QueueRecord, index: usize) -> bool {
    record.items.iter().enumerate().any(|(other, remote)| {
        other != index
            && matches!(remote.item.state, ItemState::Open | ItemState::Claimed)
            && root_index(record, &remote.item) == Some(index)
    })
}

/// The item at `index` as a root the sweep looks at: a self-healing item with no subject,
/// exhausted, with a retry record and no live repair. `None` for any other item.
fn exhausted_root(record: &QueueRecord, index: usize) -> Option<Seen> {
    let item = &record.items[index].item;
    let healing = item.healing.as_ref()?;
    let retry = healing.retry.as_ref()?;
    if item.state != ItemState::Exhausted || healing.subject.is_some() || live_repair(record, index)
    {
        return None;
    }
    Some(Seen {
        id: item.id.clone(),
        seq: item.seq,
        name: bongos_pools_model::links::item_name(item),
        under: retry.under.clone().unwrap_or_default(),
        rounds: retry.rounds,
        change_rounds: retry.change_rounds,
        next_at: retry.next_at,
        tried: retry.tried.clone(),
    })
}

/// Fills in what `under` misses from the pass's `definitions` and this engine's `own_release`;
/// whether anything was filled in.
fn backfill(
    under: &mut Under,
    definitions: Option<&DefinitionsAt>,
    own_release: Option<&str>,
) -> bool {
    let mut filled = false;
    if let Some(at) = definitions {
        if under.commit.is_none() {
            under.commit = Some(at.commit.clone());
            filled = true;
        }
        if under.tree.is_none() {
            under.tree = Some(at.tree.clone());
            filled = true;
        }
    }
    if under.release.is_none()
        && let Some(release) = own_release
    {
        under.release = Some(release.to_string());
        filled = true;
    }
    filled
}

/// The round a new release starts for `root`: while `retry_on_release` is on, `own_release`
/// parses as a release newer than the one the root exhausted under, change rounds are left and
/// the release has not been tried at the pass's definitions. `None` otherwise.
fn release_round(
    settings: &SelfHealing,
    own_release: Option<&str>,
    definitions: Option<&DefinitionsAt>,
    root: &Seen,
    at: &str,
) -> Option<Round> {
    if !settings.retry_on_release || root.change_rounds >= settings.change_rounds {
        return None;
    }
    let own = own_release?;
    let newer = ReleaseVersion::parse(own)?;
    let under = ReleaseVersion::parse(root.under.release.as_deref()?)?;
    if newer <= under {
        return None;
    }
    let pair = Under {
        release: Some(own.to_string()),
        commit: definitions
            .map(|at| at.commit.clone())
            .or_else(|| root.under.commit.clone()),
        tree: definitions
            .map(|at| at.tree.clone())
            .or_else(|| root.under.tree.clone()),
    };
    if root
        .tried
        .iter()
        .any(|tried| tried.release == pair.release && tried.tree == pair.tree)
    {
        return None;
    }
    Some(Round {
        kind: Retried::Release {
            release: own.to_string(),
            at: at.to_string(),
        },
        round_release: Some(own.to_string()),
        pair,
    })
}

/// The round a changed definitions tree starts for `root`: while `retry_on_definitions` is on,
/// the pass read `definitions`, its tree differs from the one the root exhausted under (a root
/// with no tree is filled in, never reopened), change rounds are left and the pair of
/// `own_release` and the new tree has not been tried. `None` otherwise.
fn definitions_round(
    settings: &SelfHealing,
    own_release: Option<&str>,
    definitions: Option<&DefinitionsAt>,
    root: &Seen,
    at: &str,
) -> Option<Round> {
    if !settings.retry_on_definitions || root.change_rounds >= settings.change_rounds {
        return None;
    }
    let definitions = definitions?;
    let old_tree = root.under.tree.as_deref()?;
    if old_tree == definitions.tree {
        return None;
    }
    let pair = Under {
        release: own_release.map(str::to_string),
        commit: Some(definitions.commit.clone()),
        tree: Some(definitions.tree.clone()),
    };
    if root
        .tried
        .iter()
        .any(|tried| tried.release == pair.release && tried.tree == pair.tree)
    {
        return None;
    }
    Some(Round {
        kind: Retried::Definitions {
            tree: definitions.tree.clone(),
            at: at.to_string(),
        },
        round_release: own_release.map(str::to_string),
        pair,
    })
}

/// The scheduled round due for `root` at `now` (Unix seconds): its `next_at` is at or before
/// `now` and fewer than `retry_rounds` scheduled rounds have run, whatever change rounds are
/// left. It runs under `own_release` at the pass's `definitions` (the root's own where the pass
/// read none). `None` otherwise.
fn scheduled_round(
    settings: &SelfHealing,
    own_release: Option<&str>,
    definitions: Option<&DefinitionsAt>,
    root: &Seen,
    now: u64,
    at: &str,
) -> Option<Round> {
    let next_at = root.next_at?;
    if next_at > now || root.rounds >= settings.retry_rounds {
        return None;
    }
    let pair = Under {
        release: own_release.map(str::to_string),
        commit: definitions
            .map(|at| at.commit.clone())
            .or_else(|| root.under.commit.clone()),
        tree: definitions
            .map(|at| at.tree.clone())
            .or_else(|| root.under.tree.clone()),
    };
    Some(Round {
        kind: Retried::Schedule {
            round: root.rounds.saturating_add(1),
            at: at.to_string(),
        },
        round_release: own_release.map(str::to_string),
        pair,
    })
}

/// Starts `round` for `root` of `queue` in one swap of the record read: when the root is still
/// exhausted under what the sweep read, with the same counters, the same `next_at` and no live
/// repair, it is open
/// again with no attempt and no environment ends counted, the schedule the last round wrote is
/// cleared, each exhausted repair of its chain is closed as superseded, and the round is counted
/// and recorded as tried (the last `change_rounds` kept). Answers whether it started the round;
/// nothing is written when the root changed since it was read.
async fn start_round(
    store: &RemoteQueueStore,
    queue: &str,
    root: &Seen,
    round: &Round,
    change_rounds: u32,
    at: &str,
) -> Result<bool> {
    let why = format!("superseded by the round after {}", round.words());
    let started = store
        .change(queue, "starting a retry round in", |record| {
            let Some(index) = record
                .items
                .iter()
                .position(|remote| remote.item.id == root.id && remote.item.seq == root.seq)
            else {
                return Ok(None);
            };
            let still = exhausted_root(record, index).is_some_and(|now| {
                now.under == root.under
                    && now.rounds == root.rounds
                    && now.change_rounds == root.change_rounds
                    && now.next_at == root.next_at
            });
            if !still {
                return Ok(None);
            }
            let repairs: Vec<usize> = (0..record.items.len())
                .filter(|&other| {
                    other != index
                        && record.items[other].item.state == ItemState::Exhausted
                        && root_index(record, &record.items[other].item) == Some(index)
                })
                .collect();
            for other in repairs {
                let repair = &mut record.items[other].item;
                repair.state = ItemState::Closed;
                repair.claim = None;
                repair.ended = Some(Ended {
                    by: REPAIR_BY.to_string(),
                    at: at.to_string(),
                    why: why.clone(),
                });
            }
            let remote = &mut record.items[index];
            remote.holder = None;
            remote.run = None;
            let item = &mut remote.item;
            reopen(item);
            let healing = item.healing.get_or_insert_with(Default::default);
            healing.environment_count = 0;
            let retry = healing.retry.get_or_insert_with(Default::default);
            retry.next_at = None;
            retry.spent = false;
            match &round.kind {
                Retried::Schedule { .. } => retry.rounds = retry.rounds.saturating_add(1),
                Retried::Release { .. } | Retried::Definitions { .. } => {
                    retry.change_rounds = retry.change_rounds.saturating_add(1)
                }
            }
            retry.retried = Some(round.kind.clone());
            retry.round_release = round.round_release.clone();
            retry.tried.push(round.pair.clone());
            let extra = retry
                .tried
                .len()
                .saturating_sub(usize::try_from(change_rounds).unwrap_or(usize::MAX));
            retry.tried.drain(..extra);
            Ok(Some(()))
        })
        .await?;
    Ok(started.is_some())
}

/// Sweeps the retry records of self-healing's fix queue in `store` at `now` (Unix seconds), for
/// an engine running `own_release` (none on a dev build) at the pass's `definitions`, under
/// `settings`; the note lines of the rounds it started (`retried <item> after release 0.44.0`,
/// `retried <item> after scheduled round 2`), then of the diagnoses it filed or was refused
/// (into the queues `decls` declares) for parked roots that started no round.
/// Nothing while retries are off. An error when the record could not be read or filled in; a
/// round or filing whose swap fails is logged and left for the next pass.
pub async fn sweep(
    store: &RemoteQueueStore,
    decls: &[QueueDecl],
    definitions: Option<&DefinitionsAt>,
    settings: &SelfHealing,
    own_release: Option<&str>,
    now: u64,
) -> Result<Vec<String>> {
    if !settings.retries_on() {
        return Ok(Vec::new());
    }
    let Some(queue) = settings.queue.as_deref() else {
        return Ok(Vec::new());
    };
    if let Err(error) = store.settle_healed(queue).await {
        log::warn!(
            "queues: settling the healed fixes of {queue} failed ({error:#}); the next pass tries again"
        );
    }
    let mut seen: Vec<Seen> = Vec::new();
    let mut unfiled: Vec<Unfiled> = Vec::new();
    store
        .change(queue, "filling in the retry records of", |record| {
            seen.clear();
            unfiled.clear();
            let mut filled = false;
            for index in 0..record.items.len() {
                let Some(root) = exhausted_root(record, index) else {
                    continue;
                };
                unfiled.extend(unfiled_root(record, index));
                let under = record.items[index]
                    .item
                    .healing
                    .as_mut()
                    .and_then(|healing| healing.retry.as_mut())
                    .map(|retry| retry.under.get_or_insert_with(Default::default));
                if let Some(under) = under
                    && backfill(under, definitions, own_release)
                {
                    filled = true;
                    continue;
                }
                seen.push(root);
            }
            Ok(filled.then_some(()))
        })
        .await?;
    let at = stamp(
        &DateTime::<Utc>::from_timestamp(i64::try_from(now).unwrap_or(i64::MAX), 0)
            .unwrap_or_default(),
    );
    let mut lines = Vec::new();
    let mut started: Vec<(String, u64)> = Vec::new();
    for root in &seen {
        let Some(round) = release_round(settings, own_release, definitions, root, &at)
            .or_else(|| definitions_round(settings, own_release, definitions, root, &at))
            .or_else(|| scheduled_round(settings, own_release, definitions, root, now, &at))
        else {
            continue;
        };
        match start_round(store, queue, root, &round, settings.change_rounds, &at).await {
            Ok(true) => {
                started.push((root.id.clone(), root.seq));
                lines.push(format!("retried {} after {}", root.name, round.words()));
            }
            Ok(false) => {}
            Err(error) => log::warn!(
                "queues: the retry round of {} was not started ({error:#}); the next pass decides again",
                root.name
            ),
        }
    }
    for root in &unfiled {
        if started.contains(&(root.id.clone(), root.seq)) {
            continue;
        }
        lines.extend(file_root(store, decls, settings, queue, root, &at).await);
    }
    Ok(lines)
}
