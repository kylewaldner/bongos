//! The timers of a project's triggers, in the process that writes the project.
//!
//! - One scheduler task per project ([`Triggers::run_scheduler`]) sweeps the timer triggers at
//!   once, then sleeps until the earliest next slot or 60 seconds, whichever is sooner, with
//!   gpui's timer, and sweeps again. Each sweep reads the injected clock again, so a clock that
//!   jumps moves the next slot instead of firing a slot twice (a slot at or before `last_slot`
//!   is a duplicate). Dropping the task stops it: no claim begins after that.
//! - A sweep ([`Triggers::sweep`]) of a timer trigger: its effective schedule is the profile's
//!   (with the profile's `catch_up` when it sets one), else its declaration's. A slot after
//!   `last_slot`, not later than now and not older than `triggers.scheduled_tolerance_minutes`
//!   is due and fires once (the latest such slot); older slots are missed. Without `catch_up`
//!   the missed slots are recorded `missed 03:00, not caught up` and `last_slot` moves past them,
//!   but never past a due slot; with `catch_up` the latest missed slot fires once when none is
//!   due. A trigger with no record fires its first due slot, and an `every` timer counts its
//!   slots from its first evaluation (recorded as `first_evaluated`) until it fires.
//! - [`TriggerBook`] keeps the triggers of each project this process writes, with their
//!   scheduler: one per project.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

use bongos_pools_model::{
    Action, EffectiveSchedule, On, Schedule, TriggerDecl, decide_slots, effective_schedule, missed_note,
    next_slot,
};
use chrono::{DateTime, FixedOffset, Local, TimeZone, Utc};
use gpui::{App, Task};

use crate::triggers::{
    FiringKind, HistoryEntry, TriggerEvent, TriggerRecord, Triggers, get_record, put_record, stamp,
};
use crate::{FireOutcome, Firing};

/// The longest the scheduler sleeps between two sweeps.
pub const WAKE_AT_MOST: Duration = Duration::from_secs(60);

/// The most slots one sweep of a trigger looks at from its `last_slot` on; past them it looks
/// only at the slots just before the tolerance.
pub(crate) const MAX_SLOTS: usize = 1000;

/// The most missed slots one sweep records one by one in a trigger's history.
const MISSED_NOTES: usize = 10;

/// The time zone the `at` times of timers are read in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Zone {
    /// This machine's local time.
    Local,
    Fixed(FixedOffset),
}

/// The next slot of `schedule` strictly after `after`, in `zone`; `anchor` is the last slot that
/// fired (or the first evaluation), which an `every` schedule counts from.
pub fn slot_after(
    schedule: &Schedule,
    after: &DateTime<Utc>,
    anchor: &DateTime<Utc>,
    zone: Zone,
) -> Option<DateTime<Utc>> {
    fn within<Tz: TimeZone>(
        tz: &Tz,
        schedule: &Schedule,
        after: &DateTime<Utc>,
        anchor: &DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        next_slot(
            schedule,
            &after.with_timezone(tz),
            &anchor.with_timezone(tz),
        )
        .map(|slot| slot.with_timezone(&Utc))
    }
    match zone {
        Zone::Local => within(&Local, schedule, after, anchor),
        Zone::Fixed(offset) => within(&offset, schedule, after, anchor),
    }
}

/// The note of a missed `slot`, its time of day in `zone`.
pub fn missed_text(slot: &DateTime<Utc>, zone: Zone) -> String {
    match zone {
        Zone::Local => missed_note(&slot.with_timezone(&Local)),
        Zone::Fixed(offset) => missed_note(&slot.with_timezone(&offset)),
    }
}

/// The time of day of `slot` in `zone`, such as `03:00`.
pub fn slot_label(slot: &DateTime<Utc>, zone: Zone) -> String {
    match zone {
        Zone::Local => slot.with_timezone(&Local).format("%H:%M").to_string(),
        Zone::Fixed(offset) => slot.with_timezone(&offset).format("%H:%M").to_string(),
    }
}

