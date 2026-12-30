//! Model routing for unattended runs: the shipped table template, the `routing/` definition
//! folder, and the tables landed at the commit a try starts from.
//!
//! [`RoutingTables`] reads the table at `unattended_runs.routing.table` from the repository at the
//! commit [`RoutingSource`] names (by default the project's verified commit), and keeps the parse
//! per commit: a source that names a new commit gives the next try the new table, with no
//! restart. The engine reads it through [`bongos_workflow::RoutingSeam`].

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bongos_project_repo::{DefinitionRuleSet, FolderValidator, ProjectRepo, RuleContext};
use bongos_project_repo_model::layout::DEFINITIONS_DIR;
use bongos_project_repo_model::{Diagnostic, Problem};
use bongos_unattended_model::history::TryStats;
use bongos_unattended_model::routing::{self, RoutingTable, validate_routing_table};
use bongos_workflow::{LandedRouting, RoutingSeam};
use gpui::{App, Global};
use settings::Settings as _;

use crate::UnattendedRunsSettings;

/// The definition folder of routing tables.
pub const ROUTING_FOLDER: &str = "routing";

/// The routing table a project starts from: tier names, no model names (the strings are empty,
/// so the runner's default applies until a person fills them in) and two example rules.
pub const TEMPLATE: &str = include_str!("../assets/routing.toml");

/// Where a project's routing table is read from: names the commit a try starts from.
pub trait RoutingSource {
    /// The commit whose routing table applies to the next try of a run of `repo`; `None` before
    /// the project has one.
    fn commit_for(&self, repo: &ProjectRepo, cx: &App) -> Option<String>;
}

/// The commit the project's checks last passed at.
struct VerifiedCommit;

impl RoutingSource for VerifiedCommit {
    fn commit_for(&self, repo: &ProjectRepo, _cx: &App) -> Option<String> {
        repo.verified_commit().ok().flatten().map(|commit| commit.0)
    }
}

#[derive(Clone)]
struct SourceGlobal(Rc<dyn RoutingSource>);

impl Global for SourceGlobal {}

/// The seam of the commit a routing table is read at.
pub struct RoutingSources;

impl RoutingSources {
    /// Replaces the source; the default is the project's verified commit.
    pub fn set(source: Rc<dyn RoutingSource>, cx: &mut App) {
        cx.set_global(SourceGlobal(source));
    }

    fn commit_for(repo: &ProjectRepo, cx: &App) -> Option<String> {
        match cx.try_global::<SourceGlobal>() {
            Some(source) => source.0.commit_for(repo, cx),
            None => VerifiedCommit.commit_for(repo, cx),
        }
    }
}

/// Reads the text of `path` in `repo` at `commit`; `None` when there is none.
pub type FileAtCommit = Rc<dyn Fn(&ProjectRepo, &str, &str) -> Option<String>>;

/// The path in the repository of a table named relative to the definitions folder, as the
/// `routing::AddTable` action writes it.
pub fn repository_path(table: &str) -> PathBuf {
    Path::new(DEFINITIONS_DIR).join(table)
}

fn git_file_at(repo: &ProjectRepo, commit: &str, path: &str) -> Option<String> {
    let repository = &repo.location().repository;
    let object = format!("{commit}:{}", repository_path(path).to_string_lossy());
    futures::executor::block_on(repo.git().run(repository, &["show", &object])).ok()
}

/// What was parsed at one commit of one project; `None` when that commit has no (sound) table.
type Parsed = Option<Arc<RoutingTable>>;

struct Tables {
    reader: FileAtCommit,
    /// The parse of the table of each (project, commit, path).
    cache: RefCell<BTreeMap<(String, String, String), Parsed>>,
}

#[derive(Clone)]
struct TablesGlobal(Rc<Tables>);

impl Global for TablesGlobal {}

/// The routing tables landed in the open projects.
pub struct RoutingTables;

impl RoutingTables {
    /// Replaces how a file is read at a commit (tests); the cache is dropped.
    pub fn set_reader(reader: FileAtCommit, cx: &mut App) {
        cx.set_global(TablesGlobal(Rc::new(Tables {
            reader,
            cache: RefCell::default(),
        })));
    }

    /// The table of `repo` at the commit the [`RoutingSource`] names now, read once per commit,
    /// with the app's `ceiling` and `escalate` as the defaults.
    pub fn current(repo: &ProjectRepo, cx: &App) -> LandedRouting {
        let settings = UnattendedRunsSettings::try_get(cx).map(|settings| settings.routing.clone());
        let path = settings
            .as_ref()
            .map_or_else(|| "routing/routing.toml".to_string(), |s| s.table.clone());
        let app = settings.map_or_else(routing::Settings::default, |settings| routing::Settings {
            ceiling: settings.ceiling,
            escalate: settings.escalate,
        });
        // The table's own settings win over the project's `[routing]`, which wins over the app's;
        // the table's are applied where a step is routed.
        let defaults = defaults_from(&project_layer(repo), &app);
        let tries = ledger_tries(repo);
        let Some(commit) = RoutingSources::commit_for(repo, cx) else {
            return LandedRouting {
                table: None,
                commit: String::new(),
                defaults,
                tries,
            };
        };
        let tables = cx
            .try_global::<TablesGlobal>()
            .map(|tables| tables.0.clone());
        let table = match tables {
            Some(tables) => tables.table_at(repo, &commit, &path),
            None => read_table(
                &(Rc::new(git_file_at) as FileAtCommit),
                repo,
                &commit,
                &path,
            ),
        };
        LandedRouting {
            table,
            commit,
            defaults,
            tries,
        }
    }
}

