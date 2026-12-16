//! Profiles read at a commit, never from a working copy: each commit's `profiles/` and lane table
//! read once from the repository's objects, parsed once and kept per commit, so lanes pinned to
//! different commits each read their own commit's values.
//!
//! [`ProfileRepos`] is what the repository side answers (the verified commit, a lane job's pinned
//! commit, the dispatcher's lane-table commit, and the files of a commit); [`OpenRepos`] answers
//! it from the project repositories open in this process, tests from a fake.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use bongos_lanes::{
    DISPATCHER_KEY, DispatcherRecord, LANES_NAMESPACE, LanesHost as _, ProjectLanesHost,
};
use bongos_lanes_model::LaneId;
use bongos_project_profile_model::confirmation::Files;
use bongos_project_profile_model::{Profile, parse_profile};
use bongos_project_repo::{ProjectRepo, RepoEvent, StateWriter};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_work_engine::project_repos::OpenProjectRepos;
use futures::FutureExt as _;
use futures::channel::mpsc;
use futures::future::{BoxFuture, Shared};
use gpui::{App, AppContext as _, Task};

use crate::definition_files::{DefinitionFiles, LANE_TABLE};
use crate::profiles::{MasterProfile, MasterProfiles};
use crate::store::is_slug;

/// How many commits are kept parsed for one project; the least recently used goes first, never
/// master's, the counts' or one a lane's job is pinned to.
pub const KEPT_COMMITS: usize = 32;

/// What the repository side of a project answers.
pub trait ProfileRepos: Send + Sync + 'static {
    /// Master's verified commit, `None` when the project is not open or has none yet.
    fn verified_commit(&self, project: &str) -> Option<String>;

    /// The definition commit the job `lane` holds is pinned to: `Ok(None)` when the lane holds
    /// no job (or a job recorded before jobs were pinned), an error when the lanes' state
    /// cannot be read.
    fn job_commit(&self, project: &str, lane: &LaneId) -> Result<Option<String>>;

    /// The lane-table commit the project's dispatcher adopted, while its run has not ended.
    fn table_commit(&self, project: &str) -> Option<String>;

    /// The lane-table commit the project's dispatcher record names, whether or not its run
    /// ended: the commit a dispatcher started from that record adopts.
    fn recorded_table_commit(&self, project: &str) -> Option<String> {
        self.table_commit(project)
    }

    /// The definition files of `commit`, read from the repository's objects.
    fn read(&self, project: &str, commit: &str) -> BoxFuture<'static, Result<DefinitionFiles>>;

    /// The project repository's events from now on; `None` when it is not open.
    fn repo_events(&self, project: &str) -> Option<mpsc::UnboundedReceiver<RepoEvent>>;

    /// The project's state writer while this process holds it; `None` otherwise.
    fn writer(&self, project: &str) -> Option<Arc<StateWriter>>;

    /// Whether the process a dispatcher record of `project` names as its host is alive.
    fn host_live(&self, project: &str, host: &str) -> bool;

    /// The value of `key` in the project's `project-profile` state, read through the writer
    /// when this process holds it; `None` when there is none or it cannot be read.
    fn state_value(&self, project: &str, key: &str) -> Option<toml::Value> {
        self.writer(project)?
            .read(|read| read.kv(crate::exporter::KV_NAMESPACE).get(key))
            .ok()
            .flatten()
    }
}

/// The profiles and the declared lane kinds of one commit.
#[derive(Debug, Default)]
pub struct CommitProfiles {
    /// The lane kinds `lanes/lanes.toml` declares; `None` when it is missing or does not parse.
    pub kinds: Option<BTreeSet<String>>,
    /// Every profile that parses, by slug. One that does not parse is left out: at this commit
    /// it answers as no profile.
    pub profiles: HashMap<String, Arc<Profile>>,
    /// The bytes of every file of each profile's folder, by slug: what a confirmation copies
    /// and what is compared with the confirmed copy.
    pub folders: HashMap<String, Arc<Files>>,
    /// The entries of each profile's folder left out of `folders` (links, files over the size
    /// limit), as (path inside the folder, why), by slug.
    pub left_out: HashMap<String, Vec<(String, String)>>,
}

