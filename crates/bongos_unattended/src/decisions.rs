//! The decisions store: the decisions unattended runs record (`DecisionRecorded`), kept in the
//! `kv` namespace `decisions` of the project's state store (`d/<decision id>`), with
//! `<project folder>/state/decisions.md` regenerated atomically after every change.
//!
//! A person accepts a decision ([`DecisionStore::accept`]) or overturns it ([`overturn`]): the
//! overturn makes a working copy with one change, a rework task under the decision's task, writes
//! `overturn/<change id>` = the decision id, and lands it ([`land_overturn`]). The approval hook
//! `overturned-decision` ([`OverturnedDecisionHook`]) holds that change for a person whatever the
//! automatic rules say: it lands through a person's own landing (an attested person's
//! overturn) or `project: approve`. Once it landed the decision is `OverturnLanded`.
//!
//! The commands that call these (`decision: accept`, `decision: overturn`, the host command
//! `decision`) build the [`Overturner`] from who asked: a window's action, or a peer whose person
//! claim the host trusts only under `PeerIdentity::may_attest_person`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use anyhow::{Context as _, Result, anyhow, bail};
use bongos_engine_host::WriterParticipant;
use bongos_project_repo::{
    ApprovalHook, ApprovalHooks, ApprovalInput, ApprovalOpinion, HostBoundary, LandMode,
    LandRequest, LandingResult, PeerIdentity, PersonClaim, ProjectHooks, ProjectRepo, RepoCommand,
    StateExporter, StateHandle, StateRead, StateTx, StateWriter,
};
use bongos_project_repo_model::layout::TASKS_DIR;
use bongos_project_repo_model::{Author, ChangeMeta, DefinitionTree};
use bongos_unattended_model::decisions::{
    DECISION_PREFIX, DECISIONS_FILE, DECISIONS_NAMESPACE, Decision, DecisionStatus,
    OVERTURN_PREFIX, OVERTURNED_DECISION_HOOK, decision_key, overturn_key, overturn_reason,
    render_markdown,
};
use bongos_unattended_model::secrets::{self, SecretPatterns};
use bongos_work_engine::project_repos::OpenProjectRepos;
use bongos_work_model::commands::Context as WorkContext;
use bongos_workflow::{NewDecision, WorkflowEngine};
use chrono::{DateTime, Utc};
use gpui::{App, Task};
use util::rel_path::{RelPath, RelPathBuf};

/// The branch prefix of an overturn's working copy.
const OVERTURN_BRANCH_PREFIX: &str = "work/";

/// The decisions of one project: its state writer and where `decisions.md` goes.
#[derive(Clone)]
pub struct DecisionStore {
    writer: Arc<StateWriter>,
    file: PathBuf,
}

/// `<state folder>/decisions.md`.
pub fn decisions_file(state_folder: &Path) -> PathBuf {
    state_folder.join(DECISIONS_FILE)
}

fn read_decision(value: toml::Value) -> Result<Decision> {
    value.try_into().context("reading a decision row")
}

/// Every decision row of a state read, in key order.
pub fn read_all(read: &StateRead) -> Result<Vec<Decision>> {
    read.kv(DECISIONS_NAMESPACE)
        .scan(DECISION_PREFIX)?
        .into_iter()
        .map(|(_, value)| read_decision(value))
        .collect()
}

/// The decisions of a project's state a person can still accept or overturn, newest first: a
/// client window reads them through its reader.
pub fn open_decisions(state: &StateHandle) -> Result<Vec<Decision>> {
    let mut decisions: Vec<Decision> = state
        .read(read_all)?
        .into_iter()
        .filter(|decision| decision.status.is_open())
        .collect();
    bongos_unattended_model::decisions::newest_first(&mut decisions);
    Ok(decisions)
}