/// The `ceiling` and `escalate` of the project's `[routing]` table in its `project.toml`.
fn project_layer(repo: &ProjectRepo) -> routing::Settings {
    layer_from(|key| repo.project_value(key).value)
}

/// The routing settings `value` finds under `routing.ceiling` and `routing.escalate`.
pub(crate) fn layer_from(value: impl Fn(&str) -> Option<toml::Value>) -> routing::Settings {
    routing::Settings {
        ceiling: value("routing.ceiling").and_then(|value| value.as_str().map(str::to_string)),
        escalate: value("routing.escalate").and_then(|value| value.as_bool()),
    }
}

/// The defaults a table's own settings are applied over: the project's layer, then the app's.
pub(crate) fn defaults_from(
    project: &routing::Settings,
    app: &routing::Settings,
) -> routing::Settings {
    routing::effective(&routing::Settings::default(), project, app)
}

/// How long the first-try results read from a project's ledger are kept before they are read
/// again; the engine asks for the table at every tick and the results move slowly.
const TRIES_TTL: Duration = Duration::from_secs(60);

thread_local! {
    static TRIES: RefCell<BTreeMap<PathBuf, (Instant, Arc<TryStats>)>> = const { RefCell::new(BTreeMap::new()) };
}

/// The first-try results of the agent steps in `repo`'s ledger, read at most once a minute; none
/// while its project state is not open or does not read.
fn ledger_tries(repo: &ProjectRepo) -> Arc<TryStats> {
    let folder = repo.location().state.clone();
    let cached = TRIES.with(|tries| {
        tries
            .borrow()
            .get(&folder)
            .filter(|(read_at, _)| read_at.elapsed() < TRIES_TTL)
            .map(|(_, stats)| stats.clone())
    });
    if let Some(stats) = cached {
        return stats;
    }
    let stats = Arc::new(
        repo.state()
            .map(|state| state.read(crate::ledger::try_stats_in))
            .and_then(|read| {
                read.inspect_err(|error| {
                    log::warn!("unattended: reading the ledger's tries: {error:#}")
                })
                .ok()
            })
            .unwrap_or_default(),
    );
    TRIES.with(|tries| {
        tries
            .borrow_mut()
            .insert(folder, (Instant::now(), stats.clone()));
    });
    stats
}

impl Tables {
    fn table_at(&self, repo: &ProjectRepo, commit: &str, path: &str) -> Parsed {
        let key = (
            repo.location().id.clone(),
            commit.to_string(),
            path.to_string(),
        );
        if let Some(parsed) = self.cache.borrow().get(&key) {
            return parsed.clone();
        }
        let parsed = read_table(&self.reader, repo, commit, path);
        self.cache.borrow_mut().insert(key, parsed.clone());
        parsed
    }
}

fn read_table(reader: &FileAtCommit, repo: &ProjectRepo, commit: &str, path: &str) -> Parsed {
    let text = reader(repo, commit, path)?;
    match RoutingTable::parse(&text) {
        Ok(table) => Some(Arc::new(table)),
        Err(problems) => {
            log::warn!(
                "unattended: the routing table {path} at {commit} is not sound ({} problems); routing is off for it",
                problems.len()
            );
            None
        }
    }
}

/// The problems of one file of the `routing/` folder, as the landing check prints them.
pub fn validate_folder(path: &Path, text: &str) -> Vec<Problem> {
    diagnostics(path, text)
        .iter()
        .map(Diagnostic::to_problem)
        .collect()
}

/// The findings of one file of the `routing/` folder, each with its line.
pub fn diagnostics(path: &Path, text: &str) -> Vec<Diagnostic> {
    if path.extension().is_none_or(|extension| extension != "toml") {
        return Vec::new();
    }
    let file = path.to_string_lossy().into_owned();
    validate_routing_table(text)
        .into_iter()
        .map(|problem| {
            Diagnostic::new(file.clone(), problem.message)
                .at(u32::try_from(problem.line).unwrap_or(u32::MAX))
        })
        .collect()
}

/// Adds the `routing` folder to `set`, whatever the context's settings say.
pub fn contribute(set: &mut DefinitionRuleSet, _context: &RuleContext) {
    set.add_folder_validator(
        ROUTING_FOLDER,
        FolderValidator::new(
            std::any::type_name_of_val(&validate_folder),
            |path, text, _| diagnostics(path, text),
        ),
    );
}

/// Registers the seam the engine reads tables through; the seam routes
/// only while `unattended_runs.enabled` is on.
pub fn register(cx: &mut App) {
    RoutingSeam::set(
        |repo, cx| crate::is_enabled(cx).then(|| RoutingTables::current(repo, cx)),
        cx,
    );
}
