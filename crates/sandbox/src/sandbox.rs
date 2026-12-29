//! Cross-platform sandboxing for commands run on behalf of the agent.
//!
//! The public API is intentionally platform-neutral. Internally, macOS uses
//! Seatbelt (`sandbox-exec`), Linux uses Bubblewrap (`bwrap`), and Windows uses
//! Bubblewrap inside WSL. Restricted-network policies are enforced by an
//! in-process HTTP/HTTPS proxy (the `http_proxy` crate) that this crate
//! constructs and owns; callers only describe intent via [`SandboxPolicy`].
//!
//! # D-Bus session bus
//!
//! When hidden paths are set (see [`hidden`]) and they include the session bus
//! (`$XDG_RUNTIME_DIR/bus`, usually `/run/user/<uid>/bus`, or the path in
//! `DBUS_SESSION_BUS_ADDRESS`) and the keyring's socket, neither is reachable inside a job. Tools
//! that read their tokens from the keyring (such as `gh`) then cannot get them inside a job and
//! need the token some other way (for `gh`, `GH_TOKEN`). An abstract bus address has no path to
//! hide, so a job that keeps the host network is refused and a job in its own network namespace
//! runs without `DBUS_SESSION_BUS_ADDRESS`.
//!
//! With nothing hidden the bus stays reachable as before: the whole filesystem is bound
//! read-only, and connecting to a Unix socket is not a write, so a sandboxed program can talk to
//! every service on the user's bus. That includes the Secret Service (the keyring) and
//! `systemd --user` (which can start units outside the sandbox). In that case the sandbox is not
//! a boundary against the session bus: treat a sandboxed program as able to read the user's
//! stored secrets and to run code as the user through the bus. Through the bus a sandboxed
//! program can also get around the filesystem and network policies, so they bind only programs
//! that do not use the bus.

use std::{
    collections::HashMap,
    fmt,
    path::{Path, PathBuf},
    process::Output,
};

use http_proxy::ProxyHandle;
#[cfg(not(target_os = "windows"))]
use http_proxy::{Allowlist, HostPattern, ProxyConfig, ProxyEvent, UpstreamProxy};

pub mod hidden;

#[cfg(target_os = "linux")]
mod linux_bubblewrap;

#[cfg(target_os = "macos")]
mod macos_seatbelt;

#[cfg(target_os = "windows")]
mod windows_wsl;

#[cfg(target_os = "windows")]
pub(crate) const WSL_SANDBOX_UNAVAILABLE_PREFIX: &str = "Windows sandboxing via WSL is unavailable";

/// What a command is allowed to do, expressed as intent. This is the entire
/// public configuration surface; how each policy is enforced (Seatbelt rules,
/// Bubblewrap flags, a loopback proxy, …) is an implementation detail.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SandboxPolicy {
    pub fs: SandboxFsPolicy,
    pub network: SandboxNetPolicy,
    pub git: GitSandboxPolicy,
    /// Paths inside the writable roots that stay read-only in place. Each must
    /// be absolute and not a symlink (otherwise [`SandboxError::MaskInvalid`])
    /// and, on Linux, must exist when a command is wrapped (a missing one is
    /// refused with [`SandboxError::MaskMissing`], never skipped or widened to
    /// a parent). On macOS a missing mask is denied only while its parent
    /// exists, so macOS callers should pass existing paths too.
    ///
    /// Masks are meant for paths directly under a writable root (for example
    /// `<root>/.git`), where the root's own bind mount protects them. A deeper
    /// mask does not stop the process renaming an ancestor directory between
    /// the root and the mask and recreating the path.
    pub read_only_masks: Vec<PathBuf>,
}

/// Filesystem policy for a sandboxed command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SandboxFsPolicy {
    /// Allow unrestricted filesystem writes.
    Unrestricted,
    /// Reads are allowed everywhere; writes are confined to these directory
    /// subtrees (and the standard ephemeral locations the platform provides).
    /// A program that uses the D-Bus session bus can get around this (see the module docs).
    Restricted { writable_paths: Vec<PathBuf> },
}

/// Outbound-network policy for a sandboxed command.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SandboxNetPolicy {
    /// Allow unrestricted outbound network access.
    Unrestricted,
    /// Block all outbound network access.
    /// A program that uses the D-Bus session bus can get around this (see the module docs).
    Blocked,
    /// Allow outbound HTTP(S) only to these hostnames (exact hosts or
    /// leading-`*.` subdomain wildcards), enforced by an in-process proxy.
    /// A program that uses the D-Bus session bus can get around this (see the module docs).
    Restricted { allowed_domains: Vec<String> },
}

/// Policy for the project's Git directories (`.git`). The agent computes the
/// directory list because locating it requires Git knowledge the sandbox layer
/// can't derive itself — a linked worktree's `.git` is a gitlink pointing at a
/// common dir elsewhere, and discovered repositories can live outside the
/// project. Both variants carry the same dirs; the variant selects how they're
/// treated.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GitSandboxPolicy {
    /// `.git` contents are protected: read-only on Linux; content reads and
    /// writes denied on macOS (metadata stays visible either way).
    Denied { git_dirs: Vec<PathBuf> },
    /// `.git` contents are writable (these dirs are made writable).
    Allowed { git_dirs: Vec<PathBuf> },
}

impl Default for GitSandboxPolicy {
    /// Git directories protected, none known — the safe default.
    fn default() -> Self {
        GitSandboxPolicy::Denied {
            git_dirs: Vec::new(),
        }
    }
}

impl GitSandboxPolicy {
    /// The `.git` directories this policy governs, regardless of variant.
    pub fn git_dirs(&self) -> &[PathBuf] {
        match self {
            GitSandboxPolicy::Denied { git_dirs } | GitSandboxPolicy::Allowed { git_dirs } => {
                git_dirs
            }
        }
    }

    /// Whether `.git` contents are writable.
    pub fn allows_writes(&self) -> bool {
        matches!(self, GitSandboxPolicy::Allowed { .. })
    }

    /// Combine two layers: `Allowed` (more permissive) wins, and the governed
    /// `.git` directories union.
    pub fn merge(self, other: GitSandboxPolicy) -> GitSandboxPolicy {
        let allowed = self.allows_writes() || other.allows_writes();
        let (GitSandboxPolicy::Denied { mut git_dirs }
        | GitSandboxPolicy::Allowed { mut git_dirs }) = self;
        let (GitSandboxPolicy::Denied {
            git_dirs: other_dirs,
        }
        | GitSandboxPolicy::Allowed {
            git_dirs: other_dirs,
        }) = other;
        for path in other_dirs {
            if !git_dirs.contains(&path) {
                git_dirs.push(path);
            }
        }
        if allowed {
            GitSandboxPolicy::Allowed { git_dirs }
        } else {
            GitSandboxPolicy::Denied { git_dirs }
        }
    }
}

