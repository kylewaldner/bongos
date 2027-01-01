//! What a node may use to reach its task's code repository: the repository's declared URL and the
//! name of the secret that holds its token. The declared repositories with a token are kept here
//! by [`EngineWiring::set_declared`] (the app updates them with the settings); a node whose profile binds a
//! variable to that secret gets git's `remote.origin.url` and a `credential.helper` naming the
//! variable, through the environment alone, so no file, URL or argument holds the token. The
//! `wait` built-in takes the same repository's token for `gh`.
//!
//! With no declared token nothing here changes a node.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, RwLock};

use bongos_workflow_model::EnvEdit;

use crate::extensions::EngineWiring;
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
    /// The secrets of the repository's other tokens (those of its `tokens` table besides the
    /// default); empty for a repository without that table.
    pub other_tokens: Vec<String>,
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

/// What the open projects declare now, read at each [`EngineWiring::declared`].
type OpenDeclared = Arc<dyn Fn() -> Vec<RepoAccess> + Send + Sync>;

/// Whether merging a pull request ships its task, by repository name.
type Ships = Vec<(String, bool)>;

type OpenShips = Arc<dyn Fn() -> Ships + Send + Sync>;

/// The repository access the settings and the open projects give, held by the engine's wiring.
#[derive(Default)]
pub struct RepoAccessState {
    declared: RwLock<Vec<RepoAccess>>,
    open_declared: RwLock<Option<OpenDeclared>>,
    ships: RwLock<Ships>,
    open_ships: RwLock<Option<OpenShips>>,
}

impl EngineWiring {
    /// Replaces the declared repositories that have a token, as the settings had them.
    pub fn set_declared(&self, declared: Vec<RepoAccess>) {
        *self
            .repo_access
            .declared
            .write()
            .unwrap_or_else(|e| e.into_inner()) = declared;
    }

    /// Sets where [`Self::declared`] reads the repositories the open projects declare. A project
    /// opens (or its verified definitions change) after the settings were last read, as in an
    /// engine host that opens its project once at start, so a snapshot taken with the settings
    /// would miss them.
    pub fn set_open_declared(&self, read: impl Fn() -> Vec<RepoAccess> + Send + Sync + 'static) {
        *self
            .repo_access
            .open_declared
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(read));
    }

    /// The declared repositories that have a token: those the open projects declare now, then
    /// those of the settings with another name. The callback runs with no lock held.
    pub fn declared(&self) -> Vec<RepoAccess> {
        #[cfg(test)]
        if let Some(declared) = TEST_DECLARED.with(|declared| declared.borrow().clone()) {
            return declared;
        }
        let open = self
            .repo_access
            .open_declared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let snapshot = self
            .repo_access
            .declared
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        merge_declared(open.map(|read| read()).unwrap_or_default(), snapshot)
    }

    /// Replaces each repository's `merge_is_ship` as the settings have it.
    pub fn set_ships(&self, ships: Ships) {
        *self
            .repo_access
            .ships
            .write()
            .unwrap_or_else(|e| e.into_inner()) = ships;
    }

    /// Sets where [`Self::merge_is_ship`] reads the `merge_is_ship` the open projects declare,
    /// read at each call for the reason [`Self::set_open_declared`] gives.
    pub fn set_open_ships(&self, read: impl Fn() -> Ships + Send + Sync + 'static) {
        *self
            .repo_access
            .open_ships
            .write()
            .unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(read));
    }

    /// Whether merging the pull request of a task whose repositories are `repositories` ships
    /// it: `own` (the task's own `merge_is_ship`) when set, else its repository's, as the open
    /// projects declare it or else the settings have it.
    pub fn merge_is_ship(&self, repositories: &[String], own: Option<bool>) -> bool {
        let open = self
            .repo_access
            .open_ships
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut known = open.map(|read| read()).unwrap_or_default();
        let snapshot = self
            .repo_access
            .ships
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        for entry in snapshot {
            if !known.iter().any(|(name, _)| *name == entry.0) {
                known.push(entry);
            }
        }
        ships_on_merge(&known, repositories, own)
    }
}

// The process's own copy of the declared repositories, for the readers of the scoped tokens
// that hold no engine wiring (the token policy, a detached node, a lane's staleness check). The
// app keeps it and the wiring's in step ([`crate::builtin_run`]).
static DECLARED: RwLock<Vec<RepoAccess>> = RwLock::new(Vec::new());

static OPEN_DECLARED: RwLock<Option<OpenDeclared>> = RwLock::new(None);

/// Replaces the declared repositories that have a token, as the settings had them, for
/// [`declared`].
pub fn set_declared(declared: Vec<RepoAccess>) {
    *DECLARED.write().unwrap_or_else(|e| e.into_inner()) = declared;
}

