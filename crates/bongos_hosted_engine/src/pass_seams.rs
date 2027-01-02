use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::Result;
use bongos_forge::{CallOptions, RepoRef};
use bongos_hosted::checkouts::{self, Repository};
use bongos_hosted::dispatch::{
    PassSeams, PassStore, PassWrite, Records, SeamInput, SeamReport, Stored,
};
use bongos_hosted::github_words::Loaded;
use bongos_hosted::health::{CedeWrite, HealthSeams, WriteError};
use bongos_hosted::requirements::repo_ref_of_url;
use bongos_hosted::triggers::HostedTriggers;
use bongos_hosted::watch::WatchSeams;
use bongos_hosted_model::plan::HostedPlan;
use bongos_lanes::github_host::{ItemGiveBack, PassWatchRules};
use bongos_pools::hosted_pass::{PassHolds, PassTriggers};
use bongos_project_repo_model::authority::{RecordKey, RecordKind, RetryPolicy};
use bongos_supervision_model::pass::Thresholds;
use bongos_supervision_model::watchers::Declaration;
use bongos_work_engine::pr_watch;

/// The shared state of the remote authority as the dispatcher pass uses it, and the refs of the
/// declared code repositories (for the fans step). Each call blocks the pass's own thread on the
/// store's task.
pub struct PassState {
    pub state: std::sync::Arc<dyn bongos_project_repo::SharedState>,
    /// The code repositories whose refs the pass may delete; `None` deletes none.
    pub code: Option<CodeRefs>,
}

/// The declared code repositories as the fans step reaches their refs: by `git ls-remote` and
/// `git push` through `SafeGit`, each with its token from this process's environment.
#[derive(Clone)]
pub struct CodeRefs {
    pub repositories: Vec<Repository>,
    pub state_dir: std::path::PathBuf,
    /// The headless binary, the credential helper git asks for each token.
    pub headless: std::path::PathBuf,
}

impl PassState {
    fn code_repository(&self, name: &str) -> Result<(&CodeRefs, &Repository), String> {
        let code = self
            .code
            .as_ref()
            .ok_or_else(|| "this pass reaches no code repository".to_string())?;
        let repository = code
            .repositories
            .iter()
            .find(|repository| repository.name == name)
            .ok_or_else(|| format!("the code repository {name} is not declared"))?;
        Ok((code, repository))
    }
}

impl bongos_hosted::fan_pass::FanRefs for PassState {
    fn list_refs(&self, repository: &str, prefix: &str) -> Result<Vec<String>, String> {
        let (code, repository) = self.code_repository(repository)?;
        smol::block_on(checkouts::list_remote_refs(
            &code.state_dir,
            &code.headless,
            repository,
            prefix,
        ))
        .map_err(|error| error.to_string())
    }

    fn delete_ref(&self, repository: &str, ref_name: &str) -> Result<(), String> {
        let (code, repository) = self.code_repository(repository)?;
        smol::block_on(checkouts::delete_remote_ref(
            &code.state_dir,
            &code.headless,
            repository,
            ref_name,
        ))
        .map_err(|error| error.to_string())
    }
}

impl PassStore for PassState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        let fresh = smol::block_on(self.state.read_fresh(keys)).map_err(|e| format!("{e:#}"))?;
        Ok(records_of(fresh))
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        let keys =
            smol::block_on(self.state.list(RecordKind::Hosted)).map_err(|e| format!("{e:#}"))?;
        Ok(keys
            .into_iter()
            .filter_map(|key| match key {
                RecordKey::Hosted(name) => Some(name),
                _ => None,
            })
            .collect())
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        let writes = keys
            .into_iter()
            .map(|(key, version)| bongos_project_repo::RecordWrite {
                key,
                expected: Some(version),
                body: None,
            })
            .collect();
        smol::block_on(self.state.swap(writes))
            .map(drop)
            .map_err(|error| error.to_string())
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        let writes = writes
            .into_iter()
            .map(|write| bongos_project_repo::RecordWrite {
                key: write.key,
                expected: write.expected,
                body: Some(write.body),
            })
            .collect();
        smol::block_on(self.state.swap(writes))
            .map(drop)
            .map_err(|error| error.to_string())
    }
}