impl SandboxPolicy {
    /// Combine two policies into the least-restrictive policy that satisfies
    /// both (a set union per dimension). Used to layer the user's persistent
    /// settings, this thread's grants, and a command's request into the single
    /// policy that is actually enforced.
    pub fn merge(self, other: SandboxPolicy) -> SandboxPolicy {
        SandboxPolicy {
            fs: self.fs.merge(other.fs),
            network: self.network.merge(other.network),
            git: self.git.merge(other.git),
            read_only_masks: merge_paths(self.read_only_masks, other.read_only_masks),
        }
    }

    /// Replace the Git policy, keeping the fs/network policy. The UI builds the
    /// fs/network halves from settings/grants (which don't know the project's
    /// `.git` locations) and then attaches the agent-computed Git policy here.
    pub fn with_git(mut self, git: GitSandboxPolicy) -> Self {
        self.git = git;
        self
    }
}

/// Union two path lists, keeping the first list's order and skipping
/// duplicates.
fn merge_paths(mut paths: Vec<PathBuf>, other: Vec<PathBuf>) -> Vec<PathBuf> {
    for path in other {
        if !paths.contains(&path) {
            paths.push(path);
        }
    }
    paths
}

impl SandboxFsPolicy {
    /// Unrestricted access dominates; otherwise the writable subtrees union.
    pub fn merge(self, other: SandboxFsPolicy) -> SandboxFsPolicy {
        match (self, other) {
            (SandboxFsPolicy::Unrestricted, _) | (_, SandboxFsPolicy::Unrestricted) => {
                SandboxFsPolicy::Unrestricted
            }
            (
                SandboxFsPolicy::Restricted {
                    writable_paths: mut a,
                },
                SandboxFsPolicy::Restricted { writable_paths: b },
            ) => {
                for path in b {
                    if !a.contains(&path) {
                        a.push(path);
                    }
                }
                SandboxFsPolicy::Restricted { writable_paths: a }
            }
        }
    }
}

impl SandboxNetPolicy {
    /// Unrestricted access dominates and `Blocked` is the identity; otherwise the
    /// allowed domains union.
    pub fn merge(self, other: SandboxNetPolicy) -> SandboxNetPolicy {
        match (self, other) {
            (SandboxNetPolicy::Unrestricted, _) | (_, SandboxNetPolicy::Unrestricted) => {
                SandboxNetPolicy::Unrestricted
            }
            (SandboxNetPolicy::Blocked, other) | (other, SandboxNetPolicy::Blocked) => other,
            (
                SandboxNetPolicy::Restricted {
                    allowed_domains: mut a,
                },
                SandboxNetPolicy::Restricted { allowed_domains: b },
            ) => {
                for domain in b {
                    if !a.contains(&domain) {
                        a.push(domain);
                    }
                }
                SandboxNetPolicy::Restricted { allowed_domains: a }
            }
        }
    }
}

/// A command and its execution environment, before sandbox wrapping.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CommandAndArgs {
    /// Program to execute.
    pub program: String,
    /// Arguments passed to `program`.
    pub args: Vec<String>,
    /// Environment variables for the spawned process.
    pub env: HashMap<String, String>,
    /// Working directory for the spawned process.
    pub cwd: Option<PathBuf>,
}

/// A command transformed to run inside the platform sandbox. Plain data: spawn
/// it however you like (PTY, `std::process`, …). The resources that must
/// outlive the spawned process live in the [`Sandbox`] that produced this, not
/// here — keep the `Sandbox` alive for the command's duration.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WrappedCommand {
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cwd: Option<PathBuf>,
}

/// Errors returned by the sandbox abstraction.
#[derive(Debug, Clone, Eq, PartialEq)]
pub enum SandboxError {
    /// No sandbox implementation is available for this platform.
    UnsupportedPlatform,
    /// No usable Bubblewrap executable was found.
    BwrapNotFound,
    /// The only Bubblewrap executable found is setuid-root, which is refused.
    BwrapSetuidRejected,
    /// Bubblewrap was found but failed to create the sandbox.
    SandboxProbeFailed(String),
    /// The sandbox bridge executable path could not be resolved.
    BridgeExecutableUnavailable(String),
    /// Windows sandboxing through WSL is unavailable.
    WslUnavailable(String),
    /// The requested sandbox policy is not supported on this platform.
    UnsupportedPolicy(String),
    /// The sandbox request is invalid (e.g. a malformed allowed-domain).
    InvalidRequest(String),
    /// An I/O error occurred (e.g. spawning the network proxy).
    Io(String),
    /// A read-only mask names a path that does not exist, so it can't be bound
    /// read-only in place. Refused rather than skipped or widened to a parent.
    MaskMissing(PathBuf),
    /// A read-only mask is not usable (not absolute, or a symlink).
    MaskInvalid(PathBuf, &'static str),
    /// Any other sandbox setup failure.
    Other(String),
}

impl fmt::Display for SandboxError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SandboxError::UnsupportedPlatform => {
                write!(formatter, "sandboxing is not supported on this platform")
            }
            SandboxError::BwrapNotFound => {
                write!(formatter, "`bwrap` was not found on PATH")
            }
            SandboxError::BwrapSetuidRejected => write!(
                formatter,
                "the only available `bwrap` is setuid-root, which bongos refuses to run"
            ),
            SandboxError::SandboxProbeFailed(detail) => write!(
                formatter,
                "`bwrap` is present but failed to create a sandbox (unprivileged user \
                 namespaces may be disabled): {detail}"
            ),
            SandboxError::BridgeExecutableUnavailable(message) => write!(
                formatter,
                "failed to resolve sandbox bridge executable: {message}"
            ),
            SandboxError::WslUnavailable(message) => write!(formatter, "{message}"),
            SandboxError::UnsupportedPolicy(message) => write!(formatter, "{message}"),
            SandboxError::InvalidRequest(message) => write!(formatter, "{message}"),
            SandboxError::Io(message) => write!(formatter, "{message}"),
            SandboxError::MaskMissing(path) => write!(
                formatter,
                "read-only mask {} does not exist, so the sandbox refuses to run",
                path.display()
            ),
            SandboxError::MaskInvalid(path, reason) => write!(
                formatter,
                "read-only mask {} is invalid ({reason}), so the sandbox refuses to run",
                path.display()
            ),
            SandboxError::Other(message) => write!(formatter, "{message}"),
        }
    }
}

