//! Typed names for the credentials of the hosted setup, and where each is read from.
//!
//! A [`SecretName`] is the name a secret has in `github.toml` or `project.toml`; an [`EnvVar`] is
//! the name of a process environment variable. They are two types because the same text means
//! two things: the generated workflows map a secret into a variable of the same name, and a
//! caller that looks a value up reads the variable.
//!
//! Nothing here holds a value. [`TokenRef`] and [`TokenSource`] hold names; a value only passes
//! through a lookup closure the caller gives ([`TokenRef::read`], [`TokenSource::resolve`]), and
//! comes out as a [`Token`], whose `Debug` output never shows it.

use std::ffi::OsString;
use std::fmt;

use bongos_forge::Token;

use crate::generate::{ACTIONS_API_ENV, GITHUB_TOKEN_ENV};
use crate::plan::{HostedPlan, SecretRole};

/// The variable the GitHub command line reads its token from.
pub const GH_TOKEN_ENV: &str = "GH_TOKEN";

/// A secret's name, as `github.toml` or `project.toml` declares it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretName(String);

impl SecretName {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The variable a secret of this name is read from: the same text.
    pub fn env_var(&self) -> EnvVar {
        EnvVar(self.0.clone())
    }
}

impl From<&str> for SecretName {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl From<String> for SecretName {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl fmt::Display for SecretName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The name of a process environment variable.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EnvVar(String);

impl EnvVar {
    pub fn new(name: impl Into<String>) -> Self {
        Self(name.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl From<&str> for EnvVar {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl From<String> for EnvVar {
    fn from(name: String) -> Self {
        Self(name)
    }
}

impl fmt::Display for EnvVar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// How a checkout finds its token: by the name of a secret, read from the variable of the same
/// name. It holds the name only.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct TokenRef(SecretName);

impl TokenRef {
    pub fn new(name: impl Into<SecretName>) -> Self {
        Self(name.into())
    }

    pub fn secret_name(&self) -> &SecretName {
        &self.0
    }

    pub fn env_var(&self) -> EnvVar {
        self.0.env_var()
    }

    /// The token `lookup` gives for the variable; an unset or empty value is no token.
    pub fn read(&self, lookup: &dyn Fn(&str) -> Option<String>) -> Option<Token> {
        lookup(self.0.as_str())
            .filter(|value| !value.is_empty())
            .map(Token::new)
    }

    /// The value `lookup` gives for the variable, as the operating system holds it; an unset or
    /// empty value is none.
    pub fn read_os(&self, lookup: &dyn Fn(&str) -> Option<OsString>) -> Option<OsString> {
        lookup(self.0.as_str()).filter(|value| !value.is_empty())
    }
}

impl From<&str> for TokenRef {
    fn from(name: &str) -> Self {
        Self::new(name)
    }
}

impl From<String> for TokenRef {
    fn from(name: String) -> Self {
        Self::new(name)
    }
}

impl fmt::Display for TokenRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Debug for TokenRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "TokenRef({})", self.0)
    }
}

/// What a token is for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TokenRole {
    /// The project repository's token.
    Project,
    /// The variable that holds the project repository's clone URL.
    ProjectRepository,
    /// The credential for the Actions API of the workflow host.
    Actions,
    /// The token that wakes the dispatcher.
    Wake,
    /// The agent's credential.
    Agent,
    /// A declared code repository's token, by the repository's name.
    Repository(String),
    /// A declared code repository's read-only token, by the repository's name.
    RepositoryRead(String),
    /// The alert repository's issues-only token.
    Alert,
}

impl SecretRole {
    /// The token role of a secret of this role. `repository` is the code repository a
    /// repository token belongs to ([`crate::plan::PlanSecret::repository`]); a repository
    /// token without one has no role. A profile's own secret is no token of the hosted setup.
    pub fn token_role(self, repository: Option<&str>) -> Option<TokenRole> {
        match self {
            SecretRole::ProjectToken => Some(TokenRole::Project),
            SecretRole::ProjectRepository => Some(TokenRole::ProjectRepository),
            SecretRole::Actions => Some(TokenRole::Actions),
            SecretRole::Wake => Some(TokenRole::Wake),
            SecretRole::Agent => Some(TokenRole::Agent),
            SecretRole::RepositoryToken => {
                repository.map(|name| TokenRole::Repository(name.to_string()))
            }
            SecretRole::RepositoryReadToken => {
                repository.map(|name| TokenRole::RepositoryRead(name.to_string()))
            }
            SecretRole::Profile => None,
            SecretRole::AlertToken => Some(TokenRole::Alert),
        }
    }
}

/// Where the tokens of one setting are read from: the variable names of each role, never a
/// value. Every constructor sets the Actions role to `ACTIONS_API_TOKEN`, then `GITHUB_TOKEN`
/// (the first that is set and not empty wins).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenSource {
    project: Option<SecretName>,
    project_repository: Option<SecretName>,
    wake: Option<SecretName>,
    agent: Option<SecretName>,
    alert: Option<SecretName>,
    repositories: Vec<(String, SecretName)>,
    read_repositories: Vec<(String, SecretName)>,
    /// The token of the one repository a warm checkout reads.
    warm: Option<TokenRef>,
    /// The variables whose values must not be printed, in the order the constructor lists them.
    secret_vars: Vec<EnvVar>,
}

impl TokenSource {
    fn empty(secret_vars: Vec<EnvVar>) -> Self {
        Self {
            project: None,
            project_repository: None,
            wake: None,
            agent: None,
            alert: None,
            repositories: Vec::new(),
            read_repositories: Vec::new(),
            warm: None,
            secret_vars,
        }
    }

