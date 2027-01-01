//! `project remove <project id or folder> [--delete-repository] [--delete-files] [--discard]
//! [--yes]`: removes a registered project from this machine, as the app's remove does.
//!
//! The command resolves its argument against the machine's record of projects, refuses while a
//! writer is live, prints the listing of what the remove deletes, keeps and loses, asks
//! `Remove? [y/N]` when stdin and stderr are both terminals (`--yes` skips the question; with no
//! terminal and no `--yes` it changes nothing), then removes. Exit codes: 0 removed, 1 refused or
//! cancelled, 2 usage, 3 a partial failure (the entry is kept).
//!
//! The core, [`run`], takes its streams, the terminal flag and the writer query as arguments, so
//! it needs no subprocess to test. Only the approvals and the inbox are registered as sources of
//! records; no activity source is, because this program runs no lanes or workflows, so the
//! writer and host checks are the only guard against running work.

use std::io::{BufRead, IsTerminal as _, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use bongos_engine_cli::lanes_cli::{ProjectRef, WriterInfo};
use bongos_project_repo::{
    Git, Location, RemoveFacts, RemoveRequest, RepositoryLocations, StateStore, execute_removal,
    plan_removal, render_listing, render_report,
};
use futures::executor::block_on;

const COMMAND: &str = "bongos-headless project remove";
const USAGE: &str = "usage: bongos-headless project remove <project id or folder> \
                     [--delete-repository] [--delete-files] [--discard] [--yes]";

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    target: String,
    delete_repository: bool,
    delete_files: bool,
    discard: bool,
    yes: bool,
}

/// What `args` (without the program name) ask for: `None` when they are not `project remove`,
/// else the request or the usage problem.
pub(crate) fn parse(args: &[String]) -> Option<Result<Request, String>> {
    let [project, word, rest @ ..] = args else {
        return None;
    };
    if project != "project" || word != "remove" {
        return None;
    }
    let mut request = Request {
        target: String::new(),
        delete_repository: false,
        delete_files: false,
        discard: false,
        yes: false,
    };
    let mut named = false;
    for argument in rest {
        match argument.as_str() {
            "--delete-repository" => request.delete_repository = true,
            "--delete-files" => request.delete_files = true,
            "--discard" => request.discard = true,
            "--yes" => request.yes = true,
            flag if flag.starts_with('-') && flag != "-" => {
                return Some(Err(format!("unknown option `{flag}`")));
            }
            target => {
                if named {
                    return Some(Err(format!("more than one project given (`{target}`)")));
                }
                named = true;
                request.target = target.to_string();
            }
        }
    }
    if !named {
        return Some(Err(
            "name the project to remove, by id or folder".to_string()
        ));
    }
    Some(Ok(request))
}

/// Who holds a project's writer, as this machine knows it.
pub(crate) trait Writers {
    fn writer(&self, project: &ProjectRef) -> Option<WriterInfo>;
}

/// The writer as `Env::writer` of the lanes' words finds it.
struct EnvWriters;

#[cfg(unix)]
impl Writers for EnvWriters {
    fn writer(&self, project: &ProjectRef) -> Option<WriterInfo> {
        use bongos_engine_cli::lanes_cli::{RealEnv, Writer as _};
        RealEnv {
            program: PathBuf::new(),
            bongos_version: String::new(),
        }
        .writer(project)
    }
}

#[cfg(not(unix))]
impl Writers for EnvWriters {
    fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
        None
    }
}

/// The streams and terminal state a run uses.
pub(crate) struct Streams<'a> {
    pub input: &'a mut dyn BufRead,
    pub out: &'a mut dyn Write,
    pub err: &'a mut dyn Write,
    /// Stdin and stderr are both terminals, so the question can be asked.
    pub is_terminal: bool,
}