impl std::error::Error for SandboxError {}

/// Resolved filesystem setup derived from [`SandboxFsPolicy`].
struct FsSetup {
    allow_fs_write: bool,
    writable_paths: Vec<PathBuf>,
}

/// Resolved network plan derived from [`SandboxNetPolicy`]. For the restricted
/// case the allowlist is parsed up front; the proxy itself is spawned lazily on
/// the first [`Sandbox::wrap`] so its upstream-proxy chaining can read the
/// command's environment.
enum NetSetup {
    Unrestricted,
    Blocked,
    // Restricted networking is rejected up front on Windows, so this variant is
    // never constructed there.
    #[cfg(not(target_os = "windows"))]
    Restricted {
        allowlist: Allowlist,
    },
}

/// A live sandbox: it owns the per-policy resources (the network proxy, and on
/// macOS the temporary Seatbelt policy file) and produces sandboxed command
/// invocations via [`Sandbox::wrap`] / [`Sandbox::execute`].
///
/// Keep it alive for as long as commands wrapped by it are running; dropping it
/// tears down the proxy.
pub struct Sandbox {
    fs: FsSetup,
    network: NetSetup,
    /// The project's `.git` directories and whether they're writable. Enforced
    /// on macOS/Linux; ignored by the WSL sandbox for now.
    git: GitSandboxPolicy,
    /// Paths kept read-only in place inside the writable roots.
    read_only_masks: Vec<PathBuf>,
    /// In-process network proxy for the restricted-network case, spawned on the
    /// first `wrap`. Dropped on a background thread (the join blocks).
    proxy: Option<ProxyHandle>,
    #[cfg(target_os = "macos")]
    seatbelt_config: Option<macos_seatbelt::SeatbeltConfigFile>,
}

impl Sandbox {
    /// Create a sandbox for `policy`, validating it for the current platform.
    ///
    /// This does not spawn the network proxy or probe `bwrap`; the proxy is
    /// created lazily on the first [`Sandbox::wrap`] (so it can chain through an
    /// upstream proxy named in the command's environment), and `bwrap`
    /// availability is checked separately via [`Sandbox::can_create`].
    pub fn new(policy: SandboxPolicy) -> Result<Self, SandboxError> {
        let fs = match policy.fs {
            SandboxFsPolicy::Unrestricted => FsSetup {
                allow_fs_write: true,
                writable_paths: Vec::new(),
            },
            SandboxFsPolicy::Restricted { writable_paths } => FsSetup {
                allow_fs_write: false,
                writable_paths,
            },
        };

        let network = match policy.network {
            SandboxNetPolicy::Unrestricted => NetSetup::Unrestricted,
            SandboxNetPolicy::Blocked => NetSetup::Blocked,
            SandboxNetPolicy::Restricted { allowed_domains } => {
                resolve_restricted_network(&allowed_domains)?
            }
        };

        Ok(Self {
            fs,
            network,
            git: policy.git,
            read_only_masks: policy.read_only_masks,
            proxy: None,
            #[cfg(target_os = "macos")]
            seatbelt_config: None,
        })
    }

    /// Check whether the platform sandbox can be created for `policy` without
    /// actually building a command or spawning the proxy. On Linux this runs a
    /// brief `bwrap` probe (call it off the main thread); on macOS it checks that Seatbelt's
    /// launcher is an executable file.
    pub fn can_create(policy: &SandboxPolicy, cwd: Option<&Path>) -> Result<(), SandboxError> {
        #[cfg(target_os = "linux")]
        {
            let writable = policy_writable_paths(policy);
            let writable: Vec<&Path> = writable.iter().map(PathBuf::as_path).collect();
            let permissions = linux_bubblewrap::SandboxPermissions {
                network: linux_probe_network(&policy.network),
                allow_fs_write: matches!(policy.fs, SandboxFsPolicy::Unrestricted),
            };
            linux_bubblewrap::check_can_create_sandbox(&writable, permissions, cwd)
                .map_err(map_linux_status)
        }
        #[cfg(target_os = "windows")]
        {
            let _ = cwd;
            if matches!(policy.network, SandboxNetPolicy::Restricted { .. }) {
                return Err(unsupported_restricted_network_on_windows());
            }
            Ok(())
        }
        // Seatbelt's launcher is run by a fixed path, so the probe checks that it is there.
        #[cfg(target_os = "macos")]
        {
            let _ = (policy, cwd);
            macos_seatbelt::check_launcher().map_err(map_anyhow_error)
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        {
            let _ = (policy, cwd);
            Ok(())
        }
    }

    /// Transform `command` into the invocation that runs it inside this sandbox.
    /// The returned [`WrappedCommand`] is plain data; keep `self` alive while it
    /// runs (it owns the proxy and any per-command policy file).
    pub async fn wrap(&mut self, command: &CommandAndArgs) -> Result<WrappedCommand, SandboxError> {
        #[cfg(target_os = "linux")]
        {
            self.wrap_linux(command)
        }
        #[cfg(target_os = "macos")]
        {
            self.wrap_macos(command)
        }
        #[cfg(target_os = "windows")]
        {
            self.wrap_windows(command).await
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
        {
            let _ = command;
            Err(SandboxError::UnsupportedPlatform)
        }
    }

    /// Run `command` inside the sandbox to completion and collect its output.
    /// Convenience for non-interactive callers; interactive callers (PTYs) use
    /// [`Sandbox::wrap`].
    #[allow(
        clippy::disallowed_methods,
        reason = "this is the blocking convenience API; interactive callers use `wrap`"
    )]
    pub async fn execute(&mut self, command: &CommandAndArgs) -> Result<Output, SandboxError> {
        let wrapped = self.wrap(command).await?;
        let mut process = std::process::Command::new(&wrapped.program);
        process.args(&wrapped.args).envs(&wrapped.env);
        if let Some(cwd) = &wrapped.cwd {
            process.current_dir(cwd);
        }
        process
            .output()
            .map_err(|error| SandboxError::Io(error.to_string()))
    }