fn put_decision(tx: &mut StateTx, decision: &Decision) -> Result<()> {
    let value = toml::Value::try_from(decision).context("serializing a decision")?;
    tx.kv(DECISIONS_NAMESPACE)
        .put(&decision_key(&decision.id), value)
}

fn get_decision(tx: &mut StateTx, id: &str) -> Result<Decision> {
    let value = tx
        .kv(DECISIONS_NAMESPACE)
        .get(&decision_key(id))?
        .ok_or_else(|| anyhow!("there is no decision {id}"))?;
    read_decision(value)
}

impl DecisionStore {
    pub fn new(writer: Arc<StateWriter>, file: PathBuf) -> Self {
        Self { writer, file }
    }

    /// The store of `repo`, when this process holds its writer.
    pub fn for_repo(repo: &ProjectRepo) -> Option<Self> {
        let writer = repo.state()?.writer()?.clone();
        let store = Self::new(writer, decisions_file(&repo.location().state));
        remember_project(&repo.location().id, &store);
        Some(store)
    }

    pub fn writer(&self) -> &Arc<StateWriter> {
        &self.writer
    }

    /// Where `decisions.md` is written.
    pub fn file(&self) -> &Path {
        &self.file
    }

    /// Every decision, newest first.
    pub fn all(&self) -> Result<Vec<Decision>> {
        let mut decisions = self.writer.read(read_all)?;
        bongos_unattended_model::decisions::newest_first(&mut decisions);
        Ok(decisions)
    }

    pub fn get(&self, id: &str) -> Result<Option<Decision>> {
        self.writer.read(|read| {
            read.kv(DECISIONS_NAMESPACE)
                .get(&decision_key(id))?
                .map(read_decision)
                .transpose()
        })
    }

    /// The decision the change `change_id` overturns, when it is an overturn's change.
    pub fn overturn_of(&self, change_id: &str) -> Result<Option<String>> {
        self.writer.read(|read| overturn_row(read, change_id))
    }

    /// Writes `decisions.md` again from the rows, atomically (a temp file, then a rename).
    pub fn regenerate(&self) -> Result<()> {
        let text = render_markdown(&self.writer.read(read_all)?);
        if let Some(parent) = self.file.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        bongos_work_model::files::write_atomic(&self.file, text.as_bytes())
            .with_context(|| format!("writing {}", self.file.display()))
    }

    /// Runs `change` in one transaction, then regenerates `decisions.md`.
    fn change<T>(&self, change: impl FnOnce(&mut StateTx) -> Result<T>) -> Result<T> {
        let value = self.writer.transact(change)?;
        self.regenerate()?;
        Ok(value)
    }

    /// Keeps `decision` unless one with its id is kept already (a reload hands every decision
    /// of a run on again). Whether it was new.
    pub fn record(&self, decision: Decision) -> Result<bool> {
        let new = self.writer.transact(|tx| {
            if tx
                .kv(DECISIONS_NAMESPACE)
                .get(&decision_key(&decision.id))?
                .is_some()
            {
                return Ok(false);
            }
            put_decision(tx, &decision)?;
            Ok(true)
        })?;
        if new {
            self.regenerate()?;
        }
        Ok(new)
    }

    /// `decision: accept`: `by` agrees with the default of decision `id`.
    pub fn accept(&self, id: &str, by: &str, at: DateTime<Utc>) -> Result<Decision> {
        self.change(|tx| {
            let mut decision = get_decision(tx, id)?;
            if decision.status != DecisionStatus::Pending {
                bail!("decision {id} is {}", decision.status.label());
            }
            decision.status = DecisionStatus::Accepted {
                by: by.to_string(),
                at: at.to_rfc3339(),
            };
            put_decision(tx, &decision)?;
            Ok(decision)
        })
    }

