//! Where the runtime reads the token grants of a run's project: the `[[token_grants]]` entries
//! and the declared repositories (with their tokens) of the project's verified `project.toml`.
//!
//! The grants are read when a step asks for a token, from the project's verified definitions as
//! they are then, so a grant withdrawn or added while a run is live is seen at the next call; the
//! source keeps nothing between calls. A read that cannot be made answers [`TokenGrants::Unread`]
//! and the run holds only its repositories' default tokens. The whole of it is off while
//! `workflows.scoped_tokens` is off.

#[cfg(any(test, feature = "test-support"))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

pub use bongos_project_repo_model::{DeclaredRepository, TokenGrant};

use bongos_project_repo::StateHandle;

use crate::project_sources::RunProjects;

/// Where a run's token grants were read from; a refusal names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantSource {
    /// The `project.toml` of the project's verified definitions, held by this process's writer.
    VerifiedProjectFile,
}

impl GrantSource {
    /// The words a refusal says it with.
    pub fn label(self) -> &'static str {
        match self {
            Self::VerifiedProjectFile => "the verified project.toml",
        }
    }
}

/// The token grants of a run's project as its verified `project.toml` holds them now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenGrants {
    /// `workflows.scoped_tokens` is off: a step uses the token it always did.
    Off,
    /// What the project declares; both lists are empty when it declares neither.
    Read {
        /// The declared code repositories, in name order, with their tokens.
        repositories: Vec<DeclaredRepository>,
        /// The `[[token_grants]]` entries, in file order.
        grants: Vec<TokenGrant>,
        /// Where they were read from.
        source: GrantSource,
    },
    /// The grants could not be read, with why: the run holds only the default token.
    Unread(String),
}

/// Where the runtime reads the token grants of a run's project when a step asks for a token.
pub trait TokenGrantSource: Send {
    fn grants(&self, run: &str) -> TokenGrants;
}

/// The app's source: the grants of the run's project from the verified `project.toml` this
/// process's state writer holds, while `workflows.scoped_tokens` is on
/// ([`VerifiedTokenGrants::enabled`]).
pub struct VerifiedTokenGrants {
    projects: RunProjects,
    enabled: Arc<AtomicBool>,
}

impl VerifiedTokenGrants {
    /// Off until the flag of [`Self::enabled`] is set.
    pub(crate) fn new(projects: RunProjects) -> Self {
        Self {
            projects,
            enabled: Arc::default(),
        }
    }

    /// The flag the engine sets from `workflows.scoped_tokens` at every tick.
    pub(crate) fn enabled(&self) -> Arc<AtomicBool> {
        self.enabled.clone()
    }
}

impl TokenGrantSource for VerifiedTokenGrants {
    fn grants(&self, run: &str) -> TokenGrants {
        if !self.enabled.load(Ordering::SeqCst) {
            return TokenGrants::Off;
        }
        let repo = self
            .projects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(run)
            .cloned();
        let Some(repo) = repo else {
            return TokenGrants::Unread(format!("the project of run {run} is not known"));
        };
        let Some(writer) = repo.state().and_then(StateHandle::opened_writer) else {
            return TokenGrants::Unread(format!(
                "{} is not held by this process",
                GrantSource::VerifiedProjectFile.label()
            ));
        };
        match &writer.definitions().project {
            Some(project) => TokenGrants::Read {
                repositories: bongos_project_repo_model::declared_repositories(project),
                grants: bongos_project_repo_model::token_grants(project),
                source: GrantSource::VerifiedProjectFile,
            },
            None => TokenGrants::Unread(format!(
                "{} is not readable",
                GrantSource::VerifiedProjectFile.label()
            )),
        }
    }
}

/// A source for tests: its answer is set from outside, and it can be changed while runs are live.
#[cfg(any(test, feature = "test-support"))]
#[derive(Clone)]
pub struct FixedTokenGrants(pub Arc<Mutex<TokenGrants>>);

#[cfg(any(test, feature = "test-support"))]
impl FixedTokenGrants {
    pub fn new(grants: TokenGrants) -> Self {
        Self(Arc::new(Mutex::new(grants)))
    }

    pub fn set(&self, grants: TokenGrants) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = grants;
    }
}

#[cfg(any(test, feature = "test-support"))]
impl TokenGrantSource for FixedTokenGrants {
    fn grants(&self, _run: &str) -> TokenGrants {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}