    /// Drop this sandbox on the *current* thread, tearing down the network proxy
    /// inline (its `Drop` joins a listener thread after a loopback wakeup
    /// connect).
    ///
    /// The blanket [`Drop`] impl instead offloads that join to a fresh thread,
    /// so an accidental drop on a latency-sensitive thread (e.g. the UI thread)
    /// can never block. Call this only when you are *already* on a background
    /// thread or executor and want the teardown to finish before the surrounding
    /// task completes — it avoids spawning a throwaway thread to do work the
    /// current one can do.
    pub fn drop_on_current_thread(mut self) {
        // Drop the proxy here, synchronously, so the `Drop` impl below sees
        // `None` and doesn't spawn a thread to repeat the work.
        drop(self.proxy.take());
    }

    /// Spawn the restricted-network proxy if it isn't running yet, point the
    /// command env at it, and return its `(port, host socket path)`. Returns
    /// `None` for non-restricted network policies.
    #[cfg(not(target_os = "windows"))]
    fn ensure_restricted_proxy(
        &mut self,
        env: &mut HashMap<String, String>,
    ) -> Result<Option<(u16, Option<PathBuf>)>, SandboxError> {
        let NetSetup::Restricted { allowlist } = &self.network else {
            return Ok(None);
        };

        if self.proxy.is_none() {
            let upstream = upstream_proxy_from_env(env);
            let (events_tx, events_rx) = futures::channel::mpsc::unbounded();
            let config = ProxyConfig {
                allowlist: allowlist.clone(),
                upstream,
                events: events_tx,
            };
            #[cfg(target_os = "linux")]
            let handle = ProxyHandle::spawn_unix_temp(config);
            #[cfg(not(target_os = "linux"))]
            let handle = ProxyHandle::spawn(config);
            let handle = handle.map_err(|error| {
                SandboxError::Io(format!("failed to start network proxy: {error:#}"))
            })?;
            spawn_proxy_event_logger(events_rx);
            self.proxy = Some(handle);
        }

        let proxy = self
            .proxy
            .as_ref()
            .expect("proxy was just ensured to be present");
        let port = proxy.port();
        apply_proxy_env(env, port);
        Ok(Some((port, proxy.socket_path().map(PathBuf::from))))
    }

    /// Split the policy's `.git` directories into (writable, protected) sets for
    /// the enforcement layers. When the whole filesystem is writable the split
    /// is empty (Git protection is moot); otherwise `Allowed` git dirs are
    /// writable and `Denied` git dirs are protected.
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn git_path_split(&self) -> (Vec<PathBuf>, Vec<PathBuf>) {
        if self.fs.allow_fs_write {
            return (Vec::new(), Vec::new());
        }
        match &self.git {
            GitSandboxPolicy::Allowed { git_dirs } => (git_dirs.clone(), Vec::new()),
            GitSandboxPolicy::Denied { git_dirs } => (Vec::new(), git_dirs.clone()),
        }
    }

    #[cfg(target_os = "linux")]
    fn wrap_linux(&mut self, command: &CommandAndArgs) -> Result<WrappedCommand, SandboxError> {
        let hidden = hidden::current();
        self.wrap_linux_hiding(command, &hidden)
    }

    /// [`Sandbox::wrap_linux`] against an explicit hidden-path snapshot.
    #[cfg(target_os = "linux")]
    fn wrap_linux_hiding(
        &mut self,
        command: &CommandAndArgs,
        hidden: &[PathBuf],
    ) -> Result<WrappedCommand, SandboxError> {
        check_masks_exist(&self.read_only_masks)?;

        // The command sees its own environment over the inherited one, so the
        // bus it would use is the one named there, else the inherited one.
        let bus_address = command
            .env
            .get(hidden::SESSION_BUS_VAR)
            .cloned()
            .or_else(|| std::env::var(hidden::SESSION_BUS_VAR).ok());
        let abstract_bus = !hidden.is_empty()
            && bus_address
                .as_deref()
                .is_some_and(hidden::is_abstract_bus_address);
        if abstract_bus && matches!(self.network, NetSetup::Unrestricted) {
            // Abstract sockets live in the network namespace, which this job
            // shares with the host, and no mount can cover them.
            return Err(SandboxError::UnsupportedPolicy(
                hidden::ABSTRACT_BUS_REFUSAL.to_string(),
            ));
        }
        let unset_env: &[&str] = if abstract_bus {
            &[hidden::SESSION_BUS_VAR]
        } else {
            &[]
        };

        let mut env = command.env.clone();
        if abstract_bus {
            env.remove(hidden::SESSION_BUS_VAR);
        }
        let proxy = self.ensure_restricted_proxy(&mut env)?;

        let network = match &self.network {
            NetSetup::Unrestricted => linux_bubblewrap::NetworkAccess::All,
            NetSetup::Blocked => linux_bubblewrap::NetworkAccess::None,
            NetSetup::Restricted { .. } => linux_bubblewrap::NetworkAccess::LocalhostPort(
                proxy.as_ref().map(|(port, _)| *port).unwrap_or(0),
            ),
        };
        let proxy_socket_path = proxy.as_ref().and_then(|(_, socket)| socket.clone());

        let permissions = linux_bubblewrap::SandboxPermissions {
            network,
            allow_fs_write: self.fs.allow_fs_write,
        };
        let (git_writable, git_protected) = self.git_path_split();
        let mut writable: Vec<&Path> = self
            .fs
            .writable_paths
            .iter()
            .map(PathBuf::as_path)
            .collect();
        writable.extend(git_writable.iter().map(PathBuf::as_path));
        let protected_git_dirs: Vec<&Path> = git_protected.iter().map(PathBuf::as_path).collect();
        let read_only_masks: Vec<&Path> =
            self.read_only_masks.iter().map(PathBuf::as_path).collect();

        let bridge_program = std::env::current_exe()
            .map_err(|error| SandboxError::BridgeExecutableUnavailable(error.to_string()))?;
        let bridge_program = bridge_program.to_str().ok_or_else(|| {
            SandboxError::BridgeExecutableUnavailable(format!(
                "current executable path contains invalid UTF-8: {}",
                bridge_program.display()
            ))
        })?;

        let (program, args) = linux_bubblewrap::wrap_invocation(
            bridge_program,
            permissions,
            &writable,
            &protected_git_dirs,
            &read_only_masks,
            hidden,
            unset_env,
            command.cwd.as_deref(),
            &command.program,
            &command.args,
            proxy_socket_path.as_deref(),
        )
        .map_err(map_anyhow_error)?;

        Ok(WrappedCommand {
            program,
            args,
            env,
            cwd: command.cwd.clone(),
        })
    }