    /// Records the overturn of decision `id` by `by` as the change `change_id`.
    pub(crate) fn overturned(
        &self,
        id: &str,
        change_id: &str,
        by: &str,
        at: DateTime<Utc>,
    ) -> Result<()> {
        self.change(|tx| {
            let mut decision = get_decision(tx, id)?;
            if !decision.status.is_open() {
                bail!("decision {id} is {}", decision.status.label());
            }
            decision.status = DecisionStatus::Overturned {
                change_id: change_id.to_string(),
                by: by.to_string(),
                at: at.to_rfc3339(),
            };
            put_decision(tx, &decision)?;
            tx.kv(DECISIONS_NAMESPACE).put(
                &overturn_key(change_id),
                toml::Value::String(id.to_string()),
            )
        })
    }

    /// What the landing of the change `change_id` ended as: a landed overturn makes its decision
    /// `OverturnLanded`; an abandoned one gives the decision back to a person (its status before
    /// the overturn is not kept, so it is `Pending`). The decision changed, if any.
    pub fn landing_ended(
        &self,
        change_id: &str,
        result: &LandingResult,
    ) -> Result<Option<Decision>> {
        let status = match result {
            LandingResult::Landed { commit } => Some(DecisionStatus::OverturnLanded {
                commit: commit.clone(),
            }),
            LandingResult::Abandoned => Some(DecisionStatus::Pending),
            _ => None,
        };
        let Some(status) = status else {
            return Ok(None);
        };
        let Some(id) = self.overturn_of(change_id)? else {
            return Ok(None);
        };
        self.change(|tx| {
            let mut decision = get_decision(tx, &id)?;
            let ours = matches!(
                &decision.status,
                DecisionStatus::Overturned { change_id: current, .. } if current == change_id
            );
            if !ours {
                return Ok(None);
            }
            if status == DecisionStatus::Pending {
                tx.kv(DECISIONS_NAMESPACE)
                    .delete(&overturn_key(change_id))?;
            }
            decision.status = status;
            put_decision(tx, &decision)?;
            Ok(Some(decision))
        })
    }

    /// Settles every overturn whose change landed or was abandoned while nobody watched (a
    /// restart, a landing by `project: land` elsewhere). The decisions changed.
    pub fn settle_landings(&self, repo: &ProjectRepo) -> Result<Vec<Decision>> {
        let waiting: Vec<String> = self
            .all()?
            .into_iter()
            .filter_map(|decision| match decision.status {
                DecisionStatus::Overturned { change_id, .. } => Some(change_id),
                _ => None,
            })
            .collect();
        let mut changed = Vec::new();
        for change_id in waiting {
            let Some(result) = repo.landing_result(&change_id)? else {
                continue;
            };
            if let Some(decision) = self.landing_ended(&change_id, &result)? {
                changed.push(decision);
            }
        }
        Ok(changed)
    }
}

fn overturn_row(read: &StateRead, change_id: &str) -> Result<Option<String>> {
    Ok(read
        .kv(DECISIONS_NAMESPACE)
        .get(&overturn_key(change_id))?
        .and_then(|value| value.as_str().map(str::to_string)))
}

/// The decision of a run's `DecisionRecorded` as the store keeps it, seen at `at`.
pub fn decision_of(new: &NewDecision, at: DateTime<Utc>, patterns: &SecretPatterns) -> Decision {
    let redact = |text: &str| secrets::redact(text, patterns);
    let entry = &new.decision.decision;
    Decision {
        id: new.decision.id.clone(),
        question: redact(&entry.question),
        options: entry.options.iter().map(|option| redact(option)).collect(),
        default: redact(&entry.default),
        why: redact(&entry.why),
        run: new.run.clone(),
        node: new.decision.key.to_string(),
        task: new.task_id.clone(),
        at: at.to_rfc3339(),
        status: DecisionStatus::Pending,
    }
}