/// The slots of `schedule` in `(after, until]`, the earliest `cap` of them, and whether there
/// are more.
pub(crate) fn slots_between(
    schedule: &Schedule,
    after: DateTime<Utc>,
    until: DateTime<Utc>,
    anchor: &DateTime<Utc>,
    zone: Zone,
    cap: usize,
) -> (Vec<DateTime<Utc>>, bool) {
    let mut slots = Vec::new();
    let mut from = after;
    while let Some(slot) = slot_after(schedule, &from, anchor, zone) {
        if slot > until {
            return (slots, false);
        }
        if slots.len() == cap {
            return (slots, true);
        }
        slots.push(slot);
        from = slot;
    }
    (slots, false)
}

/// A span that holds the latest slots of `schedule` before any time.
pub(crate) fn tail_window(schedule: &Schedule) -> chrono::Duration {
    match schedule {
        Schedule::At { .. } => chrono::Duration::days(9),
        Schedule::Every(interval) => chrono::Duration::from_std(*interval)
            .unwrap_or(chrono::Duration::days(1))
            .checked_mul(2)
            .unwrap_or(chrono::Duration::days(1)),
    }
}

/// The timer of a trigger the scheduler fires: any action on a timer.
fn timer_of(decl: &TriggerDecl) -> Option<&Schedule> {
    match &decl.on {
        On::Timer(schedule) => Some(schedule),
        _ => None,
    }
}

impl Triggers {
    /// The effective schedule of timer trigger `decl`: the profile's, else its own.
    pub fn effective(&self, decl: &TriggerDecl) -> Option<EffectiveSchedule> {
        let On::Timer(default) = &decl.on else {
            return None;
        };
        let profile = self
            .0
            .parts
            .profile
            .as_ref()
            .and_then(|profile| profile.schedule(self.project(), &decl.name));
        Some(effective_schedule(profile.as_ref(), default, decl.catch_up))
    }

    /// The latest slot of trigger `name`'s effective schedule that is not later than now and not
    /// older than the tolerance: the slot a scheduled firing from outside the scheduler fires.
    /// `None` when no slot is in that window (or `name` is no timer).
    pub fn scheduled_slot(&self, name: &str) -> Option<DateTime<Utc>> {
        let decl = self.decl(name)?;
        let schedule = self.effective(&decl)?;
        let record = self.record(name).ok().flatten().unwrap_or_default();
        let now = self.now();
        let anchor = record
            .last_fired()
            .or(record.first_evaluated())
            .unwrap_or(now);
        let oldest_due = now - self.tolerance();
        let (slots, _) = slots_between(
            &schedule.schedule,
            oldest_due - chrono::Duration::seconds(1),
            now,
            &anchor,
            self.0.parts.zone,
            usize::MAX,
        );
        slots.last().cloned()
    }

    /// The next slot of trigger `name`'s effective schedule after now; `None` for a trigger with no
    /// timer or no next slot.
    pub fn next_slot(&self, name: &str) -> Option<DateTime<Utc>> {
        let decl = self.decl(name)?;
        let schedule = self.effective(&decl)?;
        let record = self.record(name).ok().flatten().unwrap_or_default();
        let now = self.now();
        let anchor = record
            .last_fired()
            .or(record.first_evaluated())
            .unwrap_or(now);
        slot_after(&schedule.schedule, &now, &anchor, self.0.parts.zone)
    }

    fn tolerance(&self) -> chrono::Duration {
        chrono::Duration::minutes(i64::from(self.limits().tolerance_minutes))
    }

    /// Sweeps every timer trigger once: fires its due slot and records its missed ones. How
    /// long until the earliest next slot; `None` when no timer has one.
    pub fn sweep(&self, cx: &mut App) -> Option<Duration> {
        if !self.hosted_role().sweeps_timers() {
            return None;
        }
        let now = self.now();
        let mut next: Option<DateTime<Utc>> = None;
        let hosted_runner = self.hosted_trigger_runner();
        let scope = bongos_lanes::EngineScope::current(cx);
        for decl in self.decls().iter() {
            if timer_of(decl).is_none() {
                continue;
            }
            if matches!(decl.action, Action::Workflow { .. })
                && let Some(label) = hosted_runner.as_deref()
                && scope.runner.as_deref() != Some(label)
            {
                log::debug!(
                    "triggers: {}: {}: runs on hosted runner {label}, not swept here",
                    self.project(),
                    decl.name
                );
                continue;
            }
            let Some(schedule) = self.effective(decl) else {
                continue;
            };
            if let Some(slot) = self.sweep_one(decl, &schedule, now, cx) {
                next = Some(next.map_or(slot, |next| next.min(slot)));
            }
        }
        next.map(|next| (next - now).to_std().unwrap_or(Duration::ZERO))
    }