impl CommitProfiles {
    pub fn from_files(files: &DefinitionFiles) -> Self {
        let kinds = files
            .text(LANE_TABLE)
            .and_then(|text| bongos_lanes_model::parse(text).ok())
            .map(|table| table.kinds.into_iter().map(|kind| kind.name).collect());
        let profiles = files
            .profiles()
            .into_iter()
            .filter(|(slug, _, _)| is_slug(slug))
            .filter_map(|(slug, path, text)| match parse_profile(&path, &text) {
                Ok(profile) => Some((slug, Arc::new(profile))),
                Err(problem) => {
                    log::warn!("project profile: {problem}; it answers as no profile");
                    None
                }
            })
            .collect::<HashMap<_, _>>();
        let folders = profiles
            .keys()
            .map(|slug| (slug.clone(), Arc::new(files.profile_folder(slug))))
            .collect();
        let left_out = profiles
            .keys()
            .map(|slug| (slug.clone(), files.left_out(slug)))
            .filter(|(_, left_out)| !left_out.is_empty())
            .collect();
        Self {
            kinds,
            profiles,
            folders,
            left_out,
        }
    }
}

/// Where a commit's profiles stand in the cache.
#[derive(Clone, Debug)]
pub enum At {
    Read(Arc<CommitProfiles>),
    /// Being read now.
    Reading,
    /// The last read failed; the next one tries again.
    Failed,
    /// Never asked for.
    Unknown,
}

type Reading = Shared<Task<Option<Arc<CommitProfiles>>>>;

enum Slot {
    /// The read in progress, which every caller asking meanwhile awaits.
    Reading(Reading),
    Failed,
    Read {
        at: Arc<CommitProfiles>,
        used: u64,
    },
}

#[derive(Default)]
struct Cache {
    slots: HashMap<(String, String), Slot>,
    tick: u64,
    /// The commit master's profile was last answered from, by project.
    master: HashMap<String, String>,
    /// The commit lane counts were last answered from, by project.
    counts: HashMap<String, String>,
    /// The commit each lane's job was last verified at, by project: the commits running jobs
    /// are pinned to, which eviction keeps.
    lanes: HashMap<String, HashMap<LaneId, String>>,
}

/// The commits read so far, by project.
pub struct ProfileCommits {
    repos: Arc<dyn ProfileRepos>,
    cache: Mutex<Cache>,
}

impl ProfileCommits {
    pub fn new(repos: Arc<dyn ProfileRepos>) -> Arc<Self> {
        Arc::new(Self {
            repos,
            cache: Mutex::new(Cache::default()),
        })
    }

    pub fn repos(&self) -> &Arc<dyn ProfileRepos> {
        &self.repos
    }