    /// The usual token variables, when no plan names the secrets: no role but Actions has a
    /// name.
    pub fn ambient() -> Self {
        Self::empty(vec![
            EnvVar::new(GITHUB_TOKEN_ENV),
            EnvVar::new(ACTIONS_API_ENV),
            EnvVar::new(GH_TOKEN_ENV),
        ])
    }

    /// The tokens a hosted plan names. Its secret variables are every secret of the plan but
    /// the project repository's URL (a name, not a credential), in plan order, then the job's own
    /// token variables when the Actions credential is the job token.
    pub fn for_plan(plan: &HostedPlan) -> Self {
        let name = |name: &Option<String>| name.as_deref().map(SecretName::new);
        let mut secret_vars: Vec<EnvVar> = plan
            .secrets
            .iter()
            .filter(|secret| secret.role != SecretRole::ProjectRepository)
            .map(|secret| EnvVar::new(secret.name.as_str()))
            .collect();
        if plan.tokens.actions_uses_job_token() {
            secret_vars.push(EnvVar::new(GITHUB_TOKEN_ENV));
            secret_vars.push(EnvVar::new(ACTIONS_API_ENV));
        }
        let mut source = Self::empty(secret_vars);
        source.project = name(&plan.tokens.project);
        source.project_repository = name(&plan.tokens.project_repository);
        source.wake = name(&plan.tokens.wake);
        source.agent = name(&plan.tokens.agent);
        source.alert = plan
            .secrets
            .iter()
            .find(|secret| secret.role == SecretRole::AlertToken)
            .map(|secret| SecretName::new(secret.name.as_str()));
        for repository in &plan.repositories {
            source.repositories.push((
                repository.name.clone(),
                SecretName::new(repository.token.as_str()),
            ));
            if let Some(read) = &repository.read_token {
                source
                    .read_repositories
                    .push((repository.name.clone(), SecretName::new(read.as_str())));
            }
        }
        source
    }

    /// The tokens of a warm checkout: the token of the repository it reads (when there is one),
    /// and the Actions credential. The repository's own role is [`TokenRole::Repository`] of any
    /// name, since a warm checkout reads one repository.
    pub fn for_warm(token: Option<&TokenRef>) -> Self {
        let mut secret_vars: Vec<EnvVar> = token.map(TokenRef::env_var).into_iter().collect();
        secret_vars.push(EnvVar::new(ACTIONS_API_ENV));
        secret_vars.push(EnvVar::new(GITHUB_TOKEN_ENV));
        let mut source = Self::empty(secret_vars);
        source.warm = token.cloned();
        source
    }

    /// The variables `role` is read from, in the order they are tried; empty when the role has
    /// no name in this source.
    pub fn env_vars(&self, role: &TokenRole) -> Vec<EnvVar> {
        let named = |name: &Option<SecretName>| -> Vec<EnvVar> {
            name.iter().map(SecretName::env_var).collect()
        };
        let in_list = |list: &[(String, SecretName)], repository: &str| -> Vec<EnvVar> {
            list.iter()
                .find(|(name, _)| name == repository)
                .map(|(_, secret)| secret.env_var())
                .into_iter()
                .collect()
        };
        match role {
            TokenRole::Project => named(&self.project),
            TokenRole::ProjectRepository => named(&self.project_repository),
            TokenRole::Actions => vec![EnvVar::new(ACTIONS_API_ENV), EnvVar::new(GITHUB_TOKEN_ENV)],
            TokenRole::Wake => named(&self.wake),
            TokenRole::Agent => named(&self.agent),
            TokenRole::Alert => named(&self.alert),
            TokenRole::Repository(repository) => {
                let found = in_list(&self.repositories, repository);
                match (&self.warm, found.is_empty()) {
                    (Some(warm), true) => vec![warm.env_var()],
                    _ => found,
                }
            }
            TokenRole::RepositoryRead(repository) => in_list(&self.read_repositories, repository),
        }
    }

    /// The first non-empty value `lookup` gives for the variables of `role`.
    pub fn resolve(
        &self,
        role: &TokenRole,
        lookup: &dyn Fn(&str) -> Option<String>,
    ) -> Option<Token> {
        self.env_vars(role)
            .iter()
            .find_map(|var| lookup(var.as_str()).filter(|value| !value.is_empty()))
            .map(Token::new)
    }

    /// Every variable whose value must not be printed, in the order the constructor lists them.
    pub fn all_secret_vars(&self) -> Vec<EnvVar> {
        self.secret_vars.clone()
    }
}