/// Sets where [`declared`] reads the repositories the open projects declare, for the reason
/// [`EngineWiring::set_open_declared`] gives.
pub fn set_open_declared(read: impl Fn() -> Vec<RepoAccess> + Send + Sync + 'static) {
    *OPEN_DECLARED.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(read));
}

/// The declared repositories that have a token: those the open projects declare now, then those
/// of the settings with another name.
pub fn declared() -> Vec<RepoAccess> {
    #[cfg(test)]
    if let Some(declared) = TEST_DECLARED.with(|declared| declared.borrow().clone()) {
        return declared;
    }
    let open = OPEN_DECLARED
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let snapshot = DECLARED.read().unwrap_or_else(|e| e.into_inner()).clone();
    merge_declared(open.map(|read| read()).unwrap_or_default(), snapshot)
}

/// Every repository the open projects or the settings declare, by name, with or without a URL or
/// a token: the names of [`declared`], then those [`EngineWiring::merge_is_ship`] knows except the ones that
/// declare named tokens (their other tokens are known only through [`declared`]).
pub fn declared_names() -> Vec<String> {
    let declared = declared();
    #[cfg(test)]
    if TEST_DECLARED.with(|declared| declared.borrow().is_some()) {
        return names_of(
            &declared,
            TEST_NAMES.with(|names| names.borrow().clone()),
            &TEST_NAMED.with(|named| named.borrow().clone()),
        );
    }
    let known = known_ships().into_iter().map(|(name, _)| name).collect();
    names_of(&declared, known, &with_named_tokens())
}

/// The names of `declared`, then those of `known` it lacks that are not in `named` (repositories
/// that declare named tokens).
pub(crate) fn names_of(
    declared: &[RepoAccess],
    known: Vec<String>,
    named: &[String],
) -> Vec<String> {
    let mut names: Vec<String> = declared.iter().map(|access| access.name.clone()).collect();
    for name in known {
        if !names.contains(&name) && !named.contains(&name) {
            names.push(name);
        }
    }
    names
}

static NAMED: RwLock<Vec<String>> = RwLock::new(Vec::new());

static OPEN_NAMED: RwLock<Option<Arc<dyn Fn() -> Vec<String> + Send + Sync>>> = RwLock::new(None);

/// Replaces the names of the repositories that declare named tokens, as the settings were read.
pub fn set_named(named: Vec<String>) {
    *NAMED.write().unwrap_or_else(|e| e.into_inner()) = named;
}

/// Sets where [`declared_names`] reads the names of the repositories the open projects declare
/// with named tokens, read at each call for the reason [`set_open_declared`] gives.
pub fn set_open_named(read: impl Fn() -> Vec<String> + Send + Sync + 'static) {
    *OPEN_NAMED.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(read));
}

/// The names of the repositories the open projects or the settings declare with a `tokens` table.
pub fn declared_with_named_tokens() -> Vec<String> {
    #[cfg(test)]
    if TEST_DECLARED.with(|declared| declared.borrow().is_some()) {
        return TEST_NAMED.with(|named| named.borrow().clone());
    }
    with_named_tokens()
}

/// The repositories that declare named tokens: those of the open projects now, then the snapshot.
fn with_named_tokens() -> Vec<String> {
    let open = OPEN_NAMED.read().unwrap_or_else(|e| e.into_inner()).clone();
    let mut named = open.map(|read| read()).unwrap_or_default();
    named.extend(
        NAMED
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned(),
    );
    named
}

