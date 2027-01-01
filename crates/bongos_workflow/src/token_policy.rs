//! Where the runtime reads the token grants of a run's project: the `[[token_grants]]` entries
//! and the declared repositories (with their tokens) of the project's verified `project.toml`.
//!
//! The grants are read when a step asks for a token, from the project's verified definitions as
//! they are then, so a grant withdrawn or added while a run is live is seen at the next call; the
//! source keeps nothing between calls. A read that cannot be made answers [`TokenGrants::Unread`]
//! and the run holds only its repositories' default tokens. `workflows.scoped_tokens` is on by
//! default; turned off, none of this runs and every step uses its repository's one token.
//!
//! Each node start reads the grants afresh (so nodes of one run may differ), and
//! [`node_edits`] leaves the node's environment exactly one token of each repository: the one its
//! statements choose among those the run holds. A node asking for a token not held fails before
//! any process starts.

use std::collections::BTreeMap;
use std::fmt;
#[cfg(any(test, feature = "test-support"))]
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

pub use bongos_project_repo_model::{DeclaredRepository, Refusal, TokenGrant};

use bongos_project_repo::StateHandle;
use bongos_project_repo_model::{TokenFacts, choose, held};
use bongos_workflow_model::{Definition, EnvEdit, Failure, FailureReason, NodeKey};

use crate::gate_policy::GateFacts;
use crate::project_sources::RunProjects;
use crate::repo_access::RepoAccess;
use crate::runtime::RunBinding;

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

/// The token grants of a run's project as its verified `project.toml` holds them now. The
/// `Default` value is [`TokenGrants::Off`], held only by a binding no node start has filled in
/// yet: a node start reads the grants while `workflows.scoped_tokens` is on (its default).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum TokenGrants {
    /// `workflows.scoped_tokens` was turned off: a step uses its repository's one token and the
    /// statements are ignored.
    #[default]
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

/// The variable a node gets its primary repository's token in.
pub const PRIMARY_TOKEN_VARIABLE: &str = "GH_TOKEN";

/// The names a refusal uses for a run whose record was not read, so no fact matches a grant.
const UNKNOWN: &str = "unknown";

/// The token a refusal names for a node that asks for none.
const DEFAULT_TOKEN: &str = "default";

/// A node's environment edits with exactly one token per declared repository, and which secret
/// that is, by repository name. A repository missing from `chosen` keeps its declared default.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct NodeEdits {
    pub edits: Vec<EnvEdit>,
    pub chosen: BTreeMap<String, String>,
}

/// Why a node may not start with the token it asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenRefusal {
    /// The grants were read and the token is not held, or not declared.
    Refused(Refusal),
    /// The grants could not be read, so only the default tokens are held and a node asking for a
    /// token by name is refused, with why they were not read.
    Unread {
        token: String,
        workflow: String,
        reason: String,
    },
}

impl fmt::Display for TokenRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Refused(refusal) => refusal.fmt(f),
            Self::Unread {
                token,
                workflow,
                reason,
            } => write!(
                f,
                "token {token} is not held by workflow {workflow}: the token grants were not read ({reason})"
            ),
        }
    }
}

impl From<Refusal> for TokenRefusal {
    fn from(refusal: Refusal) -> Self {
        Self::Refused(refusal)
    }
}

impl TokenRefusal {
    /// The failure of `key`'s node: `token not held`, with this refusal's words.
    pub fn failure(&self, key: &NodeKey) -> Failure {
        Failure::new(
            FailureReason::TokenNotHeld,
            Some(key.clone()),
            self.to_string(),
        )
    }
}