/// Who overturns a decision.
pub enum Overturner {
    /// A person at a window of this process: the context its action handler built with
    /// `Context::at_keyboard`.
    AtKeyboard(WorkContext),
    /// A person's claim sent by another process with the host command `decision`: trusted only
    /// when `peer.may_attest_person()` (a window running this executable).
    Peer { name: String, peer: PeerIdentity },
    /// A name nobody attests (the command line never sets a person): the change waits for
    /// `project: approve`.
    Unattested { name: String },
}

impl Overturner {
    /// The name the decision's status shows.
    pub fn name(&self) -> String {
        match self {
            Self::AtKeyboard(ctx) => ctx.author.name.clone(),
            Self::Peer { name, .. } | Self::Unattested { name } => name.clone(),
        }
    }

    /// Whether the overturner's own landing approves the change: only a person at a window of
    /// this process, whose approval this process signs. A peer's claim carries no signed line
    /// (the host never signs), so its change waits for `project: approve` like an unattested one.
    pub fn is_attested(&self) -> bool {
        match self {
            Self::AtKeyboard(ctx) => ctx.has_attestation(),
            Self::Peer { .. } | Self::Unattested { .. } => false,
        }
    }

    /// The author of the overturn's change: the person at the keyboard, else a claimed person
    /// (a person author read back from elsewhere is only a claim).
    fn author(&self) -> Result<Author> {
        match self {
            Self::AtKeyboard(ctx) => Ok(ctx.author.clone()),
            Self::Peer { name, .. } | Self::Unattested { name } => claimed_person(name),
        }
    }
}

/// A claimed person named `name`: what a person author becomes once it crossed a boundary.
fn claimed_person(name: &str) -> Result<Author> {
    serde_json::from_value(serde_json::json!({ "kind": "person", "name": name }))
        .context("making a claimed person author")
}

/// The change an overturn made, ready to land.
#[derive(Clone, Debug)]
pub struct OverturnChange {
    pub decision_id: String,
    pub change_id: String,
    /// The rework task's folder, relative to `definitions/`.
    pub task_folder: String,
    pub request: LandRequest,
}

/// A `task.toml` value: a TOML string.
fn quoted(text: &str) -> String {
    toml::Value::String(text.to_string()).to_string()
}

/// `decision: overturn` of decision `id`: `option` should have been taken. Makes a working copy
/// with one change, a rework task under the decision's task with the decision in its documents,
/// and records the overturn (`overturn/<change id>`, status `Overturned`). Nothing lands yet:
/// [`land_overturn`] requests the landing.
pub async fn overturn(
    store: &DecisionStore,
    repo: &ProjectRepo,
    id: &str,
    option: &str,
    by: &Overturner,
    now: DateTime<Utc>,
) -> Result<OverturnChange> {
    let option = option.trim();
    if option.is_empty() {
        bail!("say which option should have been taken");
    }
    let decision = store
        .get(id)?
        .ok_or_else(|| anyhow!("there is no decision {id}"))?;
    if !decision.status.is_open() {
        bail!("decision {id} is {}", decision.status.label());
    }
    let author = by.author()?;
    let copy = repo
        .create_working_copy(
            &format!("overturn-{id}"),
            OVERTURN_BRANCH_PREFIX,
            &author,
            now,
        )
        .await?;
    let written = write_rework(&copy.path.join("definitions"), &decision, option, now);
    let task_folder = match written {
        Ok(folder) => folder,
        Err(error) => {
            repo.abandon_now(&copy.change_id, now).await.ok();
            return Err(error);
        }
    };
    if let Err(error) = store.overturned(id, &copy.change_id, &by.name(), now) {
        repo.abandon_now(&copy.change_id, now).await.ok();
        return Err(error);
    }
    Ok(OverturnChange {
        decision_id: id.to_string(),
        change_id: copy.change_id,
        task_folder,
        request: LandRequest {
            meta: ChangeMeta::new(decision.rework_goal(option), author),
            mode: LandMode::Land,
        },
    })
}