    /// One trigger's part of a sweep at `now`; its next slot after now.
    fn sweep_one(
        &self,
        decl: &TriggerDecl,
        schedule: &EffectiveSchedule,
        now: DateTime<Utc>,
        cx: &mut App,
    ) -> Option<DateTime<Utc>> {
        let name = decl.name.as_str();
        let project = self.project().to_string();
        let record = match self.record(name) {
            Ok(record) => record.unwrap_or_default(),
            Err(error) => {
                log::error!("triggers: {project}: reading {name}: {error:#}");
                return None;
            }
        };
        let first = match record.first_evaluated() {
            Some(first) => Some(first),
            None if record.last_fired().is_none() => {
                self.note_first_evaluation(name, now);
                None
            }
            None => None,
        };
        let anchor = record.last_fired().or(first).unwrap_or(now);
        let zone = self.0.parts.zone;
        let last_slot = record.last_slot();
        let tolerance = self.tolerance();
        let oldest_due = now - tolerance;
        let lower = match last_slot {
            Some(last) => last,
            None => first.unwrap_or(now).min(oldest_due) - chrono::Duration::seconds(1),
        };
        let (mut slots, more) =
            slots_between(&schedule.schedule, lower, now, &anchor, zone, MAX_SLOTS);
        if more {
            let tail = (now - tail_window(&schedule.schedule)).max(lower);
            slots.extend(slots_between(&schedule.schedule, tail, now, &anchor, zone, MAX_SLOTS).0);
        }
        let decision = decide_slots(
            &slots,
            last_slot.as_ref(),
            &now,
            self.limits().tolerance_minutes,
            schedule.catch_up,
        );
        if let Some(through) = decision.missed.iter().max().cloned() {
            let noted = if schedule.catch_up {
                Vec::new()
            } else {
                decision.missed.clone()
            };
            self.record_missed(name, through, &noted);
        }
        if let Some(slot) = decision.fire {
            match self.remote_marks() {
                None => self.fire_scheduled(name, slot, cx),
                // The mark is swapped first; this engine fires only when its swap won.
                Some(marks) => {
                    let triggers = self.clone();
                    let name = name.to_string();
                    let async_cx = cx.to_async();
                    cx.foreground_executor()
                        .spawn(async move {
                            let fired = marks
                                .fire_due(&name, slot, || async {
                                    async_cx.update(|cx| triggers.fire_scheduled(&name, slot, cx))
                                })
                                .await;
                            if let Err(error) = fired {
                                log::warn!(
                                    "triggers: {project}: marking {name} at {}: {error:#}",
                                    stamp(&slot)
                                );
                            }
                        })
                        .detach();
                }
            }
        }
        slot_after(&schedule.schedule, &now, &anchor, zone)
    }

    /// Fires trigger `name` for `slot` and logs a refusal or failure.
    fn fire_scheduled(&self, name: &str, slot: DateTime<Utc>, cx: &mut App) {
        match self.fire(name, Firing::Scheduled { slot }, cx) {
            FireOutcome::Refused { why } | FireOutcome::Failed { why } => {
                log::warn!(
                    "triggers: {}: firing {name} at {}: {why}",
                    self.project(),
                    stamp(&slot)
                )
            }
            _ => {}
        }
    }

    /// Records the first evaluation of trigger `name` at `now`, unless one is recorded.
    fn note_first_evaluation(&self, name: &str, now: DateTime<Utc>) {
        let Some(writer) = self.writer() else {
            return;
        };
        let written = writer.transact(|tx| {
            let mut record = get_record(tx, name)?.unwrap_or_default();
            if record.first_evaluated.is_some() || record.last_fired.is_some() {
                return Ok(());
            }
            record.first_evaluated = Some(stamp(&now));
            put_record(tx, name, &record)
        });
        if let Err(error) = written {
            log::error!(
                "triggers: {}: recording the first evaluation of {name}: {error:#}",
                self.project()
            );
        }
    }