    #[cfg(target_os = "macos")]
    fn wrap_macos(&mut self, command: &CommandAndArgs) -> Result<WrappedCommand, SandboxError> {
        let mut env = command.env.clone();
        let proxy = self.ensure_restricted_proxy(&mut env)?;

        let network = match &self.network {
            NetSetup::Unrestricted => macos_seatbelt::NetworkAccess::All,
            NetSetup::Blocked => macos_seatbelt::NetworkAccess::None,
            NetSetup::Restricted { .. } => macos_seatbelt::NetworkAccess::LocalhostPort(
                proxy.as_ref().map(|(port, _)| *port).unwrap_or(0),
            ),
        };

        let permissions = macos_seatbelt::SandboxPermissions {
            network,
            allow_fs_write: self.fs.allow_fs_write,
        };
        let (git_writable, git_protected) = self.git_path_split();
        let mut writable: Vec<&Path> = self
            .fs
            .writable_paths
            .iter()
            .map(PathBuf::as_path)
            .collect();
        writable.extend(git_writable.iter().map(PathBuf::as_path));
        let protected: Vec<&Path> = git_protected.iter().map(PathBuf::as_path).collect();
        let read_only_masks: Vec<&Path> =
            self.read_only_masks.iter().map(PathBuf::as_path).collect();
        let hidden = hidden::current();
        let (program, args, config) = macos_seatbelt::wrap_invocation(
            &command.program,
            &command.args,
            &writable,
            &protected,
            &[],
            &read_only_masks,
            &hidden,
            permissions,
        )
        .map_err(map_anyhow_error)?;
        // Keep the temporary Seatbelt policy file alive for the command's life.
        self.seatbelt_config = Some(config);

        Ok(WrappedCommand {
            program,
            args,
            env,
            cwd: command.cwd.clone(),
        })
    }

    #[cfg(target_os = "windows")]
    async fn wrap_windows(
        &mut self,
        command: &CommandAndArgs,
    ) -> Result<WrappedCommand, SandboxError> {
        // Restricted host network access is rejected at `new` time on Windows.
        // Git-dir protection isn't enforced for the WSL sandbox yet, so the
        // policy's Git directories are intentionally ignored here.
        let _ = self.git.git_dirs();
        // Read-only masks aren't enforced for the WSL sandbox yet either.
        let _ = &self.read_only_masks;
        let permissions = windows_wsl::SandboxPermissions {
            allow_network: matches!(self.network, NetSetup::Unrestricted),
            allow_fs_write: self.fs.allow_fs_write,
        };
        let (program, args) = windows_wsl::wrap_invocation(
            command.program.clone(),
            command.args.clone(),
            self.fs.writable_paths.clone(),
            permissions,
            command.cwd.clone(),
            command.env.clone(),
        )
        .await
        .map_err(map_anyhow_error)?;

        Ok(WrappedCommand {
            program,
            args,
            env: command.env.clone(),
            cwd: command.cwd.clone(),
        })
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        // Dropping a `ProxyHandle` joins its listener thread after a loopback
        // wakeup connect; do that off whatever (possibly UI) thread is dropping
        // the sandbox so a slow shutdown can't stall it. Callers already on a
        // background executor should prefer `drop_on_current_thread` to avoid
        // this throwaway thread.
        if let Some(proxy) = self.proxy.take() {
            std::thread::spawn(move || drop(proxy));
        }
    }
}

/// Handle a possible re-exec of this binary as an in-sandbox helper.
///
/// Linux restricted-network runs launch this binary in bridge mode inside the
/// sandbox network namespace before spawning the real command. Call this at the
/// top of `main`, before normal argument parsing.
#[doc(hidden)]
pub fn run_sandbox_launcher_if_invoked() {
    #[cfg(target_os = "linux")]
    linux_bubblewrap::run_launcher_if_invoked();
}

/// Refuse a read-only mask that doesn't exist: bwrap can't bind a missing path
/// read-only, and skipping it or binding a parent instead would silently change
/// what is protected.
#[cfg(target_os = "linux")]
fn check_masks_exist(read_only_masks: &[PathBuf]) -> Result<(), SandboxError> {
    for mask in read_only_masks {
        if !mask.is_absolute() {
            return Err(SandboxError::MaskInvalid(mask.clone(), "not absolute"));
        }
        match std::fs::symlink_metadata(mask) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(SandboxError::MaskInvalid(mask.clone(), "is a symlink"));
            }
            Ok(_) => {}
            Err(_) => return Err(SandboxError::MaskMissing(mask.clone())),
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn policy_writable_paths(policy: &SandboxPolicy) -> Vec<PathBuf> {
    match &policy.fs {
        SandboxFsPolicy::Unrestricted => Vec::new(),
        SandboxFsPolicy::Restricted { writable_paths } => writable_paths.clone(),
    }
}

#[cfg(not(target_os = "windows"))]
fn resolve_restricted_network(allowed_domains: &[String]) -> Result<NetSetup, SandboxError> {
    let mut patterns = Vec::with_capacity(allowed_domains.len());
    for domain in allowed_domains {
        let pattern = HostPattern::parse(domain).map_err(|error| {
            SandboxError::InvalidRequest(format!("invalid network host '{domain}': {error}"))
        })?;
        patterns.push(pattern);
    }
    Ok(NetSetup::Restricted {
        allowlist: Allowlist::from_patterns(patterns),
    })
}

#[cfg(target_os = "windows")]
fn resolve_restricted_network(_allowed_domains: &[String]) -> Result<NetSetup, SandboxError> {
    Err(unsupported_restricted_network_on_windows())
}

#[cfg(target_os = "windows")]
fn unsupported_restricted_network_on_windows() -> SandboxError {
    SandboxError::UnsupportedPolicy(
        "restricted host network access is not yet supported for Windows sandboxes".to_string(),
    )
}

#[cfg(target_os = "linux")]
fn linux_probe_network(network: &SandboxNetPolicy) -> linux_bubblewrap::NetworkAccess {
    match network {
        SandboxNetPolicy::Unrestricted => linux_bubblewrap::NetworkAccess::All,
        SandboxNetPolicy::Blocked => linux_bubblewrap::NetworkAccess::None,
        // The probe only needs the network namespace flag, not a real port.
        SandboxNetPolicy::Restricted { .. } => linux_bubblewrap::NetworkAccess::LocalhostPort(0),
    }
}

#[cfg(not(target_os = "windows"))]
fn upstream_proxy_from_env(env: &HashMap<String, String>) -> Option<UpstreamProxy> {
    let url = first_nonempty_env_value(
        env,
        &[
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
            "HTTP_PROXY",
            "http_proxy",
        ],
    );
    let no_proxy = first_nonempty_env_value(env, &["NO_PROXY", "no_proxy"]);
    match UpstreamProxy::parse(url, no_proxy) {
        Ok(upstream) => upstream,
        Err(error) => {
            log::warn!("[sandbox/network] ignoring upstream proxy env: {error:#}");
            None
        }
    }
}

#[cfg(not(target_os = "windows"))]
fn first_nonempty_env_value<'a>(
    env: &'a HashMap<String, String>,
    names: &[&str],
) -> Option<&'a str> {
    for name in names {
        if let Some(value) = env.get(*name)
            && !value.trim().is_empty()
        {
            return Some(value.as_str());
        }
    }
    None
}