/// The fan-out driver's store is the pass's: the same reads, swaps and deletes of `hosted/`
/// records, each blocking the worker's thread.
impl bongos_hosted::fan::FanStore for PassState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        PassStore::read_fresh(self, keys)
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        PassStore::swap(self, writes)
    }

    fn delete(&self, keys: Vec<(RecordKey, String)>) -> Result<(), String> {
        PassStore::delete(self, keys)
    }
}

pub fn records_of(fresh: bongos_project_repo::Fresh) -> Records {
    fresh
        .records
        .into_iter()
        .map(|(key, record)| {
            (
                key,
                Stored {
                    version: record.version,
                    body: record.body,
                },
            )
        })
        .collect()
}

fn write_error(error: bongos_project_repo::StateError) -> WriteError {
    match error {
        bongos_project_repo::StateError::Contention { .. } => WriteError::Lost(error.to_string()),
        error => WriteError::Remote(error.to_string()),
    }
}

/// The health step's seams over the remote authority: the shared state, its locks, and the code
/// remote of each task (read by git alone). Each call blocks the pass's own thread.
pub struct HostHealth {
    pub state: std::sync::Arc<dyn bongos_project_repo::SharedState>,
    pub locks: Option<std::sync::Arc<dyn bongos_project_repo::SharedLocks>>,
    /// Where each task's branch syncs, by task id.
    pub targets: BTreeMap<String, (bongos_work_engine::branch_sync::SyncTarget, String)>,
    pub project: String,
    /// The hosted setting `approvals.unattended`, which decides which stops only a person can answer.
    pub unattended_approvals: bool,
    /// The user setting `github_lanes.run_reporting`: a run at the job time limit is one stop,
    /// whichever step sees it first.
    pub run_reporting: bool,
    /// The sink the step's stops are filed through; `None` while self-healing is off or no sink
    /// can be made, and then no stop is filed.
    pub sink: Option<Box<dyn bongos_hosted_model::healing::StopSink + Send>>,
    /// How a release of a held record retries a lost swap, and the executor it waits on.
    pub retry: RetryPolicy,
    pub executor: gpui::BackgroundExecutor,
    /// The project's halt and alert triggers, fired for a halt whether or not self-healing is on.
    pub triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
    /// Gives back a queue item whose hosted run was lost; `None` when no give-back is set, and
    /// then no item is given back.
    pub item_give_back: Option<Box<dyn ItemGiveBack>>,
}

/// The items of a fix queue's record `body` that ended (`Done` or `Closed`), each named
/// `<queue>#<seq>` with the evidence records its stops name, less any that an item of the queue
/// that has not ended also names (that evidence is still in use, so it is never deleted).
pub fn ended_items_of(body: &str) -> Result<Vec<bongos_hosted::health::EndedItem>, String> {
    use bongos_pools_model::ItemState;
    let view = toml::from_str::<bongos_pools::QueueRecord>(body)
        .map_err(|error| error.message().to_string())?;
    let evidence_of = |item: &bongos_pools_model::Item| -> Vec<String> {
        item.healing
            .iter()
            .flat_map(|healing| &healing.stops)
            .filter_map(|stop| stop.evidence.clone())
            .collect()
    };
    let (ended, open): (Vec<_>, Vec<_>) = view
        .items
        .into_iter()
        .map(|entry| entry.item)
        .partition(|item| matches!(item.state, ItemState::Done | ItemState::Closed));
    let in_use: BTreeSet<String> = open.iter().flat_map(evidence_of).collect();
    Ok(ended
        .iter()
        .map(|item| bongos_hosted::health::EndedItem {
            name: bongos_pools_model::links::item_name(item),
            evidence: evidence_of(item)
                .into_iter()
                .filter(|path| !in_use.contains(path))
                .collect(),
        })
        .collect())
}