/// `edits` (a node's environment edits) with exactly one token of each declared repository of the
/// run: every `SetSecret` edit of one of a repository's token secrets is removed, and the chosen
/// token is put back where the first of them was, in [`PRIMARY_TOKEN_VARIABLE`] for the primary
/// repository (`facts.repository`, else the project's only one) and in the variable the profile
/// bound it to for any other. A token the profile binds no variable to is not put back, so the
/// node gets none of it, as before; the statements are still checked.
///
/// The chosen token is [`choose`] over what the run holds: the default and the grants matching
/// `facts` (workflow, layer and hash). With no facts (the run's record was not read) only the
/// default is held. The statements name a token of the primary repository; every other one takes
/// its default (when no primary is known, each is checked against them). A repository the run
/// does not touch (neither the primary nor bound by the profile) is left out.
///
/// With the grants [`TokenGrants::Off`], or for a repository without a `tokens` table, the edits
/// are returned unchanged and the statements ignored. With the grants
/// [`TokenGrants::Unread`] only the default is held: a node or workflow that asks for a token by
/// name is refused, naming why the grants were not read, unless the run's repository is in
/// `declared` with no other token and not in `named_tokens` (what
/// [`crate::extensions::EngineWiring::declared_with_named_tokens`] gives), that is with one `token` and no
/// `tokens` table, where the statement falls back to that default. Otherwise the edits keep no
/// token but the defaults, as [`defaults_only`] tells them apart with `declared` (the repositories
/// [`crate::extensions::EngineWiring::declared`] gives). The run's repository is refused there only when it is
/// neither in `declared` nor in `declared_names` (what [`crate::extensions::EngineWiring::declared_names`]
/// gives): one declared without a token or a URL has no token to tell apart.
pub fn node_edits(
    edits: Vec<EnvEdit>,
    declared: &[RepoAccess],
    declared_names: &[String],
    named_tokens: &[String],
    grants: &TokenGrants,
    facts: Option<&GateFacts>,
    workflow_statement: Option<&str>,
    node_statement: Option<&str>,
) -> Result<NodeEdits, TokenRefusal> {
    let unchanged = |edits| NodeEdits {
        edits,
        chosen: BTreeMap::new(),
    };
    let (repositories, grants) = match grants {
        TokenGrants::Off => return Ok(unchanged(edits)),
        TokenGrants::Unread(reason) => {
            let refuse = |token: &str, reason: String| TokenRefusal::Unread {
                token: token.to_string(),
                workflow: facts.map_or(UNKNOWN, |facts| &facts.workflow).to_string(),
                reason,
            };
            // A statement names a token of the run's repository. One declared with its one `token`
            // and no `tokens` table holds no token but that default, so the statement falls back
            // to it, as it did before statements were read. Any other repository (one with a
            // `tokens` table, one this process cannot see, or none known) is refused: which secret
            // the statement names cannot be told without the grants.
            if let Some(token) = node_statement.or(workflow_statement) {
                let single_token = facts
                    .and_then(|facts| facts.repository.as_deref())
                    .is_some_and(|repository| {
                        let mut entries = declared
                            .iter()
                            .filter(|access| access.name == repository)
                            .peekable();
                        entries.peek().is_some()
                            && entries.all(|access| access.other_tokens.is_empty())
                            && !named_tokens.iter().any(|name| name == repository)
                    });
                if !single_token {
                    return Err(refuse(token, reason.clone()));
                }
            }
            // A repository whose declaration this process cannot see has tokens that cannot be
            // told from other secrets, so its node holds no token at all: it is refused.
            if let Some(repository) = facts.and_then(|facts| facts.repository.as_deref())
                && !declared.iter().any(|access| access.name == repository)
                && !declared_names.iter().any(|name| name == repository)
            {
                return Err(refuse(
                    DEFAULT_TOKEN,
                    format!(
                        "{reason}; repository {repository} is declared by no open project and no settings"
                    ),
                ));
            }
            return Ok(unchanged(defaults_only(edits, declared)));
        }
        TokenGrants::Read {
            repositories,
            grants,
            ..
        } => (repositories, grants),
    };
    let token_facts = match facts {
        Some(facts) => TokenFacts {
            workflow: facts.workflow.clone(),
            layer: facts.layer.clone(),
            definition_hash: facts.definition_hash.clone(),
        },
        None => TokenFacts {
            workflow: UNKNOWN.to_string(),
            layer: UNKNOWN.to_string(),
            definition_hash: String::new(),
        },
    };
    let primary =
        facts
            .and_then(|facts| facts.repository.as_deref())
            .or(match repositories.as_slice() {
                [only] => Some(only.name.as_str()),
                _ => None,
            });
    let mut edits = edits;
    let mut chosen = BTreeMap::new();
    for repository in repositories {
        if repository.named_tokens.is_empty() {
            continue;
        }
        let secrets = repository.token_secrets();
        let is_token = |edit: &EnvEdit| matches!(edit, EnvEdit::SetSecret { secret, .. } if secrets.contains(secret));
        let first = edits.iter().position(is_token);
        let is_primary = primary == Some(repository.name.as_str());
        if first.is_none() && !is_primary {
            continue;
        }
        // Without the run's facts no grant can match: only the default is held.
        let held = held(
            repository,
            if facts.is_some() { grants } else { &[] },
            &token_facts,
        );
        // The statements name a token of the primary repository; any other takes its default.
        // With no primary known each repository is checked against them.
        let (workflow_statement, node_statement) = if primary.is_none() || is_primary {
            (workflow_statement, node_statement)
        } else {
            (None, None)
        };
        let choice = choose(
            repository,
            &held,
            &token_facts,
            workflow_statement,
            node_statement,
        )?;
        let Some(first) = first else {
            if let Some(token) = choice.token {
                chosen.insert(repository.name.clone(), token.secret);
            }
            continue;
        };
        let put_back = choice.token.as_ref().and_then(|token| {
            edits.iter().find_map(|edit| match edit {
                EnvEdit::SetSecret {
                    name,
                    secret,
                    value,
                } if *secret == token.secret => Some(EnvEdit::SetSecret {
                    name: if is_primary {
                        PRIMARY_TOKEN_VARIABLE.to_string()
                    } else {
                        name.clone()
                    },
                    secret: secret.clone(),
                    value: value.clone(),
                }),
                _ => None,
            })
        });
        edits.retain(|edit| !is_token(edit));
        if let Some(edit) = put_back {
            edits.insert(first.min(edits.len()), edit);
        }
        if let Some(token) = choice.token {
            chosen.insert(repository.name.clone(), token.secret);
        }
    }
    Ok(NodeEdits { edits, chosen })
}