    /// Moves `last_slot` of trigger `name` up to `through` (never back) and records each slot of
    /// `noted` missed, in one transaction; tells the listeners of the recorded ones.
    fn record_missed(&self, name: &str, through: DateTime<Utc>, noted: &[DateTime<Utc>]) {
        let Some(writer) = self.writer() else {
            return;
        };
        let zone = self.0.parts.zone;
        let at = stamp(&self.now());
        let limit = self.limits().history_limit;
        let shown: Vec<DateTime<Utc>> = noted
            .iter()
            .rev()
            .take(MISSED_NOTES)
            .rev()
            .cloned()
            .collect();
        let written = writer.transact(|tx| {
            let mut record: TriggerRecord = get_record(tx, name)?.unwrap_or_default();
            if record.last_slot().is_some_and(|last| last >= through) {
                return Ok(false);
            }
            record.last_slot = Some(stamp(&through));
            for slot in &shown {
                record.push_history(
                    HistoryEntry {
                        at: at.clone(),
                        firing: FiringKind::Missed,
                        slot: Some(stamp(slot)),
                        key: None,
                        by: None,
                        run: None,
                        result: None,
                        note: Some(missed_text(slot, zone)),
                    },
                    limit,
                );
            }
            put_record(tx, name, &record)?;
            Ok(true)
        });
        match written {
            Ok(true) => {
                if noted.len() > shown.len() {
                    log::info!(
                        "triggers: {}: {name}: {} slots missed, not caught up",
                        self.project(),
                        noted.len()
                    );
                }
                for slot in &shown {
                    let note = missed_text(slot, zone);
                    log::info!("triggers: {}: {name}: {note}", self.project());
                    self.events().emit(TriggerEvent::Missed {
                        project: self.project().to_string(),
                        trigger: name.to_string(),
                        slot: stamp(slot),
                        note,
                    });
                }
            }
            Ok(false) => {}
            Err(error) => log::error!(
                "triggers: {}: recording the missed slots of {name}: {error:#}",
                self.project()
            ),
        }
    }

    /// The scheduler of these triggers: a sweep now, then one after each wake, sleeping until
    /// the earliest next slot or [`WAKE_AT_MOST`]. It ends when the triggers are dropped, and
    /// dropping the task stops it.
    pub fn run_scheduler(&self, cx: &mut App) -> Task<()> {
        let weak = Rc::downgrade(&self.0);
        let background = self.0.parts.background.clone();
        let async_cx = cx.to_async();
        self.0.parts.foreground.spawn(async move {
            loop {
                let Some(inner) = weak.upgrade() else {
                    return;
                };
                let triggers = Triggers(inner);
                let wait = async_cx.update(|cx| triggers.sweep(cx));
                // The push triggers ask their remotes; a task that is ready at once while
                // `github_lanes.enabled` is off.
                async_cx.update(|cx| triggers.sweep_pushes(cx)).await;
                drop(triggers);
                let wait = wait.map_or(WAKE_AT_MOST, |wait| wait.min(WAKE_AT_MOST));
                background.timer(wait.max(Duration::from_secs(1))).await;
            }
        })
    }
}

struct Booked {
    triggers: Triggers,
    /// The timers' scheduler and the watch of the queue triggers, while they run.
    scheduler: Option<(Task<()>, Task<()>)>,
}

/// The triggers of each project this process is the writer of, each with its one scheduler.
/// Cheap to clone; clones share the book.
#[derive(Clone, Default)]
pub struct TriggerBook(Rc<RefCell<BTreeMap<String, Booked>>>);