/// Every item of a fix queue's record `body`, as the needs of the alert sync read them: named
/// `<queue>#<seq>` as [`ended_items_of`] names them, with its state, repair depth (1 for a first
/// repair), whether only a person may take it, the tasks it holds, its last failure's reason
/// (else why it ended), the reason of the stop it was filed for (its `reason` field), how many
/// stops it gathered and, while it is claimed, when its claim began.
pub fn fix_items_of(body: &str) -> Result<Vec<bongos_hosted::alert_needs::FixItem>, String> {
    use bongos_hosted::alert_needs::FixItem;
    use bongos_pools_model::{ItemState, LinkKind};
    let view = toml::from_str::<bongos_pools::QueueRecord>(body)
        .map_err(|error| error.message().to_string())?;
    Ok(view
        .items
        .into_iter()
        .map(|entry| {
            let item = entry.item;
            let healing = item.healing.clone().unwrap_or_default();
            let claimed_at = item
                .claim
                .as_ref()
                .filter(|_| item.state == ItemState::Claimed)
                .and_then(|claim| chrono::DateTime::parse_from_rfc3339(&claim.since).ok())
                .and_then(|at| u64::try_from(at.timestamp()).ok());
            FixItem {
                claimed_at,
                name: bongos_pools_model::links::item_name(&item),
                state: item.state,
                depth: healing.depth.max(1),
                person: healing.person.is_some(),
                before_tasks: item
                    .before
                    .iter()
                    .filter(|link| link.kind == LinkKind::Task)
                    .map(|link| link.id.clone())
                    .collect(),
                reason: item
                    .failures
                    .last()
                    .map(|failure| failure.reason.clone())
                    .or_else(|| item.ended.as_ref().map(|ended| ended.why.clone()))
                    .unwrap_or_default(),
                stop_reason: item.fields.get("reason").cloned().unwrap_or_default(),
                stops: healing.count.max(healing.stops.len() as u32),
                run: item.fields.get("run").cloned(),
                run_name: item.fields.get("run_name").cloned(),
            }
        })
        .collect())
}

/// Reads `keys` from the remote itself, blocking the calling thread.
fn read_fresh_blocking(
    state: &dyn bongos_project_repo::SharedState,
    keys: &[RecordKey],
) -> Result<Records, String> {
    smol::block_on(state.read_fresh(keys))
        .map(records_of)
        .map_err(|error| format!("{error:#}"))
}

/// Writes `key` expecting it absent, blocking the calling thread; `Ok(false)` when it is there.
fn create_blocking(
    state: &dyn bongos_project_repo::SharedState,
    key: &RecordKey,
    body: &str,
) -> Result<bool, String> {
    match smol::block_on(state.swap(vec![bongos_project_repo::RecordWrite {
        key: key.clone(),
        expected: None,
        body: Some(body.to_string()),
    }])) {
        Ok(_) => Ok(true),
        Err(bongos_project_repo::StateError::Contention { .. }) => Ok(false),
        Err(error) => Err(error.to_string()),
    }
}

/// The watchers step's seams over the remote authority: the shared state, and the declarations
/// and thresholds read at the commit the pass reads.
pub struct HostWatch {
    pub state: Arc<dyn bongos_project_repo::SharedState>,
    pub project: String,
    pub rules: PassWatchRules,
    /// The project's halt and alert triggers, fired for a watcher's line whether or not
    /// self-healing is on.
    pub triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
}

impl WatchSeams for HostWatch {
    fn fire_stop_triggers(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.triggers.fire(facts)
    }

    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String> {
        read_fresh_blocking(&*self.state, keys)
    }

    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String> {
        create_blocking(&*self.state, key, body)
    }

    fn project(&self) -> String {
        self.project.clone()
    }