#[cfg(test)]
thread_local! {
    /// What [`declared`] answers on this thread in place of the process's lists, while a
    /// [`DeclaredOnThisThread`] lives.
    static TEST_DECLARED: std::cell::RefCell<Option<Vec<RepoAccess>>> =
        const { std::cell::RefCell::new(None) };
    /// The names [`declared_names`] adds to those of `TEST_DECLARED` on this thread.
    static TEST_NAMES: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The names that declare named tokens on this thread: [`declared_names`] leaves those of
    /// `TEST_NAMES` out, and [`declared_with_named_tokens`] answers them.
    static TEST_NAMED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Makes [`declared`] answer `declared` on this thread until it is dropped, so a test never
/// changes what another test reads.
#[cfg(test)]
pub(crate) struct DeclaredOnThisThread(());

#[cfg(test)]
impl DeclaredOnThisThread {
    pub(crate) fn new(declared: Vec<RepoAccess>) -> Self {
        Self::with_names(declared, Vec::new())
    }

    /// Also makes [`declared_names`] answer `names` after the names of `declared`, as for
    /// repositories declared without a URL or a token.
    pub(crate) fn with_names(declared: Vec<RepoAccess>, names: Vec<String>) -> Self {
        TEST_DECLARED.with(|cell| *cell.borrow_mut() = Some(declared));
        TEST_NAMES.with(|cell| *cell.borrow_mut() = names);
        Self(())
    }

    /// Marks `named` as repositories that declare named tokens (a `tokens` table), with or without
    /// a URL.
    pub(crate) fn with_named_tokens(self, named: Vec<String>) -> Self {
        TEST_NAMED.with(|cell| *cell.borrow_mut() = named);
        self
    }
}

#[cfg(test)]
impl Drop for DeclaredOnThisThread {
    fn drop(&mut self) {
        TEST_DECLARED.with(|cell| *cell.borrow_mut() = None);
        TEST_NAMES.with(|cell| cell.borrow_mut().clear());
        TEST_NAMED.with(|cell| cell.borrow_mut().clear());
    }
}

/// `open` with every entry of `snapshot` whose name it does not have: a project's declaration
/// gives a repository's URL and token over the settings' entry of the same name.
pub(crate) fn merge_declared(open: Vec<RepoAccess>, snapshot: Vec<RepoAccess>) -> Vec<RepoAccess> {
    let mut merged = open;
    for access in snapshot {
        if !merged.iter().any(|known| known.name == access.name) {
            merged.push(access);
        }
    }
    merged
}

static SHIPS: RwLock<Ships> = RwLock::new(Vec::new());

static OPEN_SHIPS: RwLock<Option<OpenShips>> = RwLock::new(None);

/// Replaces each repository's `merge_is_ship` as the settings have it, for [`declared_names`].
pub fn set_ships(ships: Ships) {
    *SHIPS.write().unwrap_or_else(|e| e.into_inner()) = ships;
}

/// Sets where [`declared_names`] reads the `merge_is_ship` the open projects declare, read at
/// each call for the reason [`EngineWiring::set_open_declared`] gives.
pub fn set_open_ships(read: impl Fn() -> Ships + Send + Sync + 'static) {
    *OPEN_SHIPS.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(read));
}

/// Each repository's `merge_is_ship` as the open projects declare it, then the settings' entries
/// of other names: every repository declared, with or without a URL or a token.
fn known_ships() -> Ships {
    let open = OPEN_SHIPS.read().unwrap_or_else(|e| e.into_inner()).clone();
    let mut known = open.map(|read| read()).unwrap_or_default();
    for entry in SHIPS.read().unwrap_or_else(|e| e.into_inner()).iter() {
        if !known.iter().any(|(name, _)| *name == entry.0) {
            known.push(entry.clone());
        }
    }
    known
}

/// [`EngineWiring::merge_is_ship`] over `known`: the task's repository is the first of
/// `repositories`, else the only one known; one that is not known ships on merge, the
/// repositories' default.
pub(crate) fn ships_on_merge(
    known: &[(String, bool)],
    repositories: &[String],
    own: Option<bool>,
) -> bool {
    if let Some(own) = own {
        return own;
    }
    let entry = match repositories.first() {
        Some(name) => known.iter().find(|(known, _)| known == name),
        None => match known {
            [only] => Some(only),
            _ => None,
        },
    };
    entry.is_none_or(|(_, ships)| *ships)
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

/// `access` with the secret `chosen` names for its repository in place of the declared default.
fn with_chosen(access: RepoAccess, chosen: &BTreeMap<String, String>) -> RepoAccess {
    match chosen.get(&access.name) {
        Some(secret) => RepoAccess {
            token: secret.clone(),
            ..access
        },
        None => access,
    }
}

/// The credential of a node of a run with `repositories` and `edits`, from the declared
/// repositories, with the engine's own executable answering git. The token is the secret
/// `chosen` names for the task repository (the node's chosen token), else the declared default.
/// `origin_configured` tells whether the task repository configures `remote.origin.url` itself.
pub fn credential_for(
    declared: &[RepoAccess],
    repositories: &[String],
    edits: &[EnvEdit],
    chosen: &BTreeMap<String, String>,
    remote: &dyn Fn() -> Option<String>,
    origin_configured: &dyn Fn() -> bool,
) -> Option<GitCredential> {
    let access = with_chosen(task_access(declared, repositories, remote)?, chosen);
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
/// removed and none is given. A token that is not set gives no `GH_TOKEN`. The secret `chosen`
/// names for the task repository (the node's chosen token) is read in place of the declared
/// default.
pub fn use_repository_token(
    env: &mut BTreeMap<String, String>,
    declared: &[RepoAccess],
    access: Option<&RepoAccess>,
    chosen: &BTreeMap<String, String>,
    vars: &dyn Fn(&str) -> Option<String>,
) {
    if declared.is_empty() && access.is_none() {
        return;
    }
    env.remove("GH_TOKEN");
    env.remove("GITHUB_TOKEN");
    if let Some(token) = access
        .map(|access| with_chosen(access.clone(), chosen))
        .and_then(|access| vars(&access.token))
        .filter(|token| !token.is_empty())
    {
        env.insert("GH_TOKEN".to_string(), token);
    }
}