impl TriggerBook {
    /// Keeps `triggers` for its project and runs its scheduler, in place of the project's
    /// earlier triggers and scheduler: a writer start.
    ///
    /// Before the scheduler's first sweep, and before `triggers` are in the book (so nothing
    /// fires them meanwhile), the earlier triggers are dropped with every start of theirs that
    /// is still in flight (a writer gone, whose start task never ran), and then every `firing`
    /// marker a dead writer left is settled ([`Triggers::settle_markers`], D13 step 0). So the
    /// first sweep sees a handed-back slot as unfired and never refires a started one.
    pub fn start(&self, triggers: Triggers, cx: &mut App) {
        let project = triggers.project().to_string();
        let earlier = self.0.borrow_mut().remove(&project);
        if let Some(earlier) = earlier {
            if !earlier.triggers.starts().is_same(triggers.starts()) {
                drop(earlier.triggers.starts().take_all());
            }
            drop(earlier);
        }
        triggers.settle_markers(cx);
        triggers.observe_runs(cx);
        // A lane job of a hosted project watches no queue and sweeps no timer (its sweep answers
        // nothing); the `RunEnded` triggers of its own runs are the observed runs'.
        let scheduler = (triggers.run_scheduler(cx), triggers.run_watch(cx));
        let earlier = self.0.borrow_mut().insert(
            project,
            Booked {
                triggers,
                scheduler: Some(scheduler),
            },
        );
        drop(earlier);
    }

    /// The triggers of `project`.
    pub fn get(&self, project: &str) -> Option<Triggers> {
        self.0
            .borrow()
            .get(project)
            .map(|booked| booked.triggers.clone())
    }

    /// Stops the scheduler of `project` and refuses every firing of its triggers (a drain): no
    /// new claim begins, from the timers or from anywhere else. Its triggers are kept for a
    /// take-back. Whether a scheduler was running.
    pub fn stop(&self, project: &str) -> bool {
        let scheduler = {
            let mut book = self.0.borrow_mut();
            let Some(booked) = book.get_mut(project) else {
                return false;
            };
            booked.triggers.set_drained(true);
            booked.scheduler.take()
        };
        scheduler.is_some()
    }

    /// Accepts firings of `project`'s kept triggers and runs their scheduler again (a take-back,
    /// or a start that keeps its broker). Whether the project has triggers.
    pub fn resume(&self, project: &str, cx: &mut App) -> bool {
        let Some(triggers) = self.get(project) else {
            return false;
        };
        triggers.set_drained(false);
        let scheduler = (triggers.run_scheduler(cx), triggers.run_watch(cx));
        let earlier = self
            .0
            .borrow_mut()
            .get_mut(project)
            .map(|booked| booked.scheduler.replace(scheduler));
        drop(earlier);
        true
    }

    /// A take-back of `project`'s writer after a drain: every `firing` marker the drain left (one
    /// whose start was still going at the drain's bound, or one a cancelled drain never reached)
    /// is settled as a writer start settles it ([`Triggers::settle_markers`]: started when its run
    /// has a record, handed back when it has none), and then the firings and the scheduler run
    /// again ([`TriggerBook::resume`]). So a marker never blocks a firing as "a firing is in
    /// progress" until the next writer start. Settling writes only the triggers' records (and
    /// reopens a queue item a handed-back firing consumed), so a halted lane keeps its job.
    /// Whether the project has triggers.
    pub fn take_back(&self, project: &str, cx: &mut App) -> bool {
        let Some(triggers) = self.get(project) else {
            return false;
        };
        triggers.settle_markers(cx);
        self.resume(project, cx)
    }

    /// Whether the scheduler of `project` runs.
    pub fn is_scheduling(&self, project: &str) -> bool {
        self.0
            .borrow()
            .get(project)
            .is_some_and(|booked| booked.scheduler.is_some())
    }

    /// Forgets the triggers of `project`, stopping its scheduler.
    pub fn remove(&self, project: &str) -> Option<Triggers> {
        let booked = self.0.borrow_mut().remove(project)?;
        Some(booked.triggers)
    }

    /// Whether a firing of any project's triggers is in progress.
    pub fn firing_in_progress(&self) -> bool {
        self.0
            .borrow()
            .values()
            .any(|booked| booked.triggers.firing_in_progress())
    }

    /// Whether a project whose scheduler runs has a trigger it sweeps (a timer, or a push trigger
    /// while `github_lanes.enabled` is on).
    pub fn has_scheduled_timer(&self, cx: &App) -> bool {
        self.0
            .borrow()
            .values()
            .any(|booked| booked.scheduler.is_some() && booked.triggers.has_timer(cx))
    }

    /// The projects with triggers.
    pub fn projects(&self) -> Vec<String> {
        self.0.borrow().keys().cloned().collect()
    }
}