    fn cache(&self) -> std::sync::MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(|error| error.into_inner())
    }

    /// Where `commit` of `project` stands; a read one counts as used now.
    pub fn at(&self, project: &str, commit: &str) -> At {
        let mut cache = self.cache();
        cache.tick += 1;
        let tick = cache.tick;
        match cache
            .slots
            .get_mut(&(project.to_string(), commit.to_string()))
        {
            Some(Slot::Read { at, used }) => {
                *used = tick;
                At::Read(at.clone())
            }
            Some(Slot::Reading(_)) => At::Reading,
            Some(Slot::Failed) => At::Failed,
            None => At::Unknown,
        }
    }

    /// Reads `commit` of `project` unless it is read already. Resolves with its profiles, or
    /// `None` when the read failed: a failure is logged, kept only until the next read, and
    /// never replaces a commit read before.
    pub fn load(
        self: &Arc<Self>,
        project: &str,
        commit: &str,
        cx: &App,
    ) -> Task<Option<Arc<CommitProfiles>>> {
        let key = (project.to_string(), commit.to_string());
        let mut cache = self.cache();
        match cache.slots.get(&key) {
            Some(Slot::Read { at, .. }) => return Task::ready(Some(at.clone())),
            Some(Slot::Reading(reading)) => return cx.background_spawn(reading.clone()),
            Some(Slot::Failed) | None => {}
        }
        let read = self.repos.read(project, commit);
        let this = self.clone();
        let slot = key.clone();
        let reading = cx
            .background_spawn(async move {
                let result = read.await;
                this.finish(slot, result)
            })
            .shared();
        cache.slots.insert(key, Slot::Reading(reading.clone()));
        drop(cache);
        cx.background_spawn(reading)
    }

    /// Keeps the outcome of the read of `key`.
    fn finish(
        &self,
        key: (String, String),
        result: Result<DefinitionFiles>,
    ) -> Option<Arc<CommitProfiles>> {
        match result {
            Ok(files) => {
                let at = Arc::new(CommitProfiles::from_files(&files));
                let mut cache = self.cache();
                cache.tick += 1;
                let used = cache.tick;
                cache.slots.insert(
                    key.clone(),
                    Slot::Read {
                        at: at.clone(),
                        used,
                    },
                );
                evict(&mut cache, &key.0);
                Some(at)
            }
            Err(error) => {
                log::warn!(
                    "project profile: reading commit {} of {}: {error:#}",
                    key.1,
                    key.0
                );
                let mut cache = self.cache();
                if let Some(Slot::Read { at, .. }) = cache.slots.get(&key) {
                    return Some(at.clone());
                }
                cache.slots.insert(key, Slot::Failed);
                None
            }
        }
    }

    /// Records that master's profile of `project` was answered from `commit`.
    pub fn note_master(&self, project: &str, commit: &str) {
        self.cache()
            .master
            .insert(project.to_string(), commit.to_string());
    }

    /// Records that `project`'s lane counts were answered from `commit`.
    pub fn note_counts(&self, project: &str, commit: &str) {
        self.cache()
            .counts
            .insert(project.to_string(), commit.to_string());
    }

    /// Records that the job of `lane` in `project` is pinned to `commit`, replacing the commit
    /// the lane's previous job was pinned to; eviction keeps it.
    pub fn note_lane(&self, project: &str, lane: &LaneId, commit: &str) {
        self.cache()
            .lanes
            .entry(project.to_string())
            .or_default()
            .insert(lane.clone(), commit.to_string());
    }

    /// The commit master was last answered from, while it is still read.
    pub fn last_master(&self, project: &str) -> Option<(String, Arc<CommitProfiles>)> {
        let commit = self.cache().master.get(project).cloned()?;
        match self.at(project, &commit) {
            At::Read(at) => Some((commit, at)),
            _ => None,
        }
    }

    /// The commit counts were last answered from, while it is still read.
    pub fn last_counts(&self, project: &str) -> Option<(String, Arc<CommitProfiles>)> {
        let commit = self.cache().counts.get(project).cloned()?;
        match self.at(project, &commit) {
            At::Read(at) => Some((commit, at)),
            _ => None,
        }
    }
}

/// Drops `project`'s least recently used commits beyond [`KEPT_COMMITS`], failed ones first,
/// never the last master or counts commit nor one a lane's job is pinned to.
fn evict(cache: &mut Cache, project: &str) {
    let keep: BTreeSet<&String> = [cache.master.get(project), cache.counts.get(project)]
        .into_iter()
        .flatten()
        .chain(
            cache
                .lanes
                .get(project)
                .into_iter()
                .flat_map(|lanes| lanes.values()),
        )
        .collect();
    let mut candidates: Vec<(u64, String)> = cache
        .slots
        .iter()
        .filter(|((owner, commit), _)| owner == project && !keep.contains(commit))
        .filter_map(|((_, commit), slot)| match slot {
            Slot::Read { used, .. } => Some((*used, commit.clone())),
            Slot::Failed => Some((0, commit.clone())),
            Slot::Reading(_) => None,
        })
        .collect();
    let held = cache
        .slots
        .keys()
        .filter(|(owner, _)| owner == project)
        .count();
    if held <= KEPT_COMMITS {
        return;
    }
    candidates.sort();
    for (_, commit) in candidates.into_iter().take(held - KEPT_COMMITS) {
        cache.slots.remove(&(project.to_string(), commit));
    }
}

/// Master's profiles as read at the project's verified commit. While a new verified commit is
/// still being read, the commit read before answers; when its read failed, there is no profile.
pub struct RepoMaster {
    commits: Arc<ProfileCommits>,
}

impl RepoMaster {
    pub fn new(commits: Arc<ProfileCommits>) -> Self {
        Self { commits }
    }
}

