//! What a node may use to reach its task's code repository: the repository's declared URL and the
//! name of the secret that holds its token. The declared repositories with a token are kept here
//! by [`set_declared`] (the app updates them with the settings); a node whose profile binds a
//! variable to that secret gets git's `remote.origin.url` and a `credential.helper` naming the
//! variable, through the environment alone, so no file, URL or argument holds the token. The
//! `wait` built-in takes the same repository's token for `gh`.
//!
//! With no declared token nothing here changes a node.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::RwLock;

use bongos_workflow_model::EnvEdit;

use crate::runner_program::add_git_config;

/// One declared code repository that has a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoAccess {
    pub name: String,
    /// The URL the project declares; it holds no credential.
    pub url: String,
    /// The name of the secret (and of the environment variable of the engine's process) that holds
    /// the repository's token.
    pub token: String,
}

/// What git is told for a node: the repository's URL and the `credential.helper` value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GitCredential {
    pub url: String,
    pub helper: String,
    /// Whether the node's repository configures `remote.origin.url` itself, so the node's
    /// configuration must reset that list before naming the declared URL.
    pub origin_configured: bool,
}

static DECLARED: RwLock<Vec<RepoAccess>> = RwLock::new(Vec::new());

/// Replaces the declared repositories that have a token.
pub fn set_declared(declared: Vec<RepoAccess>) {
    *DECLARED.write().unwrap_or_else(|e| e.into_inner()) = declared;
}

/// The declared repositories that have a token.
pub fn declared() -> Vec<RepoAccess> {
    DECLARED.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The repository of a task: the first of the task's `repositories` when it names any, else the
/// one whose URL is the task remote's, else the only declared one.
pub fn task_access(
    declared: &[RepoAccess],
    repositories: &[String],
    remote: &dyn Fn() -> Option<String>,
) -> Option<RepoAccess> {
    if declared.is_empty() {
        return None;
    }
    if let Some(first) = repositories.first() {
        return declared
            .iter()
            .find(|access| &access.name == first)
            .cloned();
    }
    if let Some(remote) = remote() {
        let remote = remote.trim().trim_end_matches('/');
        let same = |url: &str| url.trim().trim_end_matches('/') == remote;
        if let Some(found) = declared.iter().find(|access| same(&access.url)) {
            return Some(found.clone());
        }
    }
    match declared {
        [only] => Some(only.clone()),
        _ => None,
    }
}

/// The variable the profile binds to the secret `token`, from the run's environment edits.
pub fn bound_variable<'a>(edits: &'a [EnvEdit], token: &str) -> Option<&'a str> {
    edits.iter().find_map(|edit| match edit {
        EnvEdit::SetSecret { name, secret, .. } if secret == token => Some(name.as_str()),
        _ => None,
    })
}

/// The git configuration for a node of `access`'s repository whose profile binds a variable to
/// its token; `None` when the profile binds none or the helper cannot be written.
pub fn git_credential(
    access: &RepoAccess,
    edits: &[EnvEdit],
    headless: &Path,
) -> Option<GitCredential> {
    let variable = bound_variable(edits, &access.token)?;
    let helper = bongos_hosted::checkouts::credential_helper(headless, variable).ok()?;
    Some(GitCredential {
        url: access.url.clone(),
        helper,
        origin_configured: false,
    })
}

/// Adds `credential` to the configuration git reads from `env`: `remote.origin.url` (after an
/// empty value when the repository configures its own, which resets that list on git 2.46 and
/// later, as the key holds many values; with no own value the empty one is left out, since an
/// older git would take it as a URL), `remote.origin.pushurl` (which decides where a push goes
/// even on a git that ignores the reset), then the credential helpers reset and this one, so git
/// asks it alone.
pub fn add_credential_config(env: &mut BTreeMap<String, String>, credential: &GitCredential) {
    if credential.origin_configured {
        add_git_config(env, "remote.origin.url", "");
    }
    add_git_config(env, "remote.origin.url", &credential.url);
    add_git_config(env, "remote.origin.pushurl", &credential.url);
    add_git_config(env, "credential.helper", "");
    add_git_config(env, "credential.helper", &credential.helper);
}

/// The credential of a node of a run with `repositories` and `edits`, from the declared
/// repositories, with the engine's own executable answering git. `origin_configured` tells
/// whether the task repository configures `remote.origin.url` itself.
pub fn credential_for(
    repositories: &[String],
    edits: &[EnvEdit],
    remote: &dyn Fn() -> Option<String>,
    origin_configured: &dyn Fn() -> bool,
) -> Option<GitCredential> {
    let access = task_access(&declared(), repositories, remote)?;
    let headless = std::env::current_exe().ok()?;
    let credential = git_credential(&access, edits, &headless)?;
    Some(GitCredential {
        origin_configured: origin_configured(),
        ..credential
    })
}

/// Gives a `gh` pass the task repository's token as `GH_TOKEN`, in place of the ones the writer's
/// environment held: the value of the variable `access.token` names, read with `vars`. With no
/// declared token anywhere (`declared` empty) `env` is left as it is. When repositories with
/// tokens are declared but none is the task's (`access` is `None`), the writer's tokens are
/// removed and none is given. A token that is not set gives no `GH_TOKEN`.
pub fn use_repository_token(
    env: &mut BTreeMap<String, String>,
    declared: &[RepoAccess],
    access: Option<&RepoAccess>,
    vars: &dyn Fn(&str) -> Option<String>,
) {
    if declared.is_empty() && access.is_none() {
        return;
    }
    env.remove("GH_TOKEN");
    env.remove("GITHUB_TOKEN");
    if let Some(token) = access
        .and_then(|access| vars(&access.token))
        .filter(|token| !token.is_empty())
    {
        env.insert("GH_TOKEN".to_string(), token);
    }
}