    fn declarations(&mut self) -> Result<Vec<Declaration>, String> {
        self.rules.declarations.clone()
    }

    fn thresholds(&self) -> Thresholds {
        self.rules.thresholds.clone()
    }
}

impl HealthSeams for HostHealth {
    fn fire_stop_triggers(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.triggers.fire(facts)
    }

    fn person_must_act(&self, facts: &bongos_hosted_model::healing::StopFacts) -> bool {
        facts.person_must_act(self.unattended_approvals).is_some()
    }

    fn reports_time_limits(&self) -> bool {
        self.run_reporting
    }

    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String> {
        read_fresh_blocking(&*self.state, keys)
    }

    fn cede(&mut self, writes: Vec<CedeWrite>) -> Result<(), WriteError> {
        let writes = writes
            .into_iter()
            .map(|write| bongos_project_repo::RecordWrite {
                key: write.key,
                expected: Some(write.expected),
                body: write.body,
            })
            .collect();
        smol::block_on(self.state.cede(writes))
            .map(drop)
            .map_err(write_error)
    }

    fn delete(&mut self, key: &RecordKey, version: &str) -> Result<(), WriteError> {
        smol::block_on(self.state.swap(vec![bongos_project_repo::RecordWrite {
            key: key.clone(),
            expected: Some(version.to_string()),
            body: None,
        }]))
        .map(drop)
        .map_err(write_error)
    }

    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String> {
        create_blocking(&*self.state, key, body)
    }

    fn rewrite(&mut self, key: &RecordKey, version: &str, body: &str) -> Result<(), WriteError> {
        smol::block_on(self.state.swap(vec![bongos_project_repo::RecordWrite {
            key: key.clone(),
            expected: Some(version.to_string()),
            body: Some(body.to_string()),
        }]))
        .map(drop)
        .map_err(write_error)
    }

    fn files_stops(&self) -> bool {
        self.sink.is_some()
    }