/// Point the child's proxy env vars at the in-process proxy and strip any
/// inherited `NO_PROXY`.
///
/// Both upper- and lower-case forms are set because some clients (notably curl
/// on macOS) only honor the lowercase variant. `NO_PROXY` is blanked so all
/// egress goes through our proxy unconditionally: an inherited `NO_PROXY`
/// matching an allowlisted host would make the client attempt a direct
/// connection, which the sandbox blocks — surfacing as a confusing "connection
/// refused" instead of a clean policy decision.
#[cfg(not(target_os = "windows"))]
fn apply_proxy_env(env: &mut HashMap<String, String>, port: u16) {
    let url = format!("http://127.0.0.1:{port}");
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "HTTP_PROXY",
        "http_proxy",
        "ALL_PROXY",
        "all_proxy",
    ] {
        env.insert(key.to_string(), url.clone());
    }
    for key in ["NO_PROXY", "no_proxy"] {
        env.insert(key.to_string(), String::new());
    }
}

/// Drain the proxy's event channel on a background thread, logging each event.
/// v1 surfacing only; future integrations (UI, telemetry) can replace this.
/// The thread exits when the proxy is dropped and the channel closes.
#[cfg(not(target_os = "windows"))]
fn spawn_proxy_event_logger(events: futures::channel::mpsc::UnboundedReceiver<ProxyEvent>) {
    std::thread::spawn(move || {
        futures::executor::block_on(async move {
            use futures::StreamExt as _;
            let mut events = events;
            while let Some(event) = events.next().await {
                log_proxy_event(&event);
            }
        });
    });
}

#[cfg(not(target_os = "windows"))]
fn log_proxy_event(event: &ProxyEvent) {
    match event {
        ProxyEvent::Ready { .. } => {}
        ProxyEvent::RequestAttempt {
            host,
            port,
            method,
            outcome,
        } => {
            log::debug!(
                "[sandbox/network] {} {host}:{port} → {outcome:?}",
                method.as_str()
            );
        }
        ProxyEvent::RequestCompleted {
            host,
            port,
            method,
            bytes_to_remote,
            bytes_from_remote,
            duration_ms,
        } => {
            log::debug!(
                "[sandbox/network] completed {} {host}:{port} sent={bytes_to_remote} recv={bytes_from_remote} duration={duration_ms}ms",
                method.as_str(),
            );
        }
    }
}