/// Runs `project remove` and returns its exit code.
pub(crate) fn run(
    request: &Request,
    mut facts: RemoveFacts,
    writers: &dyn Writers,
    cwd: &Path,
    io: Streams<'_>,
) -> u8 {
    let Streams {
        input,
        out,
        err,
        is_terminal,
    } = io;
    let location = match resolve(&request.target, facts.locations.locations(), cwd) {
        Ok(location) => location,
        Err(message) => {
            let _ = writeln!(err, "{COMMAND}: {message}");
            return 1;
        }
    };
    let project = ProjectRef {
        id: location.id.clone(),
        name: location.folder.file_name().map_or_else(
            || location.id.clone(),
            |name| name.to_string_lossy().into_owned(),
        ),
        folder: location.folder.clone(),
        state: location.state.clone(),
        checkout: None,
    };
    if let Some(writer) = writers.writer(&project) {
        let holder = if writer.window {
            "a bongos window"
        } else {
            "an engine host"
        };
        let _ = writeln!(
            err,
            "{COMMAND}: {} is in use: {holder} (pid {}) holds its writer; close it first",
            location.id, writer.pid
        );
        return 1;
    }
    let remove = RemoveRequest {
        project_id: location.id.clone(),
        delete_repository: request.delete_repository,
        delete_files: request.delete_files,
        discard: request.discard,
    };
    let plan = match block_on(plan_removal(&remove, &facts)) {
        Ok(plan) => plan,
        Err(error) => {
            let _ = writeln!(err, "{COMMAND}: {error}");
            return 1;
        }
    };
    let _ = write!(out, "{}", render_listing(&plan));
    let _ = out.flush();
    if plan
        .refusals
        .iter()
        .any(|refusal| !(refusal.overridable() && request.discard))
    {
        let _ = writeln!(err, "{COMMAND}: refused; nothing was removed");
        return 1;
    }
    if !request.yes {
        if !is_terminal {
            let _ = writeln!(err, "no terminal to confirm on; add --yes");
            return 1;
        }
        let _ = write!(err, "Remove? [y/N] ");
        let _ = err.flush();
        let mut answer = String::new();
        // A failed read is a cancel.
        let confirmed = input.read_line(&mut answer).is_ok()
            && matches!(answer.trim().to_lowercase().as_str(), "y" | "yes");
        if !confirmed {
            let _ = writeln!(err, "Cancelled; nothing was removed");
            return 1;
        }
    }
    let report = block_on(execute_removal(&remove, &plan, &mut facts));
    let _ = write!(out, "{}", render_report(&plan.title, &report));
    let _ = out.flush();
    if report.removed && report.not_deleted.is_empty() && report.error.is_none() {
        0
    } else {
        3
    }
}

/// The project `named` is the id or folder of, by the rules of the lanes' project selection
/// (without names).
fn resolve<'a>(named: &str, locations: &'a [Location], cwd: &Path) -> Result<&'a Location, String> {
    let as_path = cwd.join(named);
    let matches: Vec<&Location> = locations
        .iter()
        .filter(|location| {
            location.id == named
                || location.folder == as_path
                || location.folder == Path::new(named)
        })
        .collect();
    let list = |locations: &[&Location]| {
        if locations.is_empty() {
            "none".to_string()
        } else {
            let lines: Vec<String> = locations
                .iter()
                .map(|location| format!("  {} ({})", location.id, location.folder.display()))
                .collect();
            format!("\n{}", lines.join("\n"))
        }
    };
    match matches.as_slice() {
        [location] => Ok(location),
        [] => Err(format!(
            "no project {named}; projects on this machine: {}",
            list(&locations.iter().collect::<Vec<_>>())
        )),
        several => Err(format!(
            "{named} names several projects; use an id:{}",
            list(several)
        )),
    }
}

/// Runs `project remove` when `args` ask for it and returns its exit code; `None` otherwise.
pub(crate) fn run_if_invoked(args: &[String]) -> Option<ExitCode> {
    let request = match parse(args)? {
        Ok(request) => request,
        Err(problem) => {
            eprintln!("{COMMAND}: {problem}\n{USAGE}");
            return Some(ExitCode::from(2));
        }
    };
    if let Some(dir) = bongos_server_model::data_dir_override(None) {
        paths::set_custom_data_dir(&dir);
    }
    let locations = match RepositoryLocations::load(RepositoryLocations::default_path()) {
        Ok(locations) => locations,
        Err(error) => {
            eprintln!("{COMMAND}: {error}");
            return Some(ExitCode::from(1));
        }
    };
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => {
            eprintln!("{COMMAND}: {error}");
            return Some(ExitCode::from(1));
        }
    };
    let hooks = Arc::new(bongos_project_repo::ProjectHooks::new());
    bongos_approvals::project_sources::init(paths::data_dir(), &hooks);
    // Without a home directory there is no inbox to find, and a relative path would name the
    // wrong one, so the inbox source is left out.
    if let Some(home) = dirs::home_dir() {
        bongos_inbox_engine::project_sources::init(
            bongos_inbox_engine::InboxDirs::new(&home.join(".bongos")),
            task_of_project(locations.path().to_path_buf()),
            &hooks,
        );
    }
    let facts = RemoveFacts::machine(locations, git, hooks);
    let cwd = std::env::current_dir().unwrap_or_default();
    let stdin = std::io::stdin();
    let is_terminal = stdin.is_terminal() && std::io::stderr().is_terminal();
    let mut input = stdin.lock();
    let mut out = std::io::stdout();
    let mut err = std::io::stderr();
    let code = run(
        &request,
        facts,
        &EnvWriters,
        &cwd,
        Streams {
            input: &mut input,
            out: &mut out,
            err: &mut err,
            is_terminal,
        },
    );
    Some(ExitCode::from(code))
}

