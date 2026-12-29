//! What a hosted run does on the machine it runs on before its workflow starts. UI-free, so the
//! headless binary can carry it.
//!
//! - [`alert_needs`]: the needs of a pass that only a person can answer, for the person alerts.
//! - [`alert_sync`]: the sync of person alerts with the issues of the alert repository.
//! - [`cache_words`]: the keys of a profile's keyed caches, for `github cache-key`.
//! - [`cache_place`]: the folders of a keyed cache made ready for its restore, for `github cache-place`.
//! - [`checkouts`]: clones (or fetches) the code repositories a project declares, with a git
//!   credential helper that reads each repository's token from the environment, never from a
//!   file.
//! - [`dispatch`]: the dispatcher pass of `github dispatch`, which starts hosted lane jobs.
//! - [`documents_view`]: the fetch of the project documents a hosted job's runs read.
//! - [`evidence`]: the scrubbed evidence record of a hosted run's stop, and when it is written.
//! - [`fan`]: the driver of a fan-out spread over hosted jobs.
//! - [`fan_branch`]: the branch job of `github branch`, one branch of a spread fan-out.
//! - [`fan_pass`]: the dispatcher pass's branch jobs of spread fans, and their cleanup.
//! - [`finish`]: the give-back of a hosted job's work and claim, at its start, end and finish.
//! - [`github_words`]: the answers of the `github` command line word.
//! - [`health`]: the dispatcher pass's health step, which gives back the claims of dead jobs.
//! - [`job`]: the driver of `github job`, one hosted job run in the foreground.
//! - [`progress`]: the progress a hosted lane publishes for its live run, and the cancel record.
//! - [`requirements_api`]: the requirements the API can tell, with retries ([`retry`]).
//! - [`scrub`]: the scrub of printed lines (secret values, private repository names), built from
//!   a hosted plan and the environment it is given.
//! - [`set_up`]: the logic of `github: set up`, UI-free.
//! - [`setup_listing`]: the listing of what a setup writes, read from the repositories.
//! - [`tokens`]: the Actions credential of every Actions API call, read through one rule.
//! - [`triggers`]: the trigger sweep of the dispatcher pass and the trigger job.
//! - [`watch`]: the dispatcher pass's watchers over the hosted lanes' progress.
//! - [`cache_facts`]: the key and entry count of each keyed cache, for `profile verify`.
//! - [`verify_job`]: the verify job of `github verify-job` and the window's wait for its record.
//! - [`verify_wait`]: the wait after set up for the files to land and for the verify record.
//! - [`warm_job`]: the warm job of `github warm`, which clones the warm repository, writes the
//!   keys of its keyed caches and runs the profile's `[warm]` command.
//! - [`warm_pass`]: the dispatcher pass's warm step, which starts the warm job when a profile's
//!   keys have no entry or its timer is due.

pub mod alert_needs;
pub mod alert_sync;
pub mod cache_facts;
pub mod cache_place;
pub mod cache_words;
pub mod checkouts;
pub mod dispatch;
pub mod documents_view;
pub mod evidence;
pub mod fan;
pub mod fan_branch;
pub mod fan_pass;
pub mod finish;
pub mod generate_files;
pub mod github_words;
pub mod health;
pub mod job;
pub mod offline;
pub mod progress;
pub mod requirements;
pub mod requirements_api;
pub mod retry;
pub mod scrub;
pub mod set_up;
pub mod setup_listing;
pub mod tokens;
pub mod triggers;
pub mod verify_job;
pub mod verify_wait;
pub mod warm_job;
pub mod warm_pass;
pub mod watch;

#[cfg(test)]
mod alert_needs_tests;
#[cfg(test)]
mod alert_sync_tests;
#[cfg(test)]
mod cache_facts_tests;
#[cfg(test)]
mod cache_place_tests;
#[cfg(test)]
mod cache_toolchain_tests;
#[cfg(test)]
mod cache_words_tests;
#[cfg(test)]
mod checkouts_tests;
#[cfg(test)]
mod dispatch_tests;
#[cfg(test)]
mod documents_view_tests;
#[cfg(test)]
mod evidence_tests;
#[cfg(test)]
mod fan_branch_tests;
#[cfg(test)]
mod fan_pass_tests;
#[cfg(test)]
mod fan_tests;
#[cfg(test)]
mod finish_tests;
#[cfg(test)]
mod generate_files_tests;
#[cfg(test)]
mod github_words_tests;
#[cfg(test)]
mod health_tests;
#[cfg(test)]
mod job_tests;
#[cfg(test)]
mod offline_tests;
#[cfg(test)]
mod progress_tests;
#[cfg(test)]
mod redact_table_tests;
#[cfg(test)]
mod requirements_api_tests;
#[cfg(test)]
mod requirements_tests;
#[cfg(test)]
mod retry_tests;
#[cfg(test)]
mod scrub_tests;
#[cfg(test)]
mod set_up_tests;
#[cfg(test)]
mod setup_listing_tests;
#[cfg(test)]
mod tokens_tests;
#[cfg(test)]
mod triggers_tests;
#[cfg(test)]
mod verify_job_tests;
#[cfg(test)]
mod verify_wait_tests;
#[cfg(test)]
mod warm_job_tests;
#[cfg(test)]
mod warm_pass_tests;
#[cfg(test)]
mod watch_tests;
