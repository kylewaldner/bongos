//! The workflow folders of this process, which the engine sets when it starts. The rules of a
//! definition rule set read the layers from their context; this holds them for the readers that
//! have no context (the heal wiring, the landing resolver of check 4).

use std::sync::RwLock;

use bongos_workflow_model::LayerDirs;

static RESOLVER_DIRS: RwLock<Option<LayerDirs>> = RwLock::new(None);

/// Sets the shipped and user workflow folders the landing resolver reads (the engine does this
/// when it starts); `None` makes the resolver accept every name again.
pub fn set_resolver_dirs(dirs: Option<LayerDirs>) {
    *RESOLVER_DIRS
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = dirs;
}

/// The shipped and user workflow folders the landing resolver reads; `None` until the engine
/// sets them.
pub fn resolver_dirs() -> Option<LayerDirs> {
    RESOLVER_DIRS
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}