/// Whether a task belongs to a project, read from the project's state store without a window:
/// the task has a state row there.
fn task_of_project(record: PathBuf) -> bongos_inbox_engine::project_sources::TaskOfProject {
    Arc::new(move |project_id: &str, task_id: &str| {
        let Ok(locations) = RepositoryLocations::load(&record) else {
            return false;
        };
        let Some(location) = locations.location(project_id) else {
            return false;
        };
        // The removal renames the state folder to its tombstone before the records are read, so
        // a task is looked up there once the live folder is gone.
        let Ok(reader) = StateStore::open_reader(location).or_else(|_| {
            let mut renamed = location.clone();
            renamed.state = bongos_project_repo_model::removal::tombstone_of(&location.state);
            StateStore::open_reader(&renamed)
        }) else {
            return false;
        };
        reader
            .read(|read| read.task(task_id))
            .is_ok_and(|task| task.is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_project_repo::{Identity, LOCATIONS_FILE, MAIN_BRANCH, MachineRecordSource};

    const PROJECT_TOML: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

    struct NoWriter;
    impl Writers for NoWriter {
        fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
            None
        }
    }

    struct LiveWriter;
    impl Writers for LiveWriter {
        fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
            Some(WriterInfo {
                pid: 4242,
                window: false,
                socket: None,
            })
        }
    }

    /// A record source that cannot forget.
    struct Stuck;
    impl MachineRecordSource for Stuck {
        fn name(&self) -> &str {
            "stuck"
        }
        fn count(&self, _project_id: &str) -> Vec<(String, usize)> {
            Vec::new()
        }
        fn paths(&self, _project_id: &str) -> Vec<PathBuf> {
            Vec::new()
        }
        fn forget(&self, _project_id: &str) -> anyhow::Result<()> {
            anyhow::bail!("the stuck source cannot forget")
        }
    }

    struct World {
        _dir: tempfile::TempDir,
        record: PathBuf,
        location: Location,
    }

    impl World {
        /// A project with a real repository (when `with_repository`) recorded in a record of
        /// its own.
        fn new(with_repository: bool) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            let folder = root.join("project");
            let location = Location {
                id: "project-1".to_string(),
                repository: folder.join("repository"),
                working_copies: folder.join("working-copies"),
                files: folder.join("files"),
                state: folder.join("state"),
                folder,
                remote: None,
                converted_from: None,
            };
            std::fs::create_dir_all(&location.state).unwrap();
            std::fs::create_dir_all(&location.working_copies).unwrap();
            std::fs::create_dir_all(&location.files).unwrap();
            std::fs::write(location.files.join("notes.md"), "notes").unwrap();
            if with_repository {
                let definitions = location.repository.join("definitions");
                std::fs::create_dir_all(&definitions).unwrap();
                std::fs::write(definitions.join("project.toml"), PROJECT_TOML).unwrap();
                let git = git();
                block_on(async {
                    git.init_repo(&location.repository, MAIN_BRANCH)
                        .await
                        .unwrap();
                    git.commit_all(&location.repository, "create", &Identity::default())
                        .await
                        .unwrap();
                });
            }
            let record = root.join("config").join(LOCATIONS_FILE);
            RepositoryLocations::load(&record)
                .unwrap()
                .record(location.clone())
                .unwrap();
            World {
                _dir: dir,
                record,
                location,
            }
        }

        fn facts(&self) -> RemoveFacts {
            let mut facts = RemoveFacts::machine(
                RepositoryLocations::load(&self.record).unwrap(),
                git(),
                Arc::new(bongos_project_repo::ProjectHooks::new()),
            );
            facts.activity = Vec::new();
            facts.records = Vec::new();
            facts.protected = Vec::new();
            facts
        }

        fn registered(&self) -> bool {
            RepositoryLocations::load(&self.record)
                .unwrap()
                .location(&self.location.id)
                .is_some()
        }
    }

    fn git() -> Git {
        Git::locate().expect("git is installed").isolated()
    }

    fn request(target: &str, flags: &[&str]) -> Request {
        let mut args = vec![
            "project".to_string(),
            "remove".to_string(),
            target.to_string(),
        ];
        args.extend(flags.iter().map(|flag| flag.to_string()));
        parse(&args).unwrap().unwrap()
    }

    struct Ran {
        code: u8,
        out: String,
        err: String,
    }

    fn go(
        facts: RemoveFacts,
        request: &Request,
        writers: &dyn Writers,
        cwd: &Path,
        terminal: Option<&str>,
    ) -> Ran {
        let mut input = std::io::Cursor::new(terminal.unwrap_or("").as_bytes().to_vec());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            request,
            facts,
            writers,
            cwd,
            Streams {
                input: &mut input,
                out: &mut out,
                err: &mut err,
                is_terminal: terminal.is_some(),
            },
        );
        Ran {
            code,
            out: String::from_utf8(out).unwrap(),
            err: String::from_utf8(err).unwrap(),
        }
    }

    #[test]
    fn an_id_and_a_folder_both_resolve() {
        let world = World::new(false);
        let locations = RepositoryLocations::load(&world.record).unwrap();
        let cwd = world.location.folder.parent().unwrap().to_path_buf();
        // The id, the folder's full path and a path relative to the current directory.
        for target in [
            "project-1",
            "project",
            world.location.folder.to_str().unwrap(),
        ] {
            let found = resolve(target, locations.locations(), &cwd);
            assert_eq!(found.unwrap().id, "project-1");
        }
        let missing = resolve("other", locations.locations(), &cwd).unwrap_err();
        assert!(missing.contains("project-1"), "{missing}");
    }

    #[test]
    fn no_record_prints_none_and_exits_one() {
        let dir = tempfile::tempdir().unwrap();
        let record = dir.path().join("config").join(LOCATIONS_FILE);
        let facts = RemoveFacts::machine(
            RepositoryLocations::load(&record).unwrap(),
            git(),
            Arc::new(bongos_project_repo::ProjectHooks::new()),
        );
        let mut input = std::io::Cursor::new(Vec::new());
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let code = run(
            &request("project-1", &["--yes"]),
            facts,
            &NoWriter,
            dir.path(),
            Streams {
                input: &mut input,
                out: &mut out,
                err: &mut err,
                is_terminal: false,
            },
        );
        assert_eq!(code, 1);
        let err = String::from_utf8(err).unwrap();
        assert!(
            err.contains("no project project-1; projects on this machine: none"),
            "{err}"
        );
    }

    #[test]
    fn no_terminal_and_no_yes_exits_one_and_changes_nothing() {
        let world = World::new(false);
        let ran = go(
            world.facts(),
            &request("project-1", &[]),
            &NoWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(ran.code, 1, "{}", ran.err);
        assert!(
            ran.err.contains("no terminal to confirm on; add --yes"),
            "{}",
            ran.err
        );
        assert!(world.registered());
        assert!(world.location.state.is_dir());
        assert!(world.location.files.join("notes.md").is_file());
    }

    #[test]
    fn a_terminal_answer_decides() {
        let world = World::new(false);
        let no = go(
            world.facts(),
            &request("project-1", &[]),
            &NoWriter,
            Path::new("/"),
            Some("n\n"),
        );
        assert_eq!(no.code, 1);
        assert!(world.registered());
        let yes = go(
            world.facts(),
            &request("project-1", &[]),
            &NoWriter,
            Path::new("/"),
            Some("y\n"),
        );
        assert_eq!(yes.code, 0, "{}{}", yes.out, yes.err);
        assert!(yes.err.contains("Remove? [y/N]"));
        assert!(!world.registered());
    }

    #[test]
    fn yes_removes_and_prints_what_was_kept() {
        let world = World::new(false);
        let ran = go(
            world.facts(),
            &request("project-1", &["--yes"]),
            &NoWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(ran.code, 0, "{}{}", ran.out, ran.err);
        assert!(ran.out.contains("Removed project "), "{}", ran.out);
        assert!(
            ran.out
                .contains(&format!("Kept: {}", world.location.files.display())),
            "{}",
            ran.out
        );
        assert!(!world.registered());
        assert!(world.location.files.join("notes.md").is_file());
        assert!(!world.location.state.exists());
    }

    #[test]
    fn yes_deletes_the_inbox_items_of_the_projects_tasks_only() {
        let world = World::new(false);
        let writer = StateStore::open_writer_with_hooks(
            &world.location,
            &bongos_project_repo::StateApplyHooks::new(),
        )
        .unwrap();
        writer
            .transact(|tx| tx.set_task("mine", Default::default()))
            .unwrap();
        writer.release();
        drop(writer);

        let inbox = world.location.folder.parent().unwrap().join("inbox");
        for folder in ["tmp", "new", "cur", "archive"] {
            std::fs::create_dir_all(inbox.join(folder)).unwrap();
        }
        let item = |name: &str, target: &str| {
            let path = inbox.join("new").join(name);
            std::fs::write(
                &path,
                format!(
                    "---\ninbox-version: 1\nkind: note\ncreated: 2026-12-01T00:00:00Z\n\
                     source: test\nsummary: s\nactions: []\ntarget: {target}\n---\nbody\n"
                ),
            )
            .unwrap();
            path
        };
        let ours = item("20261201T000000Z-test-00000001.md", "task:mine");
        let other = item("20261201T000000Z-test-00000002.md", "task:elsewhere");

        let mut facts = world.facts();
        facts.records = vec![Arc::new(
            bongos_inbox_engine::project_sources::InboxRecords::new(
                bongos_inbox_engine::InboxDirs::at(inbox.clone()),
                task_of_project(world.record),
            ),
        )];
        let ran = go(
            facts,
            &request("project-1", &["--yes"]),
            &NoWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(ran.code, 0, "{}{}", ran.out, ran.err);
        assert!(!ours.exists(), "{}", ran.out);
        assert!(other.is_file());
    }

    #[test]
    fn a_live_writer_refuses() {
        let world = World::new(false);
        let ran = go(
            world.facts(),
            &request("project-1", &["--yes"]),
            &LiveWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(ran.code, 1);
        assert!(ran.err.contains("pid 4242"), "{}", ran.err);
        assert!(world.registered());
        assert!(world.location.state.is_dir());
    }

    #[test]
    fn an_unlanded_copy_refuses_and_discard_removes_it_listing_it_as_lost() {
        let world = World::new(true);
        let copy = world.location.working_copies.join("fix");
        block_on(git().worktree_add(&world.location.repository, &copy, "work/fix", "main"))
            .unwrap();
        std::fs::write(copy.join("draft.txt"), "draft").unwrap();

        let refused = go(
            world.facts(),
            &request("project-1", &["--yes"]),
            &NoWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(refused.code, 1, "{}{}", refused.out, refused.err);
        assert!(world.registered());
        assert!(copy.join("draft.txt").is_file());

        let discarded = go(
            world.facts(),
            &request("project-1", &["--yes", "--discard"]),
            &NoWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(discarded.code, 0, "{}{}", discarded.out, discarded.err);
        assert!(discarded.out.contains("Lost:"), "{}", discarded.out);
        assert!(
            discarded.out.contains("working copy fix"),
            "{}",
            discarded.out
        );
        assert!(!world.registered());
        assert!(!copy.exists());
    }

    #[test]
    fn a_stale_entry_is_forgotten_with_the_missing_parts_listed() {
        let world = World::new(false);
        std::fs::remove_dir_all(&world.location.folder).unwrap();
        let ran = go(
            world.facts(),
            &request("project-1", &["--yes"]),
            &NoWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(ran.code, 0, "{}{}", ran.out, ran.err);
        assert!(ran.out.contains("already missing"), "{}", ran.out);
        assert!(!world.registered());
    }

    #[test]
    fn a_partial_failure_exits_three_and_keeps_the_entry() {
        let world = World::new(false);
        let mut facts = world.facts();
        let records: Vec<Arc<dyn MachineRecordSource>> = vec![Arc::new(Stuck)];
        facts.records = records;
        let ran = go(
            facts,
            &request("project-1", &["--yes"]),
            &NoWriter,
            Path::new("/"),
            None,
        );
        assert_eq!(ran.code, 3, "{}{}", ran.out, ran.err);
        assert!(ran.out.contains("Remove did not finish."), "{}", ran.out);
        assert!(world.registered());
    }

    #[test]
    fn only_project_remove_is_taken_and_other_project_words_pass() {
        let words = |args: &[&str]| args.iter().map(|word| word.to_string()).collect::<Vec<_>>();
        assert!(parse(&words(&["project", "hand-over"])).is_none());
        assert!(parse(&words(&["project", "check"])).is_none());
        assert!(parse(&words(&["lanes"])).is_none());
        assert!(parse(&words(&["project", "remove"])).unwrap().is_err());
        assert!(
            parse(&words(&["project", "remove", "a", "--nope"]))
                .unwrap()
                .is_err()
        );
    }
}