    fn file_stop(
        &mut self,
        facts: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<bongos_hosted_model::healing::Filed, String> {
        match self.sink.as_mut() {
            Some(sink) => sink.file(facts),
            None => Err("no stop sink".to_string()),
        }
    }

    fn ended_items(
        &mut self,
        _queue: &str,
        body: &str,
    ) -> Result<Vec<bongos_hosted::health::EndedItem>, String> {
        ended_items_of(body)
    }

    fn release_held(&mut self, task: &str, item: &str) -> Result<bool, String> {
        let waiter = bongos_lanes::hosted_support::ExecutorWaiter::new(self.executor.clone());
        smol::block_on(bongos_lanes::hosted_support::release_held(
            &*self.state,
            &bongos_lanes_model::TaskId::new(task.to_string()),
            item,
            self.retry,
            &waiter,
        ))
        .map_err(|error| error.to_string())
    }

    fn give_back_item(
        &mut self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
    ) -> Result<bool, WriteError> {
        match self.item_give_back.as_mut() {
            Some(give_back) => give_back.give_back(queue, seq, holder, run_id, why),
            None => Err(WriteError::Remote("no queue writer".to_string())),
        }
    }

    fn expired_locks(
        &mut self,
    ) -> Result<Vec<(String, bongos_project_repo_model::authority::LockRecord)>, String> {
        match &self.locks {
            Some(locks) => smol::block_on(locks.expired()).map_err(|error| error.to_string()),
            None => Ok(Vec::new()),
        }
    }

    fn listed_locks(
        &mut self,
    ) -> Result<Vec<(String, bongos_project_repo_model::authority::LockRecord)>, WriteError> {
        match &self.locks {
            Some(locks) => smol::block_on(locks.list()).map_err(write_error),
            None => Ok(Vec::new()),
        }
    }

    fn break_lock(
        &mut self,
        name: &str,
        seen: &bongos_project_repo_model::authority::LockRecord,
    ) -> Result<(), WriteError> {
        let Some(locks) = &self.locks else {
            return Err(WriteError::Remote("this authority has no locks".into()));
        };
        smol::block_on(locks.break_lock(name, seen)).map_err(write_error)
    }

    fn tree(&mut self, task: &str) -> Option<String> {
        let (target, branch) = self.targets.get(task)?;
        smol::block_on(bongos_work_engine::branch_sync::given_back_tree(
            target, task, branch,
        ))
        .inspect_err(|error| log::warn!("github dispatch: the given-back tree of {task}: {error}"))
        .ok()
        .flatten()
    }

    fn project(&self) -> String {
        self.project.clone()
    }
}

/// The merged pull requests step of the pass: the pull requests of the tasks' results, read from
/// the provider. What it found is written after the pass, through the work store.
pub struct HostMerged {
    /// Whether `github_lanes.enabled` is on.
    pub enabled: bool,
    pub watched: Vec<pr_watch::WatchedPr>,
    pub found: Arc<std::sync::Mutex<Vec<pr_watch::Verdict>>>,
}

impl HostMerged {
    fn read(&mut self, input: &SeamInput) -> SeamReport {
        let mut report = SeamReport::default();
        // `--report` changes nothing, and each pass is its own process: it is due every time.
        if input.report_only || !self.enabled || self.watched.is_empty() {
            return report;
        }
        let verdicts = pr_watch::poll(&self.watched, input.forge, input.call);
        for verdict in &verdicts {
            let state = match verdict.state {
                bongos_work_model::ResultState::Merged => "merged",
                _ => "closed",
            };
            report.notes.push(format!(
                "pull request of task {} is {state}: {}",
                verdict.task, verdict.url
            ));
        }
        self.found
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend(verdicts);
        report
    }
}

/// The seams of the dispatcher pass: the health step, the fans step, the watchers, the merged
/// pull requests and the triggers.
pub struct HostSeams {
    pub health: HostHealth,
    /// The fans step's records and code repository refs.
    pub fans: PassState,
    /// The watchers step, when the supervision crate gave its rules.
    pub watch: Option<HostWatch>,
    pub merged: HostMerged,
    /// The trigger step, when the pools crate gave one.
    pub triggers: Option<PassTriggers>,
    /// The dead-hold step, when the pools crate gave one.
    pub holds: Option<Box<dyn PassHolds>>,
    /// The job budget (`github_lanes.job_budget`): off, the dead-hold step never runs.
    pub budget: bool,
    /// The warm step's view of the code repositories; `None` when the plan has no warm profile.
    pub warm: Option<HostWarm>,
    /// The changed-file records the pass's plan found stale ([`HostedQueues::stale_changed`]).
    pub stale_changed: Arc<std::sync::Mutex<Vec<(String, String)>>>,
    /// What the waiting fixes wait on ([`HostedQueues::waits`]).
    pub fix_waits: Arc<std::sync::Mutex<Vec<String>>>,
}

/// The warm step's view of the code repositories in a dispatcher pass: the tip of a repository's
/// default branch by `git ls-remote` ([`checkouts::remote_head`]), and its key files' blob shas
/// through the provider's contents (a key folder through its tree), each with the repository's
/// own token, never the Actions credential.
pub struct HostWarm {
    pub profiles: Vec<bongos_hosted_model::plan::PlanWarm>,
    pub caches: Vec<bongos_hosted_model::plan::PlanCache>,
    pub code: CodeRefs,
    /// The GitHub repository of each code repository whose URL names one, by name.
    pub slugs: BTreeMap<String, RepoRef>,
    pub forge: Arc<dyn bongos_forge::Forge>,
    /// The value of a token variable, `None` when it is not set.
    pub token: Box<dyn Fn(&str) -> Option<String> + Send>,
}

impl HostWarm {
    /// The warm view of `plan`, with each token read from this process's environment; `None`
    /// when the plan has no warm profile.
    pub fn of(
        plan: &HostedPlan,
        code: CodeRefs,
        forge: Arc<dyn bongos_forge::Forge>,
    ) -> Option<Self> {
        (!plan.warm.is_empty()).then(|| Self {
            profiles: plan.warm.clone(),
            caches: plan.caches.clone(),
            slugs: plan
                .repositories
                .iter()
                .filter_map(|repository| {
                    let slug = bongos_hosted_model::cache_key::github_repo(&repository.url)?;
                    Some((repository.name.clone(), slug))
                })
                .collect(),
            code,
            forge,
            token: Box::new(|name: &str| std::env::var(name).ok()),
        })
    }

