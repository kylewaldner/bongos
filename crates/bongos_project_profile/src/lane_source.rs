//! The lane values of the active profile, as 48's [`LaneProfileSource`]: the count of each lane
//! kind, a lane's environment edits and its disk floors, each read at the right commit and never
//! from a working copy.
//!
//! - A job's values (`env`, `floor`) come from the profile at the commit the lane's job is pinned
//!   to (its `definition_commit`), so a lane kept on an older commit keeps that commit's values
//!   while a lane on master gets the new ones. A lane with no job reads master.
//! - Lane counts come from the profile at the lane-table commit the dispatcher adopted, so a
//!   count moves only when the dispatcher adopts the commit that changed it; with no running
//!   dispatcher they come from master.
//! - Master is the project's verified commit, read again on every new one; when a lane count
//!   changes with it, the dispatchers are told at once and apply it at each lane's next job
//!   boundary.
//!
//! A commit not read yet, or whose read failed, gives no job values: a lane never gets another
//! commit's environment or floors. Its `verify_lane` reads the job's commit before the job is
//! prepared, so a job normally finds its commit read; when the commit or the lanes' state cannot
//! be read, `verify_lane` fails and the lane waits for its next check. While a newly adopted
//! commit is still being read, counts keep answering from the commit they were last read at, and
//! move once it is read.
//!
//! The worktree root is read from master at each call, not from a lane's commit: a new root
//! applies to trees created afterwards. The lane locations and the verify checks answer as with
//! no profile until later steps fill them. Variables backed by a secret stay unresolved: no value is set for them.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_lanes::{
    LaneProfileSource, LaneProfiles, Problem, WriterParticipant, WriterParticipants,
};
use bongos_lanes_model::{EnvEdit, LaneId};
use bongos_project_profile_model::tokens::expand;
use bongos_project_repo::RepoEvent;
use bongos_work::OpenProjectRepos;
use futures::StreamExt as _;
use gpui::{App, AppContext as _, AsyncApp, Global, Task};

use crate::commits::{At, CommitProfiles, OpenRepos, ProfileCommits, ProfileRepos, RepoMaster};
use crate::lane_values::{MachineTokens, ProfileAt};
use crate::profiles::{ActiveProfile, ProjectProfiles};

/// The lane source of the app, kept from `init` on; registered with 48 once the feature is on.
struct LaneSourceGlobal {
    source: ProfileLaneSource,
    registered: bool,
}

impl Global for LaneSourceGlobal {}

/// Makes master's profiles come from the repositories open in this process, read at their
/// verified commits, and keeps the lane source ready for [`register`].
pub fn init(cx: &mut App) {
    let Some(profiles) = ProjectProfiles::try_global(cx).cloned() else {
        return;
    };
    let repos = Arc::new(OpenRepos::new(OpenProjectRepos::global(cx)));
    let commits = ProfileCommits::new(repos);
    profiles.set_master(Arc::new(RepoMaster::new(commits.clone())));
    let source = ProfileLaneSource::new(profiles, commits, machine_tokens());
    cx.set_global(LaneSourceGlobal {
        source,
        registered: false,
    });
    if crate::is_registered(cx) {
        register(cx);
    }
}

/// Registers the lane source with 48 and the writer participant that keeps master read. Called
/// once the feature is on; a second call does nothing.
pub fn register(cx: &mut App) {
    let Some(global) = cx.try_global::<LaneSourceGlobal>() else {
        return;
    };
    if global.registered {
        return;
    }
    let source = global.source.clone();
    cx.global_mut::<LaneSourceGlobal>().registered = true;
    source.register(cx);
}

fn machine_tokens() -> MachineTokens {
    let host = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .or_else(|_| std::fs::read_to_string("/etc/hostname"))
        .map(|name| name.trim().to_string())
        .ok()
        .filter(|name| !name.is_empty())
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    MachineTokens {
        home: paths::home_dir().to_string_lossy().into_owned(),
        host,
    }
}

