use std::ffi::OsString;
use std::path::Path;

use super::command::refuse_job_written_repository;
use super::{Git, GitError, is_valid_branch_name};

impl Git {
    /// The configured remote of `repository` whose `remote.<name>.url` is `url`, read from the
    /// repository's own configuration only; `None` when no remote has that address.
    pub async fn remote_with_url(
        &self,
        repository: &Path,
        url: &str,
    ) -> Result<Option<String>, GitError> {
        let args = ["config", "--local", "--get-regexp", r"^remote\..*\.url$"];
        let listing = match self.run(repository, &args).await {
            Ok(listing) => listing,
            // `git config --get-regexp` exits 1 with nothing on stderr when nothing matches.
            Err(GitError::Failed { stderr, .. }) if stderr.is_empty() => return Ok(None),
            Err(error) => return Err(error),
        };
        Ok(listing.lines().find_map(|line| {
            let (key, value) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            (value == url).then(|| name.to_string())
        }))
    }

    /// Pushes `refspec` to `remote` (a URL or a remote name).
    pub async fn push(
        &self,
        directory: &Path,
        remote: &str,
        refspec: &str,
    ) -> Result<(), GitError> {
        self.run(directory, &["push", "-q", remote, refspec])
            .await?;
        Ok(())
    }

    /// Pushes the branch `branch` to the same branch of `remote` (a validated remote name or
    /// URL), never forcing but through `lease` (`<branch>:<expected commit>`), and gives up when
    /// `timeout` resolves. Options end before the remote, and the `ext` transport is refused.
    pub async fn push_branch(
        &self,
        directory: &Path,
        remote: &str,
        branch: &str,
        lease: Option<&str>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), GitError> {
        let mut args = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
            OsString::from("push"),
            OsString::from("-q"),
        ];
        if let Some(lease) = lease {
            args.push(OsString::from(format!("--force-with-lease={lease}")));
        }
        args.push(OsString::from("--"));
        args.push(OsString::from(remote));
        args.push(OsString::from(format!(
            "refs/heads/{branch}:refs/heads/{branch}"
        )));
        self.run_bounded(directory, args, timeout).await?;
        Ok(())
    }

    /// Runs a network git command (`args` after the protocol guard) until it ends or `timeout`
    /// resolves, and returns (succeeded, standard output, standard error) without treating a
    /// failing exit as an error, with a stable (C) locale for parsable messages. A timeout
    /// stops the child and is [`PushFailure::Unreachable`]. Unless the user chose an ssh
    /// command, ssh runs in batch mode, so it fails instead of prompting.
    async fn run_remote_capture(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(bool, String, String), PushFailure> {
        refuse_job_written_repository(directory, &self.job_roots)
            .map_err(|error| PushFailure::Other(error.to_string()))?;
        let ssh_chosen = std::env::var_os("GIT_SSH_COMMAND").is_some()
            || std::env::var_os("GIT_SSH").is_some()
            || self
                .run(directory, &["config", "--get", "core.sshCommand"])
                .await
                .is_ok_and(|command| !command.is_empty());
        let mut full = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
        ];
        full.extend(args);
        let mut command = self.command(directory, None, full);
        command.env("LC_ALL", "C");
        if !ssh_chosen {
            command.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
        }
        let timed_out = std::sync::atomic::AtomicBool::new(false);
        let output = command
            .output_until(async {
                timeout.await;
                timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
            })
            .await;
        let output = match output {
            Ok(output) => output,
            Err(_) if timed_out.load(std::sync::atomic::Ordering::SeqCst) => {
                return Err(PushFailure::Unreachable);
            }
            Err(error) => return Err(PushFailure::Other(format!("running git: {error}"))),
        };
        Ok((
            output.status.success(),
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
        ))
    }

    /// Runs a network git command (`args` after the protocol guard), bounded by `timeout`, and
    /// classifies a failure.
    async fn run_remote(
        &self,
        directory: &Path,
        args: Vec<OsString>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<String, PushFailure> {
        let (ok, stdout, stderr) = self.run_remote_capture(directory, args, timeout).await?;
        if ok {
            Ok(stdout)
        } else {
            Err(classify_push_failure(ok, &stdout, &stderr))
        }
    }

    /// Updates several refs of `remote` in one atomic push, each through its own lease: either
    /// every swap applies or none does. A swap whose `expected` is stale (or, with `None`, whose
    /// ref exists) fails the whole push as [`PushFailure::Stale`]. The new objects must exist
    /// in the repository at `directory`. Deleting a ref the remote no longer has is stale too.
    /// No swaps is no push. Every reference must lie under `refs/bongos/` and every object id
    /// be a full one; gives up as [`PushFailure::Unreachable`] when `timeout` resolves.
    pub async fn push_cas(
        &self,
        directory: &Path,
        remote: &str,
        swaps: &[RefSwap],
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), PushFailure> {
        if swaps.is_empty() {
            return Ok(());
        }
        for swap in swaps {
            validate_swap_reference(&swap.reference)?;
            for oid in [&swap.new, &swap.expected].into_iter().flatten() {
                if !is_full_object_id(oid) {
                    return Err(PushFailure::Other(format!(
                        "not a full object id for {}: {oid:?}",
                        swap.reference
                    )));
                }
            }
        }
        let mut args = vec![
            OsString::from("push"),
            OsString::from("--atomic"),
            OsString::from("--porcelain"),
        ];
        for swap in swaps {
            args.push(OsString::from(format!(
                "--force-with-lease={}:{}",
                swap.reference,
                swap.expected.as_deref().unwrap_or("")
            )));
        }
        args.push(OsString::from("--"));
        args.push(OsString::from(remote));
        for swap in swaps {
            args.push(OsString::from(format!(
                "{}:{}",
                swap.new.as_deref().unwrap_or(""),
                swap.reference
            )));
        }
        let (ok, stdout, stderr) = self.run_remote_capture(directory, args, timeout).await?;
        if ok {
            return Ok(());
        }
        // Git refuses to delete a ref the remote lacks before any lease is checked; when the
        // swap expected that ref to hold an object, its lease did not hold.
        let deleted_missing = swaps.iter().any(|swap| {
            swap.new.is_none()
                && swap.expected.is_some()
                && stderr.contains(&format!(
                    "unable to delete '{}': remote ref does not exist",
                    swap.reference
                ))
        });
        if deleted_missing {
            return Err(PushFailure::Stale);
        }
        Err(classify_push_failure(ok, &stdout, &stderr))
    }

    /// Fetches every `refs/bongos/*` of `remote` into `refs/bongos-remote/*` of the repository
    /// at `directory`, pruning copies the remote no longer has, and returns (reference under
    /// `refs/bongos/`, object id) for every copy now held. Gives up as
    /// [`PushFailure::Unreachable`] when `timeout` resolves.
    pub async fn fetch_bongos_refs(
        &self,
        directory: &Path,
        remote: &str,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<Vec<(String, String)>, PushFailure> {
        let args = ["fetch", "-q", "--no-tags", "--prune", "--", remote]
            .into_iter()
            .map(OsString::from)
            .chain([OsString::from("+refs/bongos/*:refs/bongos-remote/*")])
            .collect();
        self.run_remote(directory, args, timeout).await?;
        self.mirrored_bongos_refs(directory)
            .await
            .map_err(|error| PushFailure::Other(error.to_string()))
    }

    /// The copies of the remote's `refs/bongos/*` that the last [`Git::fetch_bongos_refs`] left
    /// in `refs/bongos-remote/*` of the repository at `directory`, as (reference under
    /// `refs/bongos/`, object id). Reads only the local repository.
    pub async fn mirrored_bongos_refs(
        &self,
        directory: &Path,
    ) -> Result<Vec<(String, String)>, GitError> {
        let listed = self
            .run(
                directory,
                &[
                    "for-each-ref",
                    "--format=%(objectname) %(refname)",
                    "refs/bongos-remote/",
                ],
            )
            .await?;
        Ok(parse_ref_lines(&listed, "refs/bongos-remote/"))
    }

    /// Lists the refs of `remote` matching `patterns` (such as `refs/bongos/*`) as (reference,
    /// object id); empty when none match. Gives up as [`PushFailure::Unreachable`] when
    /// `timeout` resolves.
    pub async fn list_remote_refs(
        &self,
        directory: &Path,
        remote: &str,
        patterns: &[&str],
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<Vec<(String, String)>, PushFailure> {
        let mut args = vec![OsString::from("ls-remote"), OsString::from("--")];
        args.push(OsString::from(remote));
        args.extend(patterns.iter().map(OsString::from));
        let stdout = self.run_remote(directory, args, timeout).await?;
        Ok(parse_ref_lines(&stdout, ""))
    }

    /// A dry run of a forced push of `HEAD` to `reference` (under `refs/bongos/`) on `remote`;
    /// the remote is not changed. It catches what shows when connecting: an unreachable
    /// remote and an authentication or access refusal. Hooks and the remote's file system do
    /// not run in a dry run, so their denials surface only on a real push. Gives up as
    /// [`PushFailure::Unreachable`] when `timeout` resolves.
    pub async fn probe_write(
        &self,
        directory: &Path,
        remote: &str,
        reference: &str,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), PushFailure> {
        validate_swap_reference(reference)?;
        let args = [
            "push",
            "--dry-run",
            "--porcelain",
            "--",
            remote,
            &format!("+HEAD:{reference}"),
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        self.run_remote(directory, args, timeout).await.map(|_| ())
    }

    /// Fetches `refspecs` from `remote` (a validated remote name or URL) into the repository at
    /// `directory`, and gives up when `timeout` resolves. Options end before the remote, tags
    /// are not fetched, and the `ext` transport is refused.
    pub async fn fetch_refspecs(
        &self,
        directory: &Path,
        remote: &str,
        refspecs: &[String],
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), GitError> {
        let mut args = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
            OsString::from("fetch"),
            OsString::from("-q"),
            OsString::from("--no-tags"),
            OsString::from("--"),
            OsString::from(remote),
        ];
        args.extend(refspecs.iter().map(OsString::from));
        self.run_bounded(directory, args, timeout).await?;
        Ok(())
    }

    /// Moves the branch `branch` of `remote` (a validated remote name or URL) to `new` through a
    /// lease: only while it still is `expected` (`None`: while the remote has no such branch).
    /// A lease that no longer holds is [`PushFailure::Stale`]; gives up as
    /// [`PushFailure::Unreachable`] when `timeout` resolves. `new` must be a full object id that
    /// exists in the repository at `directory`.
    pub async fn push_branch_cas(
        &self,
        directory: &Path,
        remote: &str,
        branch: &str,
        new: &str,
        expected: Option<&str>,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), PushFailure> {
        let reference = format!("refs/heads/{branch}");
        if !is_valid_branch_name(branch) {
            return Err(PushFailure::Other(format!("not a branch name: {branch:?}")));
        }
        for oid in std::iter::once(new).chain(expected) {
            if !is_full_object_id(oid) {
                return Err(PushFailure::Other(format!(
                    "not a full object id for {reference}: {oid:?}"
                )));
            }
        }
        let args = vec![
            OsString::from("push"),
            OsString::from("--porcelain"),
            OsString::from(format!(
                "--force-with-lease={reference}:{}",
                expected.unwrap_or("")
            )),
            OsString::from("--"),
            OsString::from(remote),
            OsString::from(format!("{new}:{reference}")),
        ];
        self.run_remote(directory, args, timeout).await.map(|_| ())
    }

    /// Clones `remote` (a validated remote name or URL) into `destination`, which must not
    /// exist, checking out `branch`; gives up when `timeout` resolves. Options end before the
    /// remote, and the `ext` transport is refused.
    pub async fn clone_repo(
        &self,
        remote: &str,
        destination: &Path,
        branch: &str,
        timeout: impl std::future::Future<Output = ()>,
    ) -> Result<(), GitError> {
        let parent = destination.parent().unwrap_or(destination);
        let args = vec![
            OsString::from("-c"),
            OsString::from("protocol.ext.allow=never"),
            OsString::from("clone"),
            OsString::from("-q"),
            OsString::from("--no-tags"),
            OsString::from("--branch"),
            OsString::from(branch),
            OsString::from("--"),
            OsString::from(remote),
            destination.as_os_str().to_os_string(),
        ];
        self.run_bounded(parent, args, timeout).await?;
        Ok(())
    }
}

/// One compare-and-swap of a remote ref, for [`Git::push_cas`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefSwap {
    /// The full ref name on the remote, such as `refs/bongos/state`.
    pub reference: String,
    /// The object id the ref takes; `None` deletes the ref.
    pub new: Option<String>,
    /// The object id the ref must hold now; `None` means the ref must be absent.
    pub expected: Option<String>,
}

/// Why a remote operation failed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PushFailure {
    /// A lease no longer holds: the remote ref is not what the caller expected.
    #[error("the remote changed since it was last read")]
    Stale,
    /// The remote could not be reached.
    #[error("the remote could not be reached")]
    Unreachable,
    /// The remote refused the credentials or the permission.
    #[error("the remote denied access")]
    Denied,
    /// Anything else, with git's text.
    #[error("{0}")]
    Other(String),
}