/// Writes the rework task under the decision's task in `definitions`; its folder.
fn write_rework(
    definitions: &Path,
    decision: &Decision,
    option: &str,
    now: DateTime<Utc>,
) -> Result<String> {
    let tree = DefinitionTree::parse_dir(definitions).map_err(|problems| {
        anyhow!(
            "the project's definitions cannot be read: {}",
            problems
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("; ")
        )
    })?;
    let parent = tree.node(&decision.task).ok_or_else(|| {
        anyhow!(
            "the task {} of decision {} is gone",
            decision.task,
            decision.id
        )
    })?;
    let base = if parent.folder.is_empty() {
        TASKS_DIR.to_string()
    } else {
        format!("{}/{TASKS_DIR}", parent.folder)
    };
    let id: String = decision
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .collect::<String>()
        .to_ascii_lowercase();
    let slug = format!("rework-decision-{id}");
    let folder = format!("{base}/{slug}");
    let dir = definitions.join(&folder);
    if dir.exists() {
        bail!("{folder} exists already");
    }
    std::fs::create_dir_all(dir.join("documents"))
        .with_context(|| format!("creating {}", dir.display()))?;
    let task = format!(
        "schema = 1\nid = {}\ngoal = {}\nkind = \"other\"\ncreated = {}\n",
        quoted(&bongos_work_model::new_id()),
        quoted(&decision.rework_goal(option)),
        now.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    );
    std::fs::write(dir.join("task.toml"), task)
        .with_context(|| format!("writing {folder}/task.toml"))?;
    std::fs::write(
        dir.join("documents").join("decision.md"),
        decision.rework_document(option),
    )
    .with_context(|| format!("writing {folder}/documents/decision.md"))?;
    Ok(folder)
}

/// Requests the landing of an overturn's change and waits for its end, then records it
/// ([`DecisionStore::landing_ended`]). The `overturned-decision` hook holds the change for a
/// person: an attested person's own landing approves it (`AtKeyboard`); otherwise (a `Peer`'s
/// unsigned claim included) it waits until a person runs `project: approve`.
pub async fn land_overturn(
    store: &DecisionStore,
    repo: &ProjectRepo,
    change: &OverturnChange,
    by: Overturner,
    now: DateTime<Utc>,
) -> Result<LandingResult> {
    let request = change.request.clone();
    let result = match by {
        Overturner::AtKeyboard(ctx) if ctx.has_attestation() => {
            repo.land_as_person(&change.change_id, request, ctx, now)
                .await?
        }
        Overturner::Peer { name, peer } => {
            HostBoundary::new(repo.clone())
                .accept_now(
                    RepoCommand::Land {
                        change_id: change.change_id.clone(),
                        request,
                        person: Some(PersonClaim { name }),
                    },
                    &peer,
                    now,
                )
                .await?;
            repo.landing_result(&change.change_id)?
                .unwrap_or(LandingResult::NoVerdict {
                    reason: bongos_project_repo::LandingWait::StillUnderWay,
                })
        }
        Overturner::AtKeyboard(_) | Overturner::Unattested { .. } => {
            repo.land_now(&change.change_id, request, now).await?
        }
    };
    store.landing_ended(&change.change_id, &result)?;
    Ok(result)
}

/// The writers of the projects whose decisions this process keeps, by project id, so the
/// approval hook (which sees only the project id) reads their overturn rows.
static WRITERS: Mutex<BTreeMap<String, (Weak<StateWriter>, PathBuf)>> = Mutex::new(BTreeMap::new());

fn remember_project(project: &str, store: &DecisionStore) {
    WRITERS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(
            project.to_string(),
            (Arc::downgrade(&store.writer), store.file.clone()),
        );
}

/// The store of `project` this process holds the writer of, as remembered.
fn remembered(project: &str) -> Option<DecisionStore> {
    let writers = WRITERS.lock().unwrap_or_else(PoisonError::into_inner);
    let (writer, file) = writers.get(project)?;
    let writer = writer.upgrade().filter(|writer| !writer.is_released())?;
    Some(DecisionStore {
        writer,
        file: file.clone(),
    })
}