/// The active profile's lane values. Cloning shares it.
#[derive(Clone)]
pub struct ProfileLaneSource(Arc<Shared>);

struct Shared {
    profiles: ProjectProfiles,
    commits: Arc<ProfileCommits>,
    machine: MachineTokens,
    /// The projects whose repository events are followed.
    watched: Mutex<BTreeSet<String>>,
}

impl ProfileLaneSource {
    pub fn new(
        profiles: ProjectProfiles,
        commits: Arc<ProfileCommits>,
        machine: MachineTokens,
    ) -> Self {
        Self(Arc::new(Shared {
            profiles,
            commits,
            machine,
            watched: Mutex::new(BTreeSet::new()),
        }))
    }

    fn repos(&self) -> &Arc<dyn ProfileRepos> {
        self.0.commits.repos()
    }

    /// Makes this the project profile of 48's lanes and 51's pools and the source of the
    /// settings overrides, and follows the repository of every
    /// project this process becomes the writer of.
    pub fn register(&self, cx: &mut App) {
        LaneProfiles::register(Arc::new(self.clone()), cx);
        WriterParticipants::register(Rc::new(Participant(self.clone())), cx);
        crate::pool_source::register(self, cx);
    }

    /// The active profile, when the feature is on and the pointer names a profile master has.
    fn active(&self, project: &str) -> Option<ActiveProfile> {
        self.0.profiles.active(project)
    }

    /// The commit the job of `lane` is pinned to, else master's; `None` when the lanes' state
    /// cannot be read.
    fn job_commit(&self, project: &str, lane: &LaneId, active: &ActiveProfile) -> Option<String> {
        match self.repos().job_commit(project, lane) {
            Ok(Some(commit)) => Some(commit),
            Ok(None) => Some(active.commit.clone()),
            Err(error) => {
                log::warn!(
                    "project profile: the job of {lane} in {project} cannot be read ({error:#}); \
                     it gets no profile values"
                );
                None
            }
        }
    }

    /// The profiles of the commit `lane`'s job values are read at, when it is read.
    fn job_values(
        &self,
        project: &str,
        lane: &LaneId,
    ) -> Option<(ActiveProfile, Arc<CommitProfiles>)> {
        let active = self.active(project)?;
        let commit = self.job_commit(project, lane, &active)?;
        match self.0.commits.at(project, &commit) {
            At::Read(at) => Some((active, at)),
            At::Reading | At::Unknown | At::Failed => {
                log::warn!(
                    "project profile: commit {commit} of {project} is not read; {lane} gets no \
                     profile values"
                );
                None
            }
        }
    }

    /// The profiles of master's verified commit the active profile was read at; while that
    /// commit is not read, the one master was last answered from.
    pub(crate) fn master_values(
        &self,
        project: &str,
    ) -> Option<(ActiveProfile, Arc<CommitProfiles>)> {
        let active = self.active(project)?;
        match self.0.commits.at(project, &active.commit) {
            At::Read(at) => Some((active, at)),
            _ => Some((active, self.0.commits.last_master(project)?.1)),
        }
    }

    /// The commit counts are read at and its profiles: the dispatcher's adopted lane-table
    /// commit, else master's. While that commit is still being read, the one counts were last
    /// read at; after its read failed, none.
    fn count_values(&self, project: &str) -> Option<(ActiveProfile, Arc<CommitProfiles>)> {
        let active = self.active(project)?;
        let commit = self
            .repos()
            .table_commit(project)
            .unwrap_or_else(|| active.commit.clone());
        let at = match self.0.commits.at(project, &commit) {
            At::Read(at) => {
                self.0.commits.note_counts(project, &commit);
                at
            }
            At::Reading | At::Unknown => self.0.commits.last_counts(project)?.1,
            At::Failed => return None,
        };
        Some((active, at))
    }