    fn repository(&self, name: &str) -> Result<&Repository, String> {
        self.code
            .repositories
            .iter()
            .find(|repository| repository.name == name)
            .ok_or_else(|| format!("the code repository {name} is not declared"))
    }

    /// Whether `path` is a key folder of a keyed cache of the plan.
    fn is_key_folder(&self, path: &str) -> bool {
        self.caches
            .iter()
            .filter_map(|cache| cache.keyed.as_ref())
            .any(|keyed| keyed.key_files_in.iter().any(|folder| folder == path))
    }
}

impl bongos_hosted::warm_pass::WarmSeam for HostWarm {
    fn profiles(&self) -> &[bongos_hosted_model::plan::PlanWarm] {
        &self.profiles
    }

    fn caches(&self) -> &[bongos_hosted_model::plan::PlanCache] {
        &self.caches
    }

    fn tip(&mut self, repository: &str) -> Result<String, String> {
        let found = self.repository(repository)?;
        smol::block_on(checkouts::remote_head(
            &self.code.state_dir,
            &self.code.headless,
            found,
        ))
        .map(|(_, commit)| commit)
        .map_err(|error| error.to_string())
    }

    fn blob_shas(
        &mut self,
        repository: &str,
        commit: &str,
        paths: &[String],
    ) -> Result<BTreeMap<String, String>, String> {
        let found = self.repository(repository)?;
        let token = (self.token)(&found.token_variable)
            .filter(|token| !token.is_empty())
            .ok_or_else(|| {
                format!(
                    "repository token `{}` of `{}` is not set",
                    found.token_variable, found.name
                )
            })?;
        let slug = self
            .slugs
            .get(&found.name)
            .cloned()
            .ok_or_else(|| format!("`{}` is not a GitHub repository", found.name))?;
        let call = CallOptions::with_token(bongos_forge::Token::new(token));
        let mut blobs = BTreeMap::new();
        // The tree of `commit`, read at most once a pass, the first time a path needs it.
        let mut tree: Option<Vec<bongos_forge::TreeBlob>> = None;
        let forge = self.forge.clone();
        let mut from_tree = |path: &str, blobs: &mut BTreeMap<String, String>| {
            if tree.is_none() {
                tree = Some(
                    forge
                        .tree(&call, &slug, commit)
                        .map_err(|error| format!("reading the tree of {slug}: {error}"))?,
                );
            }
            // The path's own blob, or every blob under it when it is a folder; none when absent.
            let inside = format!("{}/", path.trim_end_matches('/'));
            for blob in tree.iter().flatten() {
                if blob.path == path || blob.path.starts_with(&inside) {
                    blobs.insert(blob.path.clone(), blob.sha.clone());
                }
            }
            Ok::<(), String>(())
        };
        for path in paths {
            if self.is_key_folder(path) {
                from_tree(path, &mut blobs)?;
                continue;
            }
            // The contents read wants UTF-8 text: a binary file, or a folder named as a key
            // file, fails it and is looked up in the tree instead.
            match self.forge.file_view(&call, &slug, path, commit) {
                Ok(file) => {
                    blobs.insert(path.clone(), file.sha);
                }
                Err(bongos_forge::ForgeError::NotFound) => {}
                Err(_) => from_tree(path, &mut blobs)?,
            }
        }
        Ok(blobs)
    }
}

impl PassSeams for HostSeams {
    fn pause(&mut self, duration: std::time::Duration) {
        std::thread::sleep(duration);
    }

