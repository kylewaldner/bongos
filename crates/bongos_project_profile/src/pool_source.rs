//! The active profile's pool sizes, guard figures and timer schedules as 51's
//! [`PoolsProfileSource`], and its `[settings]` as a project value override. Every answer is read
//! from master's verified commit at the time of the call, so a landed change reaches the next
//! grant or tick with no restart.
//!
//! A lane hook script is answered from the confirmed copy of the profile only, never from
//! master (see [`crate::confirmation`]). The environment of trigger runs answers nothing until a
//! later step fills it. A project with no profile answers nothing from any of these.

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use bongos_lanes::LaneProfileSource;
use bongos_lanes_model::{EnvEdit, LaneId};
use bongos_pools::{PoolsProfileSource, PoolsProfiles};
use bongos_pools_model::{GuardFigure, ProfileSchedule, schedule::parse_timer};
use bongos_project_repo::{OVERRIDABLE_PROJECT_KEYS, ProjectValueOverride};
use gpui::App;

use crate::lane_source::ProfileLaneSource;

/// The name the profile's value override is registered under.
const OVERRIDE_NAME: &str = "project profile";

/// Registers the pool source with 51 and the setting override with 46.
pub fn register(source: &ProfileLaneSource, cx: &mut App) {
    PoolsProfiles::register(Rc::new(ProfilePools(source.clone())), cx);
    bongos_project_repo::project_hooks_or_install(cx)
        .value_overrides
        .register(Arc::new(ProfileSettings::new(source.clone())));
}

/// 51's view of the active profile.
pub struct ProfilePools(pub(crate) ProfileLaneSource);

impl PoolsProfileSource for ProfilePools {
    fn name(&self, project: &str) -> Option<String> {
        self.0.master_values(project).map(|(active, _)| active.name)
    }

    fn pool_size(&self, project: &str, pool: &str) -> Option<u32> {
        let (active, at) = self.0.master_values(project)?;
        at.profiles.get(&active.slug)?.pools.get(pool)?.size
    }

    fn guard(&self, project: &str, pool: &str) -> Option<GuardFigure> {
        let (active, at) = self.0.master_values(project)?;
        let guard = &at.profiles.get(&active.slug)?.pools.get(pool)?.guard;
        let (_, figure) = guard.iter().find(|(key, _)| key.ends_with("_gb"))?;
        Some(GuardFigure {
            figure: *figure as f64,
            path: None,
        })
    }

    /// The hook script inside the confirmed copy; `None` before any confirmation, when the
    /// confirmed copy has no hook for `point`, or when the copy does not match its record (the
    /// project's own hook then runs, if its declaration names one).
    fn hook_script(&self, project: &str, lane: &LaneId, point: &str) -> Option<PathBuf> {
        self.0.confirmed_hook(project, lane, point)
    }

    fn schedule(&self, project: &str, trigger: &str) -> Option<ProfileSchedule> {
        let (active, at) = self.0.master_values(project)?;
        let timer = at.profiles.get(&active.slug)?.timers.get(trigger)?;
        // `catch_up` and `logged_out` are not part of the schedule itself.
        let mut table = toml::Table::new();
        if !timer.at.is_empty() {
            table.insert("at".to_string(), strings(&timer.at));
        }
        if !timer.days.is_empty() {
            table.insert("days".to_string(), strings(&timer.days));
        }
        if let Some(every) = &timer.every {
            table.insert("every".to_string(), toml::Value::String(every.clone()));
        }
        match parse_timer(&table) {
            Ok(schedule) => Some(ProfileSchedule {
                schedule,
                catch_up: timer.catch_up,
            }),
            Err(reason) => {
                log::warn!("project profile: timer {trigger} of {project} is ignored: {reason}");
                None
            }
        }
    }

    /// The variables of a trigger run: the project's `all` variables, then the variables
    /// installed for the timer, with its secrets resolved now, which win on a shared name. A
    /// timer's variables are never live and never reach a lane job.
    fn trigger_env(&self, project: &str, trigger: &str) -> Vec<EnvEdit> {
        let mut edits = LaneProfileSource::project_env(&self.0, project);
        edits.extend(self.0.timer_env(project, trigger));
        edits
    }
}

fn strings(items: &[String]) -> toml::Value {
    toml::Value::Array(items.iter().cloned().map(toml::Value::String).collect())
}

/// The `[settings]` of the active profile, for the keys a profile may override.
pub struct ProfileSettings(ProfileLaneSource);

impl ProfileSettings {
    pub fn new(source: ProfileLaneSource) -> Self {
        Self(source)
    }
}

impl ProjectValueOverride for ProfileSettings {
    fn name(&self) -> &str {
        OVERRIDE_NAME
    }

    fn value(&self, project_id: &str, key: &str) -> Option<toml::Value> {
        if !OVERRIDABLE_PROJECT_KEYS.contains(&key) {
            return None;
        }
        let (active, at) = self.0.master_values(project_id)?;
        at.profiles.get(&active.slug)?.settings.get(key).cloned()
    }
}