    /// Every count the profile answers for `project` now, by kind.
    pub fn counts(&self, project: &str) -> BTreeMap<String, u32> {
        let Some((active, at)) = self.count_values(project) else {
            return BTreeMap::new();
        };
        let Some(profile) = at.profiles.get(&active.slug) else {
            return BTreeMap::new();
        };
        let values = ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        };
        profile
            .lanes
            .keys()
            .filter_map(|kind| Some((kind.clone(), values.count(kind)?)))
            .collect()
    }

    /// Reads `commit` of `project` (when not read yet) and, when the counts the profile answers
    /// changed with it, tells the dispatchers.
    async fn refresh(&self, project: &str, commit: &str, cx: &mut AsyncApp) {
        let before = self.counts(project);
        let load = cx.update(|cx| self.0.commits.load(project, commit, cx));
        load.await;
        if self.counts(project) != before {
            cx.update(|cx| LaneProfiles::changed(cx));
        }
    }

    /// Reads master now and every new verified commit of `project` from now on, once for each
    /// project. Only a project with a pointer is read.
    pub fn watch(&self, project: &str, cx: &mut App) {
        if !self.0.profiles.has_pointer(project) {
            return;
        }
        let first = self
            .0
            .watched
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(project.to_string());
        if !first {
            return;
        }
        let Some(mut events) = self.repos().repo_events(project) else {
            self.forget(project);
            return;
        };
        let this = self.clone();
        let project = project.to_string();
        cx.spawn(async move |cx| {
            if let Some(commit) = this.repos().verified_commit(&project) {
                this.refresh(&project, &commit, cx).await;
            }
            while let Some(event) = events.next().await {
                let RepoEvent::VerifiedCommitChanged { commit } = event else {
                    continue;
                };
                if this.0.profiles.has_pointer(&project) {
                    this.refresh(&project, &commit, cx).await;
                }
            }
            this.forget(&project);
        })
        .detach();
    }

    fn forget(&self, project: &str) {
        self.0
            .watched
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(project);
    }

    /// Reads each of `commits` of `project` not read yet; resolves once all are read or failed.
    fn read_all(&self, project: &str, commits: Vec<String>, cx: &mut App) -> Task<()> {
        let reads: Vec<_> = commits
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .map(|commit| self.0.commits.load(project, &commit, cx))
            .collect();
        cx.background_spawn(async move {
            for read in reads {
                read.await;
            }
        })
    }
}

impl LaneProfileSource for ProfileLaneSource {
    fn name(&self, project: &str) -> Option<String> {
        self.active(project).map(|active| active.name)
    }

    fn count(&self, project: &str, kind: &str) -> Option<u32> {
        let (active, at) = self.count_values(project)?;
        let profile = at.profiles.get(&active.slug)?;
        ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .count(kind)
    }

    /// Lane locations are a later step's; until then every lane uses 48's.
    fn location(&self, _project: &str, _lane: &LaneId, _name: &str) -> Option<PathBuf> {
        None
    }

    /// The profile's worktree root for `repo`: the location `worktrees.<repo>`, else `worktrees`,
    /// with every token but `{repo}` and `{slug}` expanded. Read from master at each call: a new
    /// root applies to trees created afterwards.
    fn worktree_root(&self, project: &str, repo: &str) -> Option<String> {
        let (active, at) = self.master_values(project)?;
        let profile = at.profiles.get(&active.slug)?;
        let named = &profile.locations.named;
        let root = named
            .get(&format!("worktrees.{repo}"))
            .or_else(|| named.get("worktrees"))?;
        let scope = ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .scope(project, &self.0.machine, None);
        match expand(&root.path, &scope) {
            Ok(template) => Some(template),
            Err(error) => {
                log::warn!(
                    "project profile: the worktree root of {repo} in {project} is ignored: {error}"
                );
                None
            }
        }
    }