    fn health(&mut self, input: &SeamInput) -> SeamReport {
        let report = bongos_hosted::health::give_back(&mut self.health, input);
        health_step(
            report,
            self.holds.as_deref_mut(),
            self.budget,
            &self.fans,
            input,
        )
    }

    fn fans(&mut self, input: &SeamInput) -> SeamReport {
        bongos_hosted::fan_pass::clean_up(&self.fans, &self.fans, input)
    }

    fn watchers(&mut self, input: &SeamInput) -> SeamReport {
        watchers_step(self.watch.as_mut(), input)
    }

    fn merged(&mut self, input: &SeamInput) -> SeamReport {
        self.merged.read(input)
    }

    fn triggers(&mut self, input: &SeamInput) -> SeamReport {
        let Some(triggers) = &mut self.triggers else {
            return SeamReport::default();
        };
        HostedTriggers {
            sweep: &mut *triggers.sweep,
            effects: &*triggers.effects,
        }
        .triggers(input)
    }

    fn warm(&mut self) -> Option<&mut dyn bongos_hosted::warm_pass::WarmSeam> {
        self.warm
            .as_mut()
            .map(|warm| warm as &mut dyn bongos_hosted::warm_pass::WarmSeam)
    }

    fn fix_pass(&mut self) -> bongos_hosted::dispatch::FixPass {
        bongos_hosted::dispatch::FixPass {
            stale_changed: self
                .stale_changed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
            waits: self
                .fix_waits
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone(),
        }
    }
}

/// The health step's report `given` with the dead-hold step's, which runs after the give-backs
/// over `store`; with no dead-hold step (the pools crate not installed or off), or with the job
/// budget (`budget`, `github_lanes.job_budget`) off, `given` alone: the step reads and writes
/// nothing then.
pub fn health_step(
    mut given: SeamReport,
    holds: Option<&mut (dyn PassHolds + 'static)>,
    budget: bool,
    store: &dyn PassStore,
    input: &SeamInput,
) -> SeamReport {
    if let Some(holds) = holds.filter(|_| budget) {
        let released = holds.release(store, input);
        given.holds_released.extend(released.holds_released);
        given.notes.extend(released.notes);
    }
    given
}

/// The watchers step of a pass: the stall and overrun watchers over the hosted lanes' progress
/// ([`bongos_hosted::watch::watch`]); with no rules (supervision not installed or off) nothing.
pub fn watchers_step(watch: Option<&mut HostWatch>, input: &SeamInput) -> SeamReport {
    match watch {
        Some(watch) => bongos_hosted::watch::watch(watch, input),
        None => SeamReport::default(),
    }
}

/// The token of the dispatcher's provider calls: the actions token the workflow passes, else the
/// job's own token; with neither, `gh`'s own sign-in. The rule is [`bongos_hosted::tokens`]'s, read
/// over the process's environment.
pub fn ambient_actions_options() -> CallOptions {
    bongos_hosted::tokens::actions_options(&|name| std::env::var(name).ok())
}

/// The repository the workflows run in: the provider's own variable in a workflow run, else the
/// declared workflow host, else the project's `origin`.
pub fn workflow_repository(loaded: &Loaded) -> Option<RepoRef> {
    if let Some(slug) = std::env::var("GITHUB_REPOSITORY")
        .ok()
        .and_then(|slug| RepoRef::parse(&slug))
    {
        return Some(slug);
    }
    if let Some(host) = &loaded.hosted.workflow_host {
        let url = loaded
            .plan
            .repositories
            .iter()
            .find(|repository| &repository.name == host)
            .map(|repository| repository.url.clone());
        return url.as_deref().and_then(repo_ref_of_url);
    }
    loaded.options.project_repository.clone()
}
