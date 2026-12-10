//! What the project says about the task being worked on, for diagram suggestions.
//!
//! [`ProjectContextSource`] reads a task's goal, the headings of its shared `plan.md`, the
//! top-level module names of the project's worktrees and the titles of the task's diagrams.
//!
//! Privacy: an artifact or diagram the task's `artifacts.toml` marks human-only is skipped
//! entirely, and when the manifest or `task.toml` exists but cannot be read, nothing that needs a
//! visibility is read (fail closed). Only headings, names and titles are read out; no code text is
//! ever included.
//!
//! The result is cached per task directory. Every call first takes a cheap fingerprint of the
//! inputs (modification time and length of each, through [`Fs`]) and reuses the cached result
//! while it is unchanged. Callers that arrive while a rebuild runs wait for that same build.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bongos_diagram::store::disk::{DIAGRAMS_DIR, canvas_key, slug_of};
use bongos_diagram::suggest::ContextSource;
use bongos_diagram_model::format;
use bongos_suggest_model::types::ProjectContext;
use bongos_work_model::artifacts::manifest_visibility;
use bongos_work_model::io::{parse_artifacts, parse_task};
use bongos_work_model::layout::{ARTIFACTS_FILE, PLAN_FILE, TASK_FILE};
use bongos_work_model::{ArtifactsFile, Visibility};
use fs::{Fs, MTime};
use futures::StreamExt as _;
use futures::future::{FutureExt as _, Shared};
use gpui::{App, AppContext as _, BackgroundExecutor, Task, WeakEntity};
use project::Project;

/// The most plan headings a context keeps.
pub const MAX_HEADINGS: usize = 40;
/// The most module names a context keeps.
pub const MAX_MODULES: usize = 60;
/// The most diagram and box titles a context keeps.
pub const MAX_DIAGRAM_TITLES: usize = 100;
/// The most characters of a goal, heading, module name or title a context keeps.
pub const MAX_TEXT_CHARS: usize = 200;
/// The most entries of one directory that are looked at.
const MAX_DIR_ENTRIES: usize = 500;

/// Top-level directories that are never modules.
const SKIPPED_DIRS: &[&str] = &["target", "node_modules", "build", "out", "dist", "vendor"];
/// Top-level directories whose subdirectories are modules too.
const CONTAINER_DIRS: &[&str] = &["crates", "src"];

type Stamp = Option<(MTime, u64)>;
type Built = Option<Arc<ProjectContext>>;

/// What a cached context was built from; equal fingerprints mean nothing changed.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint(Vec<(PathBuf, Stamp)>);

enum EntryState {
    Ready(Built),
    Building(Shared<Task<Built>>),
}

struct Entry {
    fingerprint: Fingerprint,
    /// Which build this entry waits for; a build that finishes after the entry was replaced or
    /// invalidated has a different generation and is dropped.
    generation: u64,
    state: EntryState,
    /// The last finished result, served while a rebuild runs.
    last_ready: Built,
}

/// The app's [`ContextSource`]: reads the task's files through an [`Fs`] and caches the result
/// per task directory until a file changes. Clones share one cache.
#[derive(Clone)]
pub struct ProjectContextSource {
    fs: Arc<dyn Fs>,
    entries: Arc<Mutex<HashMap<PathBuf, Entry>>>,
    builds: Arc<AtomicUsize>,
    generations: Arc<AtomicU64>,
}

impl ProjectContextSource {
    /// A source with an empty cache that reads through `fs`.
    pub fn new(fs: Arc<dyn Fs>) -> Self {
        Self {
            fs,
            entries: Arc::default(),
            builds: Arc::default(),
            generations: Arc::default(),
        }
    }

    /// How many builds this source (and its clones) have started.
    pub fn build_count(&self) -> usize {
        self.builds.load(Ordering::SeqCst)
    }

    /// The last finished context of `task_dir`, even when a file changed since. `None` when none
    /// was built yet or the task had no context.
    pub fn cached(&self, task_dir: &Path) -> Option<Arc<ProjectContext>> {
        self.lock().get(task_dir)?.last_ready.clone()
    }