    fn env(&self, project: &str, lane: &LaneId) -> Vec<EnvEdit> {
        let Some((active, at)) = self.job_values(project, lane) else {
            return Vec::new();
        };
        let Some(profile) = at.profiles.get(&active.slug) else {
            return Vec::new();
        };
        // Secret-backed variables are left out: they are not resolved yet.
        ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .env(project, lane, &self.0.machine)
    }

    fn floor(&self, project: &str, lane: &LaneId, location: &str) -> Option<u64> {
        let (active, at) = self.job_values(project, lane)?;
        let profile = at.profiles.get(&active.slug)?;
        ProfileAt {
            profile,
            slug: &active.slug,
            kinds: at.kinds.as_ref(),
        }
        .floor(lane, location)
    }

    /// Checks nothing yet (a later step verifies the machine); reads master and the lane-table
    /// commit the dispatcher record names first, so the dispatcher starts with the profile's
    /// counts. An ended run's commit is read too (counts still answer from master for it), so a
    /// dispatcher that adopts it finds it read.
    fn verify_dispatcher(&self, project: &str, cx: &mut App) -> Task<Result<(), Vec<Problem>>> {
        if !self.0.profiles.has_pointer(project) {
            return Task::ready(Ok(()));
        }
        self.watch(project, cx);
        let commits = [
            self.repos().verified_commit(project),
            self.repos().recorded_table_commit(project),
        ]
        .into_iter()
        .flatten()
        .collect();
        let read = self.read_all(project, commits, cx);
        cx.background_spawn(async move {
            read.await;
            Ok(())
        })
    }

    /// Reads the commit the lane's job is pinned to (master for a lane with no job) before the
    /// job is prepared, so its `env` and floors are that commit's. When that commit or the
    /// lanes' state cannot be read the lane waits: a problem is returned, and the next verify
    /// reads again. A later step verifies the machine.
    fn verify_lane(
        &self,
        project: &str,
        lane: &LaneId,
        cx: &mut App,
    ) -> Task<Result<(), Vec<Problem>>> {
        if !self.0.profiles.has_pointer(project) {
            return Task::ready(Ok(()));
        }
        self.watch(project, cx);
        let commit = match self.repos().job_commit(project, lane) {
            Ok(Some(commit)) => commit,
            Ok(None) => match self.repos().verified_commit(project) {
                Some(commit) => commit,
                None => return Task::ready(Ok(())),
            },
            Err(error) => {
                return Task::ready(Err(vec![unreadable(format!(
                    "the job of {lane} cannot be read: {error:#}"
                ))]));
            }
        };
        self.0.commits.note_lane(project, lane, &commit);
        let read = self.0.commits.load(project, &commit, cx);
        cx.background_spawn(async move {
            match read.await {
                Some(_) => Ok(()),
                None => Err(vec![unreadable(format!(
                    "the profile at commit {commit} cannot be read"
                ))]),
            }
        })
    }
}

/// The problem that keeps a lane waiting while its profile values cannot be read.
fn unreadable(message: String) -> Problem {
    Problem {
        requirement: "project profile".to_string(),
        message,
        hint: Some(
            "the lane waits and its next check reads the profile again; see the log for the \
             cause"
                .to_string(),
        ),
    }
}

/// Follows the repository of each project this process becomes the writer of.
struct Participant(ProfileLaneSource);

impl WriterParticipant for Participant {
    fn started(&self, project: &str, cx: &mut App) {
        let listed = OpenProjectRepos::listed(cx)
            .iter()
            .any(|loaded| loaded.repo().location().id == project);
        if listed {
            self.0.watch(project, cx);
        } else {
            // A window lists its repository as open a moment after it announces itself as the
            // writer: try again once this update ends.
            let source = self.0.clone();
            let project = project.to_string();
            cx.defer(move |cx| source.watch(&project, cx));
        }
    }

    fn drain(&self, _project: &str, _cx: &mut App) -> Task<()> {
        Task::ready(())
    }

    fn undrain(&self, _project: &str, _cx: &mut App) -> anyhow::Result<()> {
        Ok(())
    }
}
