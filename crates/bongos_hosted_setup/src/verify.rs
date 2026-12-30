//! What the headless set up knows of the verify without a window: which record answers for the
//! files the workflow host holds now, the line the plan prints for it, and the exit class of a
//! wait's ending.
//!
//! The nonce of a verify a child dispatched lives only in that child. A rerun therefore finds the
//! earlier verify by what the record says it verified: the `hosted/verify` record whose whole
//! content hash of every generated host file equals the hash of the file the host holds now. (The
//! record is one body that each verify job swaps over, so it is also the latest.) A record of
//! another nonce that matches the files is as good an answer as the earlier nonce's own: the
//! files are what is verified.

use bongos_forge::{CallOptions, Forge, ForgeError, RepoRef};
use bongos_hosted::dispatch::VerifyRecord;
use bongos_hosted::verify_wait::VerifyKind;
use bongos_hosted_model::generate::{FileTarget, GeneratedFile, content_hash};
use bongos_hosted_model::setup::ExitClass;

/// The generated host files as the host's default branch holds them now: `(path, text)`.
pub type HostFiles = Vec<(String, String)>;

/// Reads every generated host file from the host's default branch. `Ok(None)` when one is not
/// there (nothing is verified then); an error when the host cannot be read.
pub fn host_files_now(
    forge: &dyn Forge,
    call: &CallOptions,
    host: &RepoRef,
    files: &[GeneratedFile],
) -> Result<Option<HostFiles>, String> {
    let branch = forge
        .repo_view(call, host)
        .map_err(|error| format!("reading the default branch of {host}: {error}"))?
        .default_branch;
    let mut now = Vec::new();
    for file in files
        .iter()
        .filter(|file| file.target == FileTarget::WorkflowHost)
    {
        match forge.file_view(call, host, &file.path, &branch) {
            Ok(found) => now.push((file.path.clone(), found.text)),
            Err(ForgeError::NotFound) => return Ok(None),
            Err(error) => return Err(format!("reading {} of {host}: {error}", file.path)),
        }
    }
    Ok(Some(now))
}

/// The record in `body` when it verified exactly `current`: it holds the whole content hash of
/// every one of those files, equal to the hash of the file now. No files, or a body that is not
/// a record, match nothing.
pub fn record_for_files(body: &str, current: &[(String, String)]) -> Option<VerifyRecord> {
    if current.is_empty() {
        return None;
    }
    let record = toml::from_str::<VerifyRecord>(body).ok()?;
    current
        .iter()
        .all(|(path, text)| record.contents.get(path) == Some(&content_hash(text)))
        .then_some(record)
}

/// The line the plan prints: the last verify of the host's current files, or none yet.
pub fn last_verify_line(body: Option<&str>, current: &Result<Option<HostFiles>, String>) -> String {
    match current {
        Err(error) => format!("verify: unknown, {error}"),
        Ok(None) => "verify: none yet".to_string(),
        Ok(Some(current)) => match body.and_then(|body| record_for_files(body, current)) {
            Some(record) if record.passed => format!(
                "verify: passed (nonce {}), it verified the files on the host now",
                record.nonce
            ),
            Some(record) => format!(
                "verify: FAILED (nonce {}), it verified the files on the host now",
                record.nonce
            ),
            None => "verify: none yet".to_string(),
        },
    }
}

/// How a wait's ending exits: a verify that passed is done; one still to come (dispatched and
/// not answered, or not started because the files have not landed) waits; a verify that failed,
/// a dispatch that kept failing and a read of the host that kept failing are refusals.
pub fn exit_class(kind: VerifyKind) -> ExitClass {
    match kind {
        VerifyKind::Verified { passed: true } => ExitClass::Done,
        VerifyKind::Pending | VerifyKind::NotStarted => ExitClass::Pending,
        VerifyKind::Verified { passed: false }
        | VerifyKind::DispatchFailed
        | VerifyKind::Failed
        | VerifyKind::Refused => ExitClass::Refused,
    }
}