impl MasterProfiles for RepoMaster {
    fn profile(&self, project: &str, slug: &str) -> Option<MasterProfile> {
        let verified = self.commits.repos().verified_commit(project)?;
        let (commit, at) = match self.commits.at(project, &verified) {
            At::Read(at) => {
                self.commits.note_master(project, &verified);
                (verified, at)
            }
            At::Reading | At::Unknown => self.commits.last_master(project)?,
            At::Failed => return None,
        };
        let profile = at.profiles.get(slug)?;
        Some(MasterProfile {
            name: profile.name.clone(),
            commit,
        })
    }
}

/// The repository side from the project repositories open in this process.
pub struct OpenRepos {
    repos: Option<OpenProjectRepos>,
    /// The one repository a read answers for, opened for reading only.
    fixed: Option<ProjectRepo>,
}

impl OpenRepos {
    pub fn new(repos: OpenProjectRepos) -> Self {
        Self {
            repos: Some(repos),
            fixed: None,
        }
    }

    /// Answers for `repo` alone, a repository opened for reading only (the command line).
    pub fn fixed(repo: ProjectRepo) -> Self {
        Self {
            repos: None,
            fixed: Some(repo),
        }
    }

    fn repo(&self, project: &str) -> Option<ProjectRepo> {
        if let Some(fixed) = &self.fixed {
            return (fixed.location().id == project).then(|| fixed.clone());
        }
        self.repos
            .as_ref()?
            .list()
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
    }

    /// The project's dispatcher record, `None` when there is none or it cannot be read.
    fn dispatcher_record(&self, project: &str) -> Option<DispatcherRecord> {
        let repo = self.repo(project)?;
        let record = repo.state()?.read(|read| {
            read.kv(LANES_NAMESPACE)
                .get(DISPATCHER_KEY)?
                .map(|value| value.try_into::<DispatcherRecord>())
                .transpose()
                .context("reading the dispatcher record")
        });
        record.unwrap_or_else(|error| {
            log::warn!("project profile: {error:#}");
            None
        })
    }
}

impl ProfileRepos for OpenRepos {
    fn verified_commit(&self, project: &str) -> Option<String> {
        match self.repo(project)?.verified_commit() {
            Ok(commit) => commit.map(|commit| commit.0),
            Err(error) => {
                log::warn!("project profile: reading the verified commit of {project}: {error:#}");
                None
            }
        }
    }

    fn job_commit(&self, project: &str, lane: &LaneId) -> Result<Option<String>> {
        let repo = self
            .repo(project)
            .with_context(|| format!("project {project} is not open"))?;
        let state = repo
            .state()
            .with_context(|| format!("the state of project {project} is not open"))?;
        let lanes = state.read(bongos_lanes::read_state)?;
        Ok(lanes
            .lanes
            .get(lane)
            .and_then(|record| record.job.as_ref())
            .and_then(|job| job.definition_commit.clone()))
    }

    fn table_commit(&self, project: &str) -> Option<String> {
        self.dispatcher_record(project)
            .filter(|record| record.ended.is_none())?
            .table_commit
    }

    fn recorded_table_commit(&self, project: &str) -> Option<String> {
        self.dispatcher_record(project)?.table_commit
    }

    fn read(&self, project: &str, commit: &str) -> BoxFuture<'static, Result<DefinitionFiles>> {
        let repo = self.repo(project);
        let project = project.to_string();
        let commit = commit.to_string();
        Box::pin(async move {
            let repo = repo.with_context(|| format!("project {project} is not open"))?;
            // A read-only copy of the commit's tree written from the objects, removed when
            // the guard drops; the checkout is never read.
            let pin = repo.materialize(&commit).await?;
            Ok(DefinitionFiles::load(&pin.path().join(DEFINITIONS_DIR)))
        })
    }

    fn repo_events(&self, project: &str) -> Option<mpsc::UnboundedReceiver<RepoEvent>> {
        Some(self.repo(project)?.repo_events())
    }

    fn writer(&self, project: &str) -> Option<Arc<StateWriter>> {
        self.repo(project)?.state()?.writer().cloned()
    }

    fn state_value(&self, project: &str, key: &str) -> Option<toml::Value> {
        self.repo(project)?
            .state()?
            .read(|read| read.kv(crate::exporter::KV_NAMESPACE).get(key))
            .ok()
            .flatten()
    }

    /// A project that is not open answers alive, so nothing moves on a guess.
    fn host_live(&self, project: &str, host: &str) -> bool {
        self.repo(project)
            .is_none_or(|repo| ProjectLanesHost::new(repo).host_live(host))
    }
}