/// Looks up the decision an overturn change overturns: `(project id, change id)`.
pub type OverturnLookup = Arc<dyn Fn(&str, &str) -> Option<String> + Send + Sync>;

/// The approval hook `overturned-decision`: a change an overturn made needs a person, whatever
/// the automatic rules say (a `NeedsPerson` wins over every automatic approval).
pub struct OverturnedDecisionHook {
    lookup: OverturnLookup,
}

impl OverturnedDecisionHook {
    pub fn new(lookup: OverturnLookup) -> Self {
        Self { lookup }
    }

    /// The hook over the stores this process keeps.
    pub fn over_open_projects() -> Self {
        Self::new(Arc::new(|project, change_id| {
            let store = remembered(project)?;
            match store.overturn_of(change_id) {
                Ok(found) => found,
                Err(error) => {
                    log::error!("decisions: reading the overturn of {change_id}: {error:#}");
                    None
                }
            }
        }))
    }

    /// The hook over one store, whatever the project id.
    pub fn over_store(store: DecisionStore) -> Self {
        Self::new(Arc::new(move |_, change_id| {
            store.overturn_of(change_id).ok().flatten()
        }))
    }
}

impl ApprovalHook for OverturnedDecisionHook {
    fn name(&self) -> &str {
        OVERTURNED_DECISION_HOOK
    }

    fn judge(&self, input: &ApprovalInput) -> ApprovalOpinion {
        match (self.lookup)(input.project_id, input.change_id) {
            Some(decision) => ApprovalOpinion::NeedsPerson(overturn_reason(&decision)),
            None => ApprovalOpinion::NoOpinion,
        }
    }
}

/// The `decisions` state exporter: the snapshot's `decisions/decisions.md` is the same text as
/// the state folder's, and `decisions/decisions.toml` holds the rows an import reads back.
pub struct DecisionsExporter;

/// The rows file of the snapshot.
const ROWS_FILE: &str = "decisions.toml";

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Rows {
    #[serde(default)]
    decision: Vec<Decision>,
    /// Change id to decision id.
    #[serde(default)]
    overturn: BTreeMap<String, String>,
}

fn snapshot_path(name: &str) -> Result<RelPathBuf> {
    Ok(RelPath::unix(&format!("{DECISIONS_NAMESPACE}/{name}"))?.to_rel_path_buf())
}

impl DecisionsExporter {
    /// Registers the exporter in `hooks`.
    pub fn register(hooks: &ProjectHooks) {
        hooks.state_exporters.push(Arc::new(DecisionsExporter));
    }
}

impl StateExporter for DecisionsExporter {
    fn namespace(&self) -> &str {
        DECISIONS_NAMESPACE
    }

    fn export(&self, read: &StateRead) -> Result<Vec<(RelPathBuf, String)>> {
        let decisions = read_all(read)?;
        let overturn = read
            .kv(DECISIONS_NAMESPACE)
            .scan(OVERTURN_PREFIX)?
            .into_iter()
            .filter_map(|(key, value)| {
                Some((
                    key.strip_prefix(OVERTURN_PREFIX)?.to_string(),
                    value.as_str()?.to_string(),
                ))
            })
            .collect();
        let markdown = render_markdown(&decisions);
        let rows = toml::to_string(&Rows {
            decision: decisions,
            overturn,
        })
        .context("serializing the decisions")?;
        Ok(vec![
            (snapshot_path(DECISIONS_FILE)?, markdown),
            (snapshot_path(ROWS_FILE)?, rows),
        ])
    }

