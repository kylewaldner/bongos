//! The active project profile of a project on this machine: the local pointer names a slug and
//! master says whether that profile exists. Opening, cloning or updating a project never sets
//! the pointer and never installs anything; only an install or a switch writes it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};

use bongos_project_profile_model::parse_profile;
use chrono::{DateTime, Utc};
use futures::channel::mpsc;
use gpui::{App, Global};

use bongos_lanes::Problem;

use crate::lane_source::VerifyInputs;
use crate::preflight::PreflightScope;
use crate::store::{Store, is_slug};
use crate::verify::VerifyReport;

/// The profile of master a pointer names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MasterProfile {
    /// The display name, `name` in `profile.toml`.
    pub name: String,
    /// The commit of master the profile was read at.
    pub commit: String,
}

/// Where master's profiles are read from. A small trait so that tests answer without a
/// repository.
pub trait MasterProfiles: Send + Sync + 'static {
    /// The profile `slug` of `project` on master; `None` when master has none, or none that
    /// parses.
    fn profile(&self, project: &str, slug: &str) -> Option<MasterProfile>;
}

/// A profile of master and what the pointer names, as the seams read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveProfile {
    pub slug: String,
    pub name: String,
    pub commit: String,
}

/// What [`ProjectProfiles::lookup`] found: the active profile, or the warning to show when the
/// pointer names one master lacks.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Lookup {
    pub active: Option<ActiveProfile>,
    pub warning: Option<String>,
}

/// The text of the warning for a pointer naming a slug master lacks.
pub fn missing_on_master(slug: &str) -> String {
    format!("project profile '{slug}' is not on master; running as if none is active")
}

/// The project profiles of this app: the pointers of the local store and the source of master.
/// While the feature is off every question is answered as with no profile. Cloning shares it, so
/// the seams that answer without an app (the lane source) hold a clone of the app's global.
#[derive(Clone)]
pub struct ProjectProfiles(Arc<Shared>);

/// What happened to a project's profile, for whoever follows [`ProjectProfiles::events`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileEvent {
    /// A verify of `project` finished with `report` (ids, statuses and messages, no secret
    /// value).
    VerifyFinished {
        project: String,
        report: VerifyReport,
    },
    /// A start of `scope` in `project` was refused by the preflight, with these problems (ids
    /// and messages, no secret value).
    Refused {
        project: String,
        scope: PreflightScope,
        problems: Vec<Problem>,
    },
    /// An uninstall of profile `slug` of `project` ran; `report` is its result line
    /// ("Removed 4, kept 1, not reversed 1") and `removed` whether its manifest was deleted.
    Uninstalled {
        project: String,
        slug: String,
        report: String,
        removed: bool,
    },
}

/// The time verify reports carry; the machine's clock unless a test sets one.
pub type Clock = Arc<dyn Fn() -> DateTime<Utc> + Send + Sync>;

/// Answers the active profile of a project at master, with the lane locations as they apply
/// now, from what is already read into memory.
pub(crate) type EffectiveSource = Arc<dyn Fn(&str) -> Option<VerifyInputs> + Send + Sync>;

struct Shared {
    store: Store,
    enabled: AtomicBool,
    master: RwLock<Option<Arc<dyn MasterProfiles>>>,
    warned: Mutex<BTreeSet<(String, String)>>,
    effective: RwLock<Option<EffectiveSource>>,
    listeners: Mutex<Vec<mpsc::UnboundedSender<ProfileEvent>>>,
    clock: RwLock<Clock>,
}

impl Global for ProjectProfiles {}

impl ProjectProfiles {
    pub fn new(store: Store, enabled: bool) -> Self {
        Self(Arc::new(Shared {
            store,
            enabled: AtomicBool::new(enabled),
            master: RwLock::new(None),
            warned: Mutex::new(BTreeSet::new()),
            effective: RwLock::new(None),
            listeners: Mutex::new(Vec::new()),
            clock: RwLock::new(Arc::new(Utc::now)),
        }))
    }

    /// Makes reports carry the time `clock` tells, in place of the machine's.
    pub fn set_clock(&self, clock: Clock) {
        *self.0.clock.write().unwrap_or_else(|e| e.into_inner()) = clock;
    }

    pub fn now(&self) -> DateTime<Utc> {
        let clock = self
            .0
            .clock
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        clock()
    }

    /// Where the effective profile of a project is answered from, in place of any earlier
    /// source.
    pub(crate) fn set_effective(&self, source: EffectiveSource) {
        *self.0.effective.write().unwrap_or_else(|e| e.into_inner()) = Some(source);
    }

    /// The active profile of `project` at master with the lane locations as they apply now;
    /// `None` with no active profile or before master is read in this process.
    pub(crate) fn effective(&self, project: &str) -> Option<VerifyInputs> {
        let source = self
            .0
            .effective
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()?;
        source(project)
    }