#[cfg(target_os = "linux")]
fn map_linux_status(status: linux_bubblewrap::LauncherStatus) -> SandboxError {
    match status {
        linux_bubblewrap::LauncherStatus::BwrapNotFound => SandboxError::BwrapNotFound,
        linux_bubblewrap::LauncherStatus::SetuidRejected => SandboxError::BwrapSetuidRejected,
        linux_bubblewrap::LauncherStatus::SandboxProbeFailed(detail) => {
            SandboxError::SandboxProbeFailed(detail)
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn map_anyhow_error(error: anyhow::Error) -> SandboxError {
    #[cfg(target_os = "windows")]
    if let Some(error) = error.downcast_ref::<windows_wsl::WslSandboxUnavailable>() {
        return SandboxError::WslUnavailable(error.to_string());
    }

    SandboxError::Other(format!("{error:#}"))
}

#[cfg(all(test, not(target_os = "windows")))]
mod tests {
    use super::*;

    #[test]
    fn fs_merge_unrestricted_dominates_else_unions_paths() {
        let a = SandboxFsPolicy::Restricted {
            writable_paths: vec![PathBuf::from("/a"), PathBuf::from("/b")],
        };
        let b = SandboxFsPolicy::Restricted {
            writable_paths: vec![PathBuf::from("/b"), PathBuf::from("/c")],
        };
        assert_eq!(
            a.clone().merge(b),
            SandboxFsPolicy::Restricted {
                writable_paths: vec![
                    PathBuf::from("/a"),
                    PathBuf::from("/b"),
                    PathBuf::from("/c")
                ],
            }
        );
        assert_eq!(
            a.merge(SandboxFsPolicy::Unrestricted),
            SandboxFsPolicy::Unrestricted
        );
        assert_eq!(
            SandboxFsPolicy::Unrestricted.merge(SandboxFsPolicy::Restricted {
                writable_paths: vec![PathBuf::from("/a")],
            }),
            SandboxFsPolicy::Unrestricted
        );
    }

    #[test]
    fn net_merge_unrestricted_dominates_blocked_is_identity_else_unions() {
        let hosts = |list: &[&str]| SandboxNetPolicy::Restricted {
            allowed_domains: list.iter().map(|s| s.to_string()).collect(),
        };
        assert_eq!(
            hosts(&["a.com", "b.com"]).merge(hosts(&["b.com", "c.com"])),
            hosts(&["a.com", "b.com", "c.com"])
        );
        assert_eq!(
            SandboxNetPolicy::Blocked.merge(hosts(&["a.com"])),
            hosts(&["a.com"])
        );
        assert_eq!(
            hosts(&["a.com"]).merge(SandboxNetPolicy::Blocked),
            hosts(&["a.com"])
        );
        assert_eq!(
            SandboxNetPolicy::Blocked.merge(SandboxNetPolicy::Blocked),
            SandboxNetPolicy::Blocked
        );
        assert_eq!(
            hosts(&["a.com"]).merge(SandboxNetPolicy::Unrestricted),
            SandboxNetPolicy::Unrestricted
        );
    }

    fn policy_with_masks(masks: &[&str]) -> SandboxPolicy {
        SandboxPolicy {
            fs: SandboxFsPolicy::Restricted {
                writable_paths: vec![PathBuf::from("/a")],
            },
            network: SandboxNetPolicy::Blocked,
            git: GitSandboxPolicy::default(),
            read_only_masks: masks.iter().map(PathBuf::from).collect(),
        }
    }

    #[test]
    fn policy_merge_unions_read_only_masks() {
        let merged =
            policy_with_masks(&["/a/x", "/a/y"]).merge(policy_with_masks(&["/a/y", "/a/z"]));
        assert_eq!(
            merged.read_only_masks,
            vec![
                PathBuf::from("/a/x"),
                PathBuf::from("/a/y"),
                PathBuf::from("/a/z")
            ]
        );
        assert!(
            policy_with_masks(&[])
                .merge(policy_with_masks(&[]))
                .read_only_masks
                .is_empty()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wrap_refuses_missing_read_only_mask() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("present");
        std::fs::create_dir(&present).unwrap();
        let missing = dir.path().join("missing");
        let mut policy = policy_with_masks(&[]);
        policy.read_only_masks = vec![present.clone(), missing.clone()];

        let mut sandbox = Sandbox::new(policy).unwrap();
        let command = CommandAndArgs {
            program: "/bin/true".to_string(),
            ..CommandAndArgs::default()
        };
        let result = futures::executor::block_on(sandbox.wrap(&command));
        assert_eq!(result, Err(SandboxError::MaskMissing(missing.clone())));
        assert!(
            SandboxError::MaskMissing(missing)
                .to_string()
                .contains("does not exist")
        );
        assert_eq!(check_masks_exist(&[present]), Ok(()));
        assert_eq!(check_masks_exist(&[]), Ok(()));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wrap_refuses_symlink_read_only_mask() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut policy = policy_with_masks(&[]);
        policy.read_only_masks = vec![link.clone()];

        let mut sandbox = Sandbox::new(policy).unwrap();
        let command = CommandAndArgs {
            program: "/bin/true".to_string(),
            ..CommandAndArgs::default()
        };
        let result = futures::executor::block_on(sandbox.wrap(&command));
        assert_eq!(
            result,
            Err(SandboxError::MaskInvalid(link.clone(), "is a symlink"))
        );
        assert!(
            SandboxError::MaskInvalid(link, "is a symlink")
                .to_string()
                .contains("invalid")
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn wrap_refuses_relative_read_only_mask() {
        let mut policy = policy_with_masks(&[]);
        policy.read_only_masks = vec![PathBuf::from("plans")];

        let mut sandbox = Sandbox::new(policy).unwrap();
        let command = CommandAndArgs {
            program: "/bin/true".to_string(),
            ..CommandAndArgs::default()
        };
        let result = futures::executor::block_on(sandbox.wrap(&command));
        assert_eq!(
            result,
            Err(SandboxError::MaskInvalid(
                PathBuf::from("plans"),
                "not absolute"
            ))
        );
    }

    /// Names the socket [`hidden_socket_connect_probe`] connects to.
    #[cfg(target_os = "linux")]
    const CONNECT_PROBE_VAR: &str = "SANDBOX_HIDDEN_TEST_CONNECT_PATH";

    /// Does nothing in a normal run. The confined-connect test runs this test
    /// binary inside the sandbox with only this test selected and
    /// [`CONNECT_PROBE_VAR`] set, so it passes exactly when `connect()` does.
    #[cfg(target_os = "linux")]
    #[test]
    fn hidden_socket_connect_probe() {
        let Ok(path) = std::env::var(CONNECT_PROBE_VAR) else {
            return;
        };
        std::os::unix::net::UnixStream::connect(&path).expect("connect to the probe socket");
    }

    #[cfg(target_os = "linux")]
    fn confined_policy(network: SandboxNetPolicy) -> SandboxPolicy {
        SandboxPolicy {
            fs: SandboxFsPolicy::Restricted {
                writable_paths: Vec::new(),
            },
            network,
            git: GitSandboxPolicy::default(),
            read_only_masks: Vec::new(),
        }
    }

    #[cfg(target_os = "linux")]
    #[allow(
        clippy::disallowed_methods,
        reason = "the test runs the confined command to completion"
    )]
    #[test]
    fn a_confined_connect_to_a_hidden_socket_fails() {
        let policy = confined_policy(SandboxNetPolicy::Blocked);
        if let Err(error) = Sandbox::can_create(&policy, None) {
            eprintln!("skipping: no usable bwrap here ({error})");
            return;
        }
        let exe = std::env::current_exe().unwrap();
        // The sandbox mounts a fresh tmpfs on /tmp, so the socket must live
        // elsewhere to be reachable at all; the test binary's directory is.
        let base = exe.parent().unwrap();
        if base.starts_with("/tmp") {
            eprintln!("skipping: the test binary lives under /tmp");
            return;
        }
        let dir = tempfile::Builder::new()
            .prefix("hidden-sock-")
            .tempdir_in(base)
            .unwrap();
        let socket = dir.path().join("s.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&socket).unwrap();

        let connects = |hidden: &[PathBuf]| -> bool {
            let mut sandbox = Sandbox::new(policy.clone()).unwrap();
            let command = CommandAndArgs {
                program: exe.to_str().unwrap().to_string(),
                args: vec![
                    "tests::hidden_socket_connect_probe".to_string(),
                    "--exact".to_string(),
                    "--test-threads=1".to_string(),
                ],
                env: HashMap::from([(
                    CONNECT_PROBE_VAR.to_string(),
                    socket.to_str().unwrap().to_string(),
                )]),
                cwd: None,
            };
            let wrapped = sandbox.wrap_linux_hiding(&command, hidden).unwrap();
            std::process::Command::new(&wrapped.program)
                .args(&wrapped.args)
                .envs(&wrapped.env)
                .output()
                .unwrap()
                .status
                .success()
        };

        assert!(connects(&[]), "without hiding the socket is reachable");
        assert!(
            !connects(&[dir.path().to_path_buf()]),
            "a hidden directory hides the socket in it"
        );
        assert!(
            !connects(std::slice::from_ref(&socket)),
            "a hidden socket file is unreachable"
        );
    }

    /// Clears the process-wide hidden set when a test that changed it ends.
    #[cfg(target_os = "linux")]
    struct ClearHidden;

    #[cfg(target_os = "linux")]
    impl Drop for ClearHidden {
        fn drop(&mut self) {
            hidden::set(Vec::new());
        }
    }

    #[cfg(target_os = "linux")]
    #[allow(
        clippy::disallowed_methods,
        reason = "the test runs the confined command to completion"
    )]
    #[test]
    fn an_abstract_bus_is_refused_with_host_network_and_removed_without() {
        let _lock = hidden::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _clear = ClearHidden;
        let hosts = tempfile::tempdir().unwrap();
        hidden::set(vec![hosts.path().to_path_buf()]);
        let command = CommandAndArgs {
            program: "/bin/sh".to_string(),
            args: vec![
                "-c".to_string(),
                format!("test -z \"${{{}+set}}\"", hidden::SESSION_BUS_VAR),
            ],
            env: HashMap::from([(
                hidden::SESSION_BUS_VAR.to_string(),
                "unix:abstract=/tmp/dbus-test,guid=0".to_string(),
            )]),
            cwd: None,
        };

        let host_network = confined_policy(SandboxNetPolicy::Unrestricted);
        let refused =
            futures::executor::block_on(Sandbox::new(host_network.clone()).unwrap().wrap(&command));
        assert_eq!(
            refused.unwrap_err().to_string(),
            "the session bus is an abstract socket and cannot be hidden from a job with network access"
        );

        let own_network = confined_policy(SandboxNetPolicy::Blocked);
        if Sandbox::can_create(&own_network, None).is_ok() {
            let mut sandbox = Sandbox::new(own_network).unwrap();
            let wrapped = futures::executor::block_on(sandbox.wrap(&command)).unwrap();
            assert!(!wrapped.env.contains_key(hidden::SESSION_BUS_VAR));
            let separator = wrapped.args.iter().position(|arg| arg == "--").unwrap();
            assert!(
                wrapped.args[..separator]
                    .windows(2)
                    .any(|pair| pair[0] == "--unsetenv" && pair[1] == hidden::SESSION_BUS_VAR),
                "bwrap removes the variable: {:?}",
                wrapped.args
            );
            assert!(wrapped.args.iter().any(|arg| arg == "--unshare-net"));
            let output = std::process::Command::new(&wrapped.program)
                .args(&wrapped.args)
                .envs(&wrapped.env)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "the job starts without the variable: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        } else {
            eprintln!("skipping the launch half: no usable bwrap here");
        }

        // With nothing hidden the abstract address is not refused.
        hidden::set(Vec::new());
        let unhidden =
            futures::executor::block_on(Sandbox::new(host_network).unwrap().wrap(&command));
        if let Err(error) = unhidden {
            assert_ne!(
                error,
                SandboxError::UnsupportedPolicy(hidden::ABSTRACT_BUS_REFUSAL.to_string())
            );
        }
    }

    #[test]
    fn upstream_proxy_from_env_uses_precedence_and_no_proxy() {
        let mut env = HashMap::new();
        env.insert("HTTPS_PROXY".to_string(), " ".to_string());
        env.insert("https_proxy".to_string(), "http://lower:1111".to_string());
        env.insert("ALL_PROXY".to_string(), "http://all:2222".to_string());
        env.insert("HTTP_PROXY".to_string(), "http://http:3333".to_string());
        env.insert("NO_PROXY".to_string(), "".to_string());
        env.insert("no_proxy".to_string(), "internal.example".to_string());

        let upstream = upstream_proxy_from_env(&env).expect("should configure an upstream");
        assert_eq!(upstream.host, "lower");
        assert_eq!(upstream.port, 1111);
        assert!(upstream.bypasses("internal.example", 443));
        assert!(!upstream.bypasses("zed.dev", 443));
    }

    #[test]
    fn apply_proxy_env_points_vars_at_proxy_and_blanks_no_proxy() {
        let mut env = HashMap::new();
        env.insert("HTTPS_PROXY".to_string(), "http://corp:3128".to_string());
        env.insert("NO_PROXY".to_string(), "internal.example".to_string());
        env.insert("PATH".to_string(), "/usr/bin".to_string());

        apply_proxy_env(&mut env, 54321);

        for key in [
            "HTTPS_PROXY",
            "https_proxy",
            "HTTP_PROXY",
            "http_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            assert_eq!(
                env.get(key).map(String::as_str),
                Some("http://127.0.0.1:54321")
            );
        }
        for key in ["NO_PROXY", "no_proxy"] {
            assert_eq!(env.get(key).map(String::as_str), Some(""));
        }
        assert_eq!(env.get("PATH").map(String::as_str), Some("/usr/bin"));
    }
}

/// Canonicalize `path`, resolving symlinks, even when its final component
/// doesn't exist yet.
///
/// `std::fs::canonicalize` fails if any component is missing, which would leave
/// a not-yet-created path (e.g. a `.git` directory before `git init`) in a
/// non-canonical form. The sandbox layers canonicalize the writable parent
/// (the worktree root) but, with a plain `canonicalize`, fall back to the raw
/// path for a missing child; the two then disagree when a component is a
/// symlink (`/tmp` -> `/private/tmp` on macOS), and the protection rule for the
/// child misses the real path the command ends up writing. Canonicalizing the
/// existing parent and re-appending the final component keeps the child
/// consistent with its parent. If neither the path nor its parent can be
/// canonicalized, the path is returned unchanged.
//
// Only the macOS Seatbelt layer uses this (Linux skips not-yet-existing `.git`
// dirs rather than emitting a rule for them), so it's gated to macOS to avoid a
// dead-code warning elsewhere.
#[cfg(target_os = "macos")]
pub(crate) fn canonicalize_allowing_missing_leaf(path: &std::path::Path) -> std::path::PathBuf {
    if let Ok(canonical) = path.canonicalize() {
        return canonical;
    }
    if let (Some(parent), Some(file_name)) = (path.parent(), path.file_name())
        && let Ok(canonical_parent) = parent.canonicalize()
    {
        return canonical_parent.join(file_name);
    }
    path.to_path_buf()
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::canonicalize_allowing_missing_leaf;

    #[test]
    fn canonicalize_allowing_missing_leaf_resolves_existing_parent() {
        let dir = tempfile::tempdir().unwrap();
        let canonical_dir = dir.path().canonicalize().unwrap();

        // A fully existing path is canonicalized outright.
        assert_eq!(
            canonicalize_allowing_missing_leaf(dir.path()),
            canonical_dir
        );

        // A path whose leaf doesn't exist yet still resolves through its parent,
        // so it stays consistent with how the parent directory canonicalizes
        // (this is the `.git`-before-`git init` case).
        let missing = dir.path().join("not-created-yet");
        assert_eq!(
            canonicalize_allowing_missing_leaf(&missing),
            canonical_dir.join("not-created-yet"),
        );

        // A path whose parent also doesn't exist is returned unchanged.
        let deeper = missing.join(".git");
        assert_eq!(canonicalize_allowing_missing_leaf(&deeper), deeper);
    }
}