/// Refuses a remote reference outside `refs/bongos/` or one git could read as an option, a
/// refspec or a range.
fn validate_swap_reference(reference: &str) -> Result<(), PushFailure> {
    let valid = reference.starts_with("refs/bongos/")
        && reference.len() > "refs/bongos/".len()
        && !reference.contains(':')
        && !reference.contains("..")
        && !reference.chars().any(char::is_whitespace);
    if valid {
        Ok(())
    } else {
        Err(PushFailure::Other(format!(
            "not a reference under refs/bongos/: {reference:?}"
        )))
    }
}

/// Whether `oid` is a full lowercase object id (SHA-1 or SHA-256), which git never resolves
/// as a name.
fn is_full_object_id(oid: &str) -> bool {
    (oid.len() == 40 || oid.len() == 64)
        && oid
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// Splits `<oid><white space><reference>` lines into (reference without `strip`, oid).
fn parse_ref_lines(text: &str, strip: &str) -> Vec<(String, String)> {
    text.lines()
        .filter_map(|line| {
            let (oid, reference) = line.split_once(['\t', ' '])?;
            let reference = reference.trim();
            Some((
                reference
                    .strip_prefix(strip)
                    .unwrap_or(reference)
                    .to_string(),
                oid.to_string(),
            ))
        })
        .collect()
}

/// Classifies a failed git network command from its exit state, standard output (the
/// `--porcelain` lines of a push) and standard error. A lease failure is told by the
/// rejected status text of a porcelain line, or by git's report that it could not lock a ref
/// (`cannot lock ref`, `packed-refs`): another writer moved the ref under the lease, or held
/// its lock (or the packed refs' lock) at that moment, so the write was lost to it and a fresh
/// read and a retry settle it; never by loose words elsewhere. A lock the file system refuses
/// (permission denied) is a denial, which a retry would not clear.
pub fn classify_push_failure(exit_ok: bool, stdout: &str, stderr: &str) -> PushFailure {
    let stale = stdout.lines().chain(stderr.lines()).any(|line| {
        let rejected = line.contains("[rejected]") || line.contains("[remote rejected]");
        let lease_rejection = rejected
            && (line.contains("(stale info)")
                || line.contains("(fetch first)")
                || line.contains("(already exists)"));
        let lower = line.to_lowercase();
        // A lock another writer holds (its lock file exists) or a ref that moved under us is a
        // lost swap; a name clash or an unresolvable reference is permanent.
        let lock_lost = (lower.contains("cannot lock ref") || lower.contains("packed-refs"))
            && (lower.contains("file exists")
                || (lower.contains("is at ") && lower.contains("but expected")))
            && !lower.contains("permission denied");
        lease_rejection || lock_lost
    });
    if stale {
        return PushFailure::Stale;
    }
    let text = format!("{stderr}\n{stdout}").to_lowercase();
    let any = |needles: &[&str]| needles.iter().any(|needle| text.contains(needle));
    if any(&[
        "authentication failed",
        "permission denied",
        "access denied",
        "not authorized",
        "unauthorized",
        "requested url returned error: 403",
        "requested url returned error: 401",
        "protected branch hook declined",
        "insufficient permission",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
    ]) {
        return PushFailure::Denied;
    }
    if any(&[
        "does not appear to be a git repository",
        "could not resolve host",
        "connection refused",
        "connection timed out",
        "operation timed out",
        "connection reset",
        "network is unreachable",
        "no route to host",
        "could not read from remote repository",
        "ssh: connect to host",
        "unable to access",
        "repository not found",
    ]) {
        return PushFailure::Unreachable;
    }
    let shown = stderr.trim();
    let shown = if shown.is_empty() {
        stdout.trim()
    } else {
        shown
    };
    let _ = exit_ok;
    PushFailure::Other(shown.to_string())
}
