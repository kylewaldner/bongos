//! Which tokens of a repository a run holds, and which one a node uses. A run always holds the
//! repository's default token (the narrowest); a `[[token_grants]]` entry adds one more token for
//! one workflow version, named by workflow, layer and definition hash. A node or workflow may then
//! ask for a token by name, and the ask is refused unless the run holds that token: a statement can
//! never add a token. Pure functions over the declarations; nothing here reads files.

use std::fmt;

use crate::declared::{DeclaredRepository, RepositoryToken, TokenGrant};

/// The facts of one run that a grant is matched against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenFacts {
    pub workflow: String,
    /// One of `shipped`, `profile` or `project`.
    pub layer: String,
    pub definition_hash: String,
}

/// A grant that names this run's workflow, layer, repository and a declared token, but whose hash
/// is for another version of the definition. Its token is not held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleGrant {
    pub token: String,
    pub workflow: String,
    pub layer: String,
    pub granted_hash: String,
    pub current_hash: String,
}

/// The tokens a run holds for one repository: the default first, then each granted token in grant
/// file order, without duplicates. `stale` lists the grants that missed only on their hash.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Held {
    pub tokens: Vec<RepositoryToken>,
    pub stale: Vec<StaleGrant>,
}

/// The token a node uses; `None` when the repository declares no token at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub token: Option<RepositoryToken>,
}

/// Why a node may not use the token it asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The repository declares the token, but this run holds no grant for it.
    NotHeld {
        token: String,
        repository: String,
        workflow: String,
        layer: String,
        /// The grant for this token that is for another definition, if any (boxed to keep the
        /// refusal small).
        stale: Option<Box<StaleGrant>>,
    },
    /// The repository declares no token of that name.
    Undeclared {
        token: String,
        repository: String,
        workflow: String,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NotHeld {
                token,
                repository,
                workflow,
                layer,
                stale,
            } => {
                write!(
                    f,
                    "token {token} of {repository} is not held by workflow {workflow} ({layer} layer)"
                )?;
                if let Some(stale) = stale {
                    write!(
                        f,
                        ", its grant is for another definition: current hash {}, granted {}",
                        stale.current_hash, stale.granted_hash
                    )?;
                }
                Ok(())
            }
            Refusal::Undeclared {
                token,
                repository,
                workflow,
            } => write!(
                f,
                "token {token} is not declared by repository {repository} (asked for by workflow {workflow})"
            ),
        }
    }
}

impl std::error::Error for Refusal {}

/// The tokens a run with `facts` holds for `repository`, given the project's `grants`.
///
/// A grant applies when it names this repository, a token the repository declares other than the
/// default (which is held anyway), this run's workflow and layer exactly (no trimming or case
/// folding), and either an empty hash or this run's definition hash. A grant that matches all but
/// a non-empty hash is reported stale, unless another grant holds the same token.
///
/// Failing closed: a grant with an empty hash for a token that merges never applies and is not
/// reported stale. The declaration check already refuses such a grant; this keeps a project that
/// skipped the check from handing out a merging token to every version of a workflow.
pub fn held(repository: &DeclaredRepository, grants: &[TokenGrant], facts: &TokenFacts) -> Held {
    let declared = repository.tokens();
    let mut held = Held::default();
    if let Some(default) = declared.iter().find(|token| token.default) {
        held.tokens.push(default.clone());
    }
    for grant in grants {
        if grant.repository != repository.name
            || grant.workflow != facts.workflow
            || grant.layer != facts.layer
        {
            continue;
        }
        let Some(token) = declared.iter().find(|token| token.name == grant.token) else {
            continue;
        };
        if token.default || (token.merges && grant.hash.is_empty()) {
            continue;
        }
        if !grant.hash.is_empty() && grant.hash != facts.definition_hash {
            held.stale.push(StaleGrant {
                token: token.name.clone(),
                workflow: grant.workflow.clone(),
                layer: grant.layer.clone(),
                granted_hash: grant.hash.clone(),
                current_hash: facts.definition_hash.clone(),
            });
            continue;
        }
        if !held.tokens.iter().any(|t| t.name == token.name) {
            held.tokens.push(token.clone());
        }
    }
    let tokens = &held.tokens;
    held.stale
        .retain(|stale| !tokens.iter().any(|t| t.name == stale.token));
    held
}

/// The token a node uses: the one its node statement names, else the one its workflow statement
/// names, else the default token (the narrowest held). A repository without a `tokens` table
/// ignores every statement and uses its single token, if it has one. A named token must be held;
/// otherwise the ask is refused, naming the repository, the workflow and its layer (from `facts`).
pub fn choose(
    repository: &DeclaredRepository,
    held: &Held,
    facts: &TokenFacts,
    workflow_statement: Option<&str>,
    node_statement: Option<&str>,
) -> Result<Choice, Refusal> {
    if repository.named_tokens.is_empty() {
        return Ok(Choice {
            token: held.tokens.first().cloned(),
        });
    }
    let Some(name) = node_statement.or(workflow_statement) else {
        return Ok(Choice {
            token: held.tokens.iter().find(|token| token.default).cloned(),
        });
    };
    if let Some(token) = held.tokens.iter().find(|token| token.name == name) {
        return Ok(Choice {
            token: Some(token.clone()),
        });
    }
    if repository.tokens().iter().any(|token| token.name == name) {
        return Err(Refusal::NotHeld {
            token: name.to_string(),
            repository: repository.name.clone(),
            workflow: facts.workflow.clone(),
            layer: facts.layer.clone(),
            stale: held
                .stale
                .iter()
                .find(|stale| stale.token == name)
                .cloned()
                .map(Box::new),
        });
    }
    Err(Refusal::Undeclared {
        token: name.to_string(),
        repository: repository.name.clone(),
        workflow: facts.workflow.clone(),
    })
}
