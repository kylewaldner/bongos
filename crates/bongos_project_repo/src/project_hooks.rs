//! Every point another crate registers into project repositories, held by one value that a
//! binary makes before it starts the engine and the engine installs as the process global.

use std::sync::Arc;

use bongos_confine::protected::ProtectedLocations;
use bongos_registry::{Registry, Slot};
use gpui::{App, Global};

use crate::authority::{AfterRefresh, AuthorityDropped, AuthoritySystems};
use crate::project_values::ProjectValueOverrides;
use crate::registries::{ActivitySource, MachineRecordSource, StateExporter};
use crate::state_hooks::StateApplyHook;
use bongos_approvals_model::{ApprovalSigner, TrustedApprovers};

/// The hook points of project repositories, one typed field each, all empty when made.
///
/// Every point whose registration is a process-global static today has its field already, so a
/// later change moves a point by reading and writing the field instead of the static. Services
/// read these fields at use time, so an entry registered after a service started is seen; the
/// statics stay until their points move.
#[derive(Default)]
pub struct ProjectHooks {
    /// Run by every project's state writer, in registration order. The first writer opened over
    /// this context seals it (see [`StateApplyHooks`](crate::StateApplyHooks)); other contexts are
    /// not sealed by it.
    pub state_apply_hooks: Registry<dyn StateApplyHook>,
    /// The features whose state goes into a snapshot, in registration order.
    pub state_exporters: Registry<dyn StateExporter>,
    /// The work running against a project that a restore waits for.
    pub activity_sources: Registry<dyn ActivitySource>,
    /// The per-machine records a project removal counts and forgets.
    pub machine_record_sources: Registry<dyn MachineRecordSource>,
    /// Run when an opened authority system is let go.
    pub authority_dropped: Registry<dyn AuthorityDropped>,
    /// Run after each successful refresh of an authority system.
    pub after_refresh: Registry<dyn AfterRefresh>,
    /// The authority systems this process knows, by name. A project reads them through its
    /// [`ProjectRepo::hooks`](crate::ProjectRepo::hooks) handle, so the one registered here is the
    /// one every open, backup-mode and restore read; no static holds them.
    pub authority_systems: AuthoritySystems,
    /// Values given in place of a project's `project.toml` keys, in registration order. A
    /// project reads them through its [`ProjectRepo::hooks`](crate::ProjectRepo::hooks) handle
    /// at each use; no static holds them.
    pub value_overrides: ProjectValueOverrides,
    /// The signer of person approvals, set by a window and never by a headless host.
    pub approval_signer: Slot<dyn ApprovalSigner>,
    /// The approvers approvals are verified against.
    pub approval_verifiers: Slot<dyn TrustedApprovers>,
    /// The locations no job may write; empty refuses nothing extra. Jobs off the main thread read
    /// a clone of the handle ([`ProtectedLocations`]).
    pub protected_locations: ProtectedLocations,
}

impl ProjectHooks {
    pub fn new() -> Self {
        Self::default()
    }
}

/// Adds to `into` the entries of `more` that are not already in it (the same `Arc`, by pointer),
/// so an entry registered both globally and in the hooks is listed once.
pub fn extend_unique<T: ?Sized>(into: &mut Vec<Arc<T>>, more: &[Arc<T>]) {
    for entry in more {
        if !into.iter().any(|known| Arc::ptr_eq(known, entry)) {
            into.push(entry.clone());
        }
    }
}

/// The process's project hooks: the very `Arc` the binary passed to the engine.
struct GlobalProjectHooks(Arc<ProjectHooks>);

impl Global for GlobalProjectHooks {}

/// Installs `hooks` as the project hooks of this process, replacing any earlier ones.
pub fn set_project_hooks(hooks: Arc<ProjectHooks>, cx: &mut App) {
    cx.set_global(GlobalProjectHooks(hooks));
}

/// The project hooks of this process, `None` until the engine installed them.
pub fn project_hooks(cx: &App) -> Option<Arc<ProjectHooks>> {
    cx.try_global::<GlobalProjectHooks>()
        .map(|global| global.0.clone())
}

/// The project hooks of this process; when the engine installed none yet (a feature's `init`
/// run outside the engine's own start), a new empty context is installed first and returned, so
/// what the caller registers is what projects opened afterwards run.
pub fn project_hooks_or_install(cx: &mut App) -> Arc<ProjectHooks> {
    if let Some(hooks) = project_hooks(cx) {
        return hooks;
    }
    let hooks = Arc::new(ProjectHooks::new());
    set_project_hooks(hooks.clone(), cx);
    hooks
}

impl crate::ProjectRepo {
    /// Makes this project read the project hooks the engine installed (see [`set_project_hooks`]),
    /// when it installed some, so a project made outside the engine's own paths still sees the
    /// systems and hooks registered there. Seen by every clone.
    pub fn use_installed_hooks(&self, cx: &App) {
        if let Some(hooks) = project_hooks(cx) {
            self.use_hooks(hooks);
        }
    }
}