    fn import(&self, tx: &mut StateTx, files: &[(RelPathBuf, String)]) -> Result<()> {
        let mut rows = Rows::default();
        for (path, text) in files {
            let shown = path.as_unix_str();
            match shown.strip_prefix(&format!("{DECISIONS_NAMESPACE}/")) {
                Some(DECISIONS_FILE) => {}
                Some(ROWS_FILE) => {
                    rows = toml::from_str(text).with_context(|| format!("reading {shown}"))?;
                }
                _ => bail!("{shown} is not a file of the decisions state"),
            }
        }
        // The restored state is exactly the snapshot's.
        tx.kv(DECISIONS_NAMESPACE).clear()?;
        for decision in &rows.decision {
            put_decision(tx, decision)?;
        }
        for (change_id, decision_id) in rows.overturn {
            tx.kv(DECISIONS_NAMESPACE)
                .put(&overturn_key(&change_id), toml::Value::String(decision_id))?;
        }
        Ok(())
    }
}

/// The open project repository whose writer this process holds and whose runs include `run`.
fn store_of_run(run: &str, cx: &App) -> Option<(ProjectRepo, DecisionStore)> {
    let engine = cx.try_global::<WorkflowEngine>()?;
    let repos: Vec<ProjectRepo> = OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .collect();
    let lifecycle = engine.lifecycle();
    let repo = repos.into_iter().find(|repo| {
        lifecycle
            .runs_under(&repo.location().files)
            .iter()
            .any(|id| id == run)
    })?;
    drop(lifecycle);
    let store = DecisionStore::for_repo(&repo)?;
    Some((repo, store))
}

/// Keeps every decision a run records in its project's store.
fn on_decision(new: &NewDecision, cx: &mut App) {
    let Some((repo, store)) = store_of_run(&new.run, cx) else {
        log::warn!(
            "decisions: no writer here keeps decision {} of run {}",
            new.decision.id,
            new.run
        );
        return;
    };
    keep(
        &store,
        &repo.location().id,
        decision_of(new, Utc::now(), &crate::judge::secret_patterns(cx)),
        cx,
    );
}

/// Keeps `decision` in `store` of `project`; a new one is told to a person once (a notification,
/// and an inbox item when the inbox is on), and one kept already is not (a reload hands every
/// decision of a run on again).
pub(crate) fn keep(store: &DecisionStore, project: &str, decision: Decision, cx: &mut App) {
    match store.record(decision.clone()) {
        Ok(true) => crate::inbox_bridge::decision_kept(project, store, &decision, cx),
        Ok(false) => {}
        Err(error) => log::error!(
            "decisions: keeping decision {} of {project}: {error:#}",
            decision.id
        ),
    }
}

/// At the start of a project's writer: remembers its store for the hook, settles the overturns
/// that ended meanwhile and writes `decisions.md`.
struct DecisionsParticipant;

impl WriterParticipant for DecisionsParticipant {
    fn started(&self, project: &str, cx: &mut App) {
        let Some(repo) = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
        else {
            return;
        };
        let Some(store) = DecisionStore::for_repo(&repo) else {
            return;
        };
        let settled = store
            .settle_landings(&repo)
            .and_then(|_| store.regenerate());
        if let Err(error) = settled {
            log::error!("decisions: settling the decisions of {project}: {error:#}");
        }
    }

    fn drain(&self, _project: &str, _cx: &mut App) -> Task<()> {
        Task::ready(())
    }

    fn undrain(&self, _project: &str, _cx: &mut App) -> Result<()> {
        Ok(())
    }
}

/// Registers the decisions store's feed from the engine, the exporter, the approval hook and the
/// writer participant.
pub(crate) fn register(cx: &mut App) {
    WorkflowEngine::observe_decisions(cx, on_decision);
    DecisionsExporter::register(&bongos_project_repo::project_hooks_or_install(cx));
    ApprovalHooks::register(Arc::new(OverturnedDecisionHook::over_open_projects()), cx);
    bongos_engine_host::WriterParticipants::register(std::rc::Rc::new(DecisionsParticipant), cx);
}