/// `edits` keeping no repository token but the defaults, for a run whose grants were not read:
/// every `SetSecret` edit of another token (not the default) of any repository in `declared` is
/// removed, whatever the run's repository, and every other edit (the defaults, a profile's API
/// keys) is kept as it is.
///
/// Limit: a token of a repository whose declaration this process cannot see (no open project
/// declares it and the settings never had it) cannot be told from any other secret, so it is kept
/// rather than dropping secrets that are no token at all.
fn defaults_only(edits: Vec<EnvEdit>, declared: &[RepoAccess]) -> Vec<EnvEdit> {
    edits
        .into_iter()
        .filter(|edit| match edit {
            EnvEdit::SetSecret { secret, .. } => !declared
                .iter()
                .any(|access| access.other_tokens.contains(secret)),
            _ => true,
        })
        .collect()
}

/// The tokens of a repository seen only as a declaration (no grants read for it): every token but
/// its default, with the words that name it.
fn other_tokens_of(access: &RepoAccess) -> Vec<(String, String)> {
    access
        .other_tokens
        .iter()
        .filter(|secret| **secret != access.token)
        .map(|secret| (format!("token {secret} of {}", access.name), secret.clone()))
        .collect()
}

/// The token a node's `with.env` may not pass by the variable `name` ("token ship of app"): a
/// declared token secret of a repository other than the one the node holds of it (`chosen`, else
/// the default), or a variable `edits` (the profile's) binds to such a secret. `None` with the
/// grants [`TokenGrants::Off`], and for a name that is no such token. With the grants
/// [`TokenGrants::Unread`] every token of `declared` but the default is one; with them read,
/// so is every other token of a repository in `declared` that the run's project does not declare.
pub fn token_in_with_env(
    name: &str,
    edits: &[EnvEdit],
    declared: &[RepoAccess],
    grants: &TokenGrants,
    chosen: &BTreeMap<String, String>,
) -> Option<String> {
    // Each token the node does not hold: its words and its secret.
    let others: Vec<(String, String)> = match grants {
        TokenGrants::Off => return None,
        TokenGrants::Read { repositories, .. } => repositories
            .iter()
            .flat_map(|repository| {
                let held = chosen
                    .get(&repository.name)
                    .cloned()
                    .or_else(|| repository.token.clone());
                repository
                    .tokens()
                    .into_iter()
                    .filter(move |token| Some(&token.secret) != held.as_ref())
                    .map(|token| {
                        (
                            format!("token {} of {}", token.name, repository.name),
                            token.secret,
                        )
                    })
                    .collect::<Vec<_>>()
            })
            // A repository the run's project does not declare (another open project's, or the
            // settings') has its other tokens just as out of reach.
            .chain(
                declared
                    .iter()
                    .filter(|access| !repositories.iter().any(|known| known.name == access.name))
                    .flat_map(other_tokens_of),
            )
            .collect(),
        TokenGrants::Unread(_) => declared.iter().flat_map(other_tokens_of).collect(),
    };
    others.into_iter().find_map(|(words, secret)| {
        let bound = edits.iter().any(|edit| {
            matches!(edit, EnvEdit::SetSecret { name: variable, secret: bound, .. }
                if variable == name && *bound == secret)
        });
        (name == secret || bound).then_some(words)
    })
}

/// [`node_edits`] of `node` of `definition` in a run bound as `binding`: the run's edits, the
/// grants read when the node started and the run's gate facts, with the workflow's and the node's
/// `token` as the statements. The declared repositories are read from `wiring` only when the
/// grants were not.
pub fn node_edits_for(
    binding: &RunBinding,
    definition: &Definition,
    node: &str,
    wiring: &crate::extensions::EngineWiring,
) -> Result<NodeEdits, TokenRefusal> {
    let (declared, declared_names, named_tokens) = match binding.setup.token_grants {
        TokenGrants::Unread(_) => (
            wiring.declared(),
            wiring.declared_names(),
            wiring.declared_with_named_tokens(),
        ),
        _ => (Vec::new(), Vec::new(), Vec::new()),
    };
    node_edits(
        binding.setup.env_edits(),
        &declared,
        &declared_names,
        &named_tokens,
        &binding.setup.token_grants,
        binding.setup.gate.as_ref(),
        definition.token.as_ref().map(|token| token.value.as_str()),
        definition
            .node(node)
            .and_then(|node| node.token.as_ref())
            .map(|token| token.value.as_str()),
    )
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