    /// Every event from now on. A receiver that is dropped stops getting them.
    pub fn events(&self) -> mpsc::UnboundedReceiver<ProfileEvent> {
        let (sender, receiver) = mpsc::unbounded();
        self.0
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(sender);
        receiver
    }

    pub(crate) fn emit(&self, event: ProfileEvent) {
        self.0
            .listeners
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|sender| sender.unbounded_send(event.clone()).is_ok());
    }

    /// The report the last verify of `project` stored (`last-verify.toml`); `None` while the
    /// feature is off, before any verify stored one, or when it cannot be read (which is
    /// logged).
    pub fn last_verify(&self, project: &str) -> Option<VerifyReport> {
        if !self.is_enabled() {
            return None;
        }
        let text = match self.0.store.read_last_verify(project) {
            Ok(text) => text?,
            Err(error) => {
                log::warn!(
                    "project profile: the last verify of {project} cannot be read: {error:#}"
                );
                return None;
            }
        };
        match crate::report::from_toml(&text) {
            Ok(report) => Some(report),
            Err(error) => {
                log::warn!(
                    "project profile: the last verify of {project} cannot be read: {error:#}"
                );
                None
            }
        }
    }

    /// Whether the feature is on and `project` has a readable pointer: the only case in which
    /// any seam reads master or a commit.
    pub fn has_pointer(&self, project: &str) -> bool {
        self.is_enabled() && matches!(self.0.store.read_pointer(project), Ok(Some(_)))
    }

    /// The instance of the app, when [`crate::init`] ran.
    pub fn try_global(cx: &App) -> Option<&Self> {
        cx.try_global::<Self>()
    }

    pub fn set_enabled(&self, enabled: bool) {
        self.0.enabled.store(enabled, Ordering::SeqCst);
    }

    pub fn is_enabled(&self) -> bool {
        self.0.enabled.load(Ordering::SeqCst)
    }

    pub fn store(&self) -> &Store {
        &self.0.store
    }

    /// Where master's profiles come from, in place of any earlier source.
    pub fn set_master(&self, master: Arc<dyn MasterProfiles>) {
        *self.0.master.write().unwrap_or_else(|e| e.into_inner()) = Some(master);
    }

    /// The active profile of `project`; `None` with the feature off, with no pointer, with a
    /// pointer that cannot be read, or with a pointer naming a slug master lacks (which warns).
    pub fn active(&self, project: &str) -> Option<ActiveProfile> {
        self.lookup(project).active
    }

    /// [`Self::active`] with the warning the settings view shows. The warning is logged once
    /// for each project and slug.
    pub fn lookup(&self, project: &str) -> Lookup {
        if !self.is_enabled() {
            return Lookup::default();
        }
        let pointer = match self.0.store.read_pointer(project) {
            Ok(Some(pointer)) => pointer,
            Ok(None) => return Lookup::default(),
            Err(error) => {
                let warning = format!(
                    "the project profile pointer cannot be read ({error:#}); running as if none is active"
                );
                self.warn_once(project, "", &warning);
                return Lookup {
                    active: None,
                    warning: Some(warning),
                };
            }
        };
        let master = self
            .0
            .master
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let found = master
            .filter(|_| is_slug(&pointer.active))
            .and_then(|master| master.profile(project, &pointer.active));
        match found {
            Some(profile) => Lookup {
                active: Some(ActiveProfile {
                    slug: pointer.active,
                    name: profile.name,
                    commit: profile.commit,
                }),
                warning: None,
            },
            None => {
                let warning = missing_on_master(&pointer.active);
                self.warn_once(project, &pointer.active, &warning);
                Lookup {
                    active: None,
                    warning: Some(warning),
                }
            }
        }
    }

    fn warn_once(&self, project: &str, slug: &str, warning: &str) {
        let first = self
            .0
            .warned
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert((project.to_string(), slug.to_string()));
        if first {
            log::warn!("{warning} (project {project})");
        }
    }
}

/// Master's profiles read from materialized `definitions/` folders on disk, one for each
/// project, with the commit each was materialized at.
#[derive(Default)]
pub struct DirMaster {
    roots: Mutex<BTreeMap<String, (PathBuf, String)>>,
}

impl DirMaster {
    /// Serves `project` from `definitions`, the `definitions/` folder of `commit`.
    pub fn set(&self, project: &str, definitions: PathBuf, commit: &str) {
        self.roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(project.to_string(), (definitions, commit.to_string()));
    }

    pub fn remove(&self, project: &str) {
        self.roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(project);
    }
}

impl MasterProfiles for DirMaster {
    fn profile(&self, project: &str, slug: &str) -> Option<MasterProfile> {
        if !is_slug(slug) {
            return None;
        }
        let (definitions, commit) = self
            .roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(project)
            .cloned()?;
        let file = definitions.join("profiles").join(slug).join("profile.toml");
        let text = std::fs::read_to_string(&file).ok()?;
        let profile = parse_profile(&format!("profiles/{slug}/profile.toml"), &text).ok()?;
        Some(MasterProfile {
            name: profile.name,
            commit,
        })
    }
}
