//! The landing checks of a group branch's leaf, as the app chooses them: the `check` entries of
//! its project's `[[landing.checks]]`, read from master's `project.toml`, run through
//! [`GroupLandingChecks`] on the merged tree. A project that declares none lands its leaves with
//! no checks; one that is not open here stops the landing.
//!
//! [`install`] makes the `land-group` built-in choose its checks here. The choice is made on the
//! main thread, where the open project repositories are, and handed back to the landing's thread.

use std::path::Path;
use std::sync::Arc;

use bongos_checks_model::CheckDecl;
use bongos_project_repo::{Git, ProjectRepo};
use bongos_project_repo_model::layout::PROJECT_FILE;
use bongos_work::WorkStore;
use bongos_work::group_landing::LandingChecksRun;
use bongos_workflow::builtin_land_group::{ChecksSource, NoChecks};
use bongos_workflow::extensions::EngineExtensions;
use futures::FutureExt as _;
use futures::StreamExt as _;
use futures::channel::{mpsc, oneshot};
use gpui::App;

use crate::landing::{
    GroupLandingChecks, LANDING_KIND, LandingJob, TreeIdOf, engine_jobs, parse_landing_decl,
};
use crate::pin::Pin;

/// What a leaf's landing is answered with.
type Choice = Result<Arc<dyn LandingChecksRun>, String>;

/// The declarations of the enabled `run = { check = { ... } }` entries of `[[landing.checks]]` in
/// the text of a `project.toml`. An entry that does not parse is reported and skipped, as an
/// ordinary landing skips one already in master; a file that does not parse is an error. An
/// entry of another kind (a script, a schema) is not run on a group leaf and is named in a
/// warning.
pub fn landing_check_decls(project_toml: &str) -> Result<Vec<CheckDecl>, String> {
    let table: toml::Table =
        toml::from_str(project_toml).map_err(|error| format!("{PROJECT_FILE}: {error}"))?;
    let Some(entries) = table
        .get("landing")
        .and_then(|landing| landing.get("checks"))
        .and_then(toml::Value::as_array)
    else {
        return Ok(Vec::new());
    };
    let mut decls = Vec::new();
    let mut skipped = std::collections::BTreeSet::new();
    for entry in entries {
        let Some(entry) = entry.as_table() else {
            continue;
        };
        if entry.get("enabled").and_then(toml::Value::as_bool) == Some(false) {
            continue;
        }
        let run = entry.get("run").and_then(toml::Value::as_table);
        let Some(check) = run.and_then(|run| run.get(LANDING_KIND)) else {
            // A group leaf's landing runs only the `check` entries; another kind (a script, a
            // schema) is not run there.
            match run {
                Some(run) => skipped.extend(run.keys().cloned()),
                None => {
                    skipped.insert("an entry with no run table".to_string());
                }
            }
            continue;
        };
        match parse_landing_decl(check) {
            Ok(decl) => decls.push(decl),
            Err(error) => {
                let name = entry
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .unwrap_or_default();
                log::error!("landing check {name}: {error}");
            }
        }
    }
    if !skipped.is_empty() {
        log::warn!(
            "a group leaf's landing runs only the {LANDING_KIND} entries of [[landing.checks]]; \
             skipped: {}",
            skipped.into_iter().collect::<Vec<_>>().join(", ")
        );
    }
    Ok(decls)
}

/// The checks of a leaf whose project declares `decls` at master commit `master`: none for no
/// declaration, else each through the checks engine.
pub fn checks_for(
    decls: Vec<CheckDecl>,
    master: String,
    project_id: String,
    tree_of: TreeIdOf,
) -> Arc<dyn LandingChecksRun> {
    checks_through(engine_jobs(), decls, master, project_id, tree_of)
}

/// [`checks_for`] whose jobs go to `jobs`.
pub(crate) fn checks_through(
    jobs: Option<smol::channel::Sender<LandingJob>>,
    decls: Vec<CheckDecl>,
    master: String,
    project_id: String,
    tree_of: TreeIdOf,
) -> Arc<dyn LandingChecksRun> {
    if decls.is_empty() {
        return Arc::new(NoChecks);
    }
    Arc::new(GroupLandingChecks::with_jobs(
        jobs, decls, master, project_id, tree_of,
    ))
}

/// The tree of `HEAD` in a work tree, through `git`. It is read on a thread of its own, since the
/// landing that asks already waits on its own executor.
pub fn git_tree_of(git: Git) -> TreeIdOf {
    Arc::new(move |directory: &Path| {
        let git = git.clone();
        let directory = directory.to_path_buf();
        std::thread::spawn(move || futures::executor::block_on(git.tree_of(&directory, "HEAD")))
            .join()
            .map_err(|_| "reading the merged tree panicked".to_string())?
            .map_err(|error| format!("reading the merged tree: {error}"))
    })
}

/// Makes the `land-group` built-in choose each leaf's checks from its project (see the module
/// documentation).
pub fn install(cx: &mut App) {
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => {
            log::warn!("checks: no git for the checks of group landings: {error}");
            return;
        }
    };
    let (sender, mut requests) = mpsc::unbounded::<(String, oneshot::Sender<Choice>)>();
    cx.spawn(async move |cx| {
        while let Some((task, reply)) = requests.next().await {
            let repo = cx.update(|cx| project_of(&task, cx));
            let git = git.clone();
            cx.spawn(async move |_| {
                let choice = match repo {
                    Some(repo) => choose(&repo, git).await,
                    None => Err(format!("the project of task {task} is not open here")),
                };
                reply.send(choice).ok();
            })
            .detach();
        }
    })
    .detach();
    let source: ChecksSource = Arc::new(move |task| {
        let sender = sender.clone();
        async move {
            let (reply, answer) = oneshot::channel();
            sender
                .unbounded_send((task, reply))
                .map_err(|_| "the checks of group landings are not running".to_string())?;
            answer
                .await
                .map_err(|_| "the checks of group landings stopped".to_string())?
        }
        .boxed()
    });
    EngineExtensions::update(cx, |extensions| extensions.wiring.clone()).set_checks_source(source);
}

/// The open project repository of the task `task`.
fn project_of(task: &str, cx: &App) -> Option<ProjectRepo> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let task = tree.task_by_id(task)?;
    bongos_work::project_repo_of(task, cx)
}

/// The checks master of `repo` declares: its verified commit, else the one shown.
async fn choose(repo: &ProjectRepo, git: Git) -> Choice {
    let master = match repo
        .verified_commit()
        .map_err(|error| format!("{error:#}"))?
    {
        Some(commit) => commit.0,
        None => {
            repo.shown_commit()
                .await
                .map_err(|error| format!("reading master: {error:#}"))?
                .0
        }
    };
    let pin = Pin::materialize(repo, &master)
        .await
        .map_err(|error| format!("pinning master's definitions: {error:#}"))?;
    let text = match std::fs::read_to_string(pin.definitions().join(PROJECT_FILE)) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(format!("reading master's {PROJECT_FILE}: {error}")),
    };
    let decls = landing_check_decls(&text)?;
    Ok(checks_for(
        decls,
        master,
        repo.location().id.clone(),
        git_tree_of(git),
    ))
}