    /// Forgets what is cached for `task_dir`.
    pub fn invalidate(&self, task_dir: &Path) {
        self.lock().remove(task_dir);
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<PathBuf, Entry>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn resolve(
        self,
        executor: BackgroundExecutor,
        task_dir: PathBuf,
        roots: Vec<PathBuf>,
    ) -> Built {
        let fingerprint = fingerprint(self.fs.as_ref(), &task_dir, &roots).await;
        let building = {
            let mut entries = self.lock();
            match entries.get(&task_dir) {
                Some(entry) if entry.fingerprint == fingerprint => match &entry.state {
                    EntryState::Ready(built) => return built.clone(),
                    EntryState::Building(building) => building.clone(),
                },
                _ => {
                    let generation = self.generations.fetch_add(1, Ordering::SeqCst);
                    let last_ready = entries
                        .get(&task_dir)
                        .and_then(|entry| entry.last_ready.clone());
                    let building = self
                        .start_build(&executor, task_dir.clone(), roots, generation)
                        .shared();
                    entries.insert(
                        task_dir,
                        Entry {
                            fingerprint,
                            generation,
                            state: EntryState::Building(building.clone()),
                            last_ready,
                        },
                    );
                    building
                }
            }
        };
        building.await
    }

    fn start_build(
        &self,
        executor: &BackgroundExecutor,
        task_dir: PathBuf,
        roots: Vec<PathBuf>,
        generation: u64,
    ) -> Task<Built> {
        let this = self.clone();
        executor.spawn(async move {
            this.builds.fetch_add(1, Ordering::SeqCst);
            let built = build(this.fs.as_ref(), &task_dir, &roots).await;
            let mut entries = this.lock();
            if let Some(entry) = entries.get_mut(&task_dir)
                && entry.generation == generation
            {
                entry.state = EntryState::Ready(built.clone());
                entry.last_ready = built.clone();
            }
            built
        })
    }
}

impl ContextSource for ProjectContextSource {
    fn context(
        &self,
        project: WeakEntity<Project>,
        task_dir: PathBuf,
        cx: &mut App,
    ) -> Task<Option<Arc<ProjectContext>>> {
        let roots = project
            .read_with(cx, |project, cx| {
                project
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let executor = cx.background_executor().clone();
        let this = self.clone();
        cx.background_spawn(this.resolve(executor, task_dir, roots))
    }
}

/// What `path` looked like, for fingerprints; an unreadable path counts as absent.
async fn stamp(fs: &dyn Fs, path: &Path) -> Stamp {
    let metadata = fs.metadata(path).await.ok().flatten()?;
    Some((metadata.mtime, metadata.len))
}

/// Whether `path` is known to be absent; `false` when it exists or when that cannot be told (a
/// metadata error), so callers fail closed.
async fn is_absent(fs: &dyn Fs, path: &Path) -> bool {
    matches!(fs.metadata(path).await, Ok(None))
}

/// The entries of `dir`, sorted and bounded; an unreadable directory has none.
async fn list_dir(fs: &dyn Fs, dir: &Path) -> Vec<PathBuf> {
    let Ok(mut entries) = fs.read_dir(dir).await else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    while let Some(entry) = entries.next().await {
        if let Ok(path) = entry {
            paths.push(path);
        }
    }
    paths.sort();
    paths.truncate(MAX_DIR_ENTRIES);
    paths
}

async fn fingerprint(fs: &dyn Fs, task_dir: &Path, roots: &[PathBuf]) -> Fingerprint {
    let diagrams_dir = task_dir.join(DIAGRAMS_DIR);
    let mut paths = vec![
        task_dir.to_path_buf(),
        task_dir.join(TASK_FILE),
        task_dir.join(PLAN_FILE),
        task_dir.join(ARTIFACTS_FILE),
        diagrams_dir.clone(),
    ];
    paths.extend(list_dir(fs, &diagrams_dir).await);
    for root in roots {
        paths.push(root.clone());
        paths.extend(list_dir(fs, root).await);
    }
    let mut stamps = Vec::with_capacity(paths.len());
    for path in paths {
        let stamp = stamp(fs, &path).await;
        stamps.push((path, stamp));
    }
    Fingerprint(stamps)
}

fn clip(text: &str) -> String {
    text.chars().take(MAX_TEXT_CHARS).collect()
}

/// The task's default visibility, `None` when `task.toml` exists but cannot be read (which hides
/// every artifact), and its goal.
async fn read_task(fs: &dyn Fs, task_dir: &Path) -> (Option<Visibility>, Option<String>) {
    let path = task_dir.join(TASK_FILE);
    match fs.load(&path).await {
        Ok(text) => match parse_task(&text) {
            Ok(task) => {
                let goal = task.goal.trim();
                (
                    Some(task.default_visibility),
                    (!goal.is_empty()).then(|| clip(goal)),
                )
            }
            Err(_) => (None, None),
        },
        // No task.toml: the rest of the app treats such a task as human-only.
        Err(_) if is_absent(fs, &path).await => (Some(Visibility::HumanOnly), None),
        Err(_) => (None, None),
    }
}

/// The task's manifest; `Err` when it exists but cannot be read, which hides every artifact.
async fn read_manifest(fs: &dyn Fs, task_dir: &Path) -> Result<Option<ArtifactsFile>, ()> {
    let path = task_dir.join(ARTIFACTS_FILE);
    match fs.load(&path).await {
        Ok(text) => parse_artifacts(&text).map(Some).map_err(|_| ()),
        Err(_) if is_absent(fs, &path).await => Ok(None),
        Err(_) => Err(()),
    }
}

/// The headings of markdown `text` outside fenced code, without their `#` marks.
fn headings(text: &str) -> Vec<String> {
    let mut fence: Option<char> = None;
    let mut found = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(mark) = ["```", "~~~"]
            .iter()
            .find(|mark| trimmed.starts_with(**mark))
            .and_then(|mark| mark.chars().next())
        {
            match fence {
                None => fence = Some(mark),
                Some(open) if open == mark => fence = None,
                Some(_) => {}
            }
            continue;
        }
        if fence.is_some() || line.len() - trimmed.len() > 3 {
            continue;
        }
        let hashes = trimmed.chars().take_while(|c| *c == '#').count();
        let rest = &trimmed[hashes..];
        if !(1..=6).contains(&hashes) || !rest.starts_with([' ', '\t']) {
            continue;
        }
        let title = rest.trim().trim_end_matches('#').trim();
        if !title.is_empty() {
            found.push(clip(title));
        }
        if found.len() >= MAX_HEADINGS {
            break;
        }
    }
    found
}

async fn module_dir_name(fs: &dyn Fs, path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    if name.starts_with('.') || SKIPPED_DIRS.contains(&name) || !fs.is_dir(path).await {
        return None;
    }
    Some(name.to_string())
}

async fn module_names(fs: &dyn Fs, roots: &[PathBuf]) -> Vec<String> {
    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for root in roots {
        for path in list_dir(fs, root).await {
            let Some(name) = module_dir_name(fs, &path).await else {
                continue;
            };
            if CONTAINER_DIRS.contains(&name.as_str()) {
                for child in list_dir(fs, &path).await {
                    if let Some(child) = module_dir_name(fs, &child).await
                        && seen.insert(child.clone())
                    {
                        names.push(clip(&child));
                    }
                }
            }
            if seen.insert(name.clone()) {
                names.push(clip(&name));
            }
        }
    }
    names.sort();
    names.truncate(MAX_MODULES);
    names
}

async fn diagram_titles(
    fs: &dyn Fs,
    task_dir: &Path,
    manifest: Option<&ArtifactsFile>,
    default: Visibility,
) -> Vec<String> {
    let mut titles = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |title: &str| {
        let title = title.trim();
        if !title.is_empty() && titles.len() < MAX_DIAGRAM_TITLES && seen.insert(title.to_string())
        {
            titles.push(clip(title));
        }
    };
    for path in list_dir(fs, &task_dir.join(DIAGRAMS_DIR)).await {
        let Some(slug) = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(slug_of)
        else {
            continue;
        };
        if manifest_visibility(manifest, &canvas_key(slug), default) == Visibility::HumanOnly {
            continue;
        }
        let Ok(text) = fs.load(&path).await else {
            continue;
        };
        let Ok(diagram) = format::parse(slug, &text) else {
            continue;
        };
        let title = diagram
            .bongos
            .as_ref()
            .and_then(|meta| meta.title.as_deref());
        push(title.unwrap_or(slug));
        for node in &diagram.nodes {
            push(&node.title());
        }
    }
    titles
}

async fn build(fs: &dyn Fs, task_dir: &Path, roots: &[PathBuf]) -> Built {
    if !fs.is_dir(task_dir).await {
        return None;
    }
    let (default, task_goal) = read_task(fs, task_dir).await;
    let manifest = match default {
        Some(_) => read_manifest(fs, task_dir).await.ok(),
        None => None,
    };
    let mut context = ProjectContext {
        task_goal,
        module_names: module_names(fs, roots).await,
        ..ProjectContext::default()
    };
    if let (Some(default), Some(manifest)) = (default, manifest) {
        let manifest = manifest.as_ref();
        if manifest_visibility(manifest, PLAN_FILE, default) != Visibility::HumanOnly
            && let Ok(text) = fs.load(&task_dir.join(PLAN_FILE)).await
        {
            context.plan_headings = headings(&text);
        }
        context.diagram_titles = diagram_titles(fs, task_dir, manifest, default).await;
    }
    Some(Arc::new(context))
}

#[cfg(test)]
#[path = "context_tests.rs"]
mod tests;
