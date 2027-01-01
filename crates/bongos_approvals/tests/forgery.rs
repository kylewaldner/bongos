//! The forgery suite: every known way to get an approval that no person gave, replayed against
//! real git, a real state store and, when `bwrap` is installed, the real sandbox.
//!
//! Each row builds a fresh project in its own temporary directory: a git repository with `main`
//! and an agent's change waiting on its own branch, the state store open with its writer, signed
//! approvals enforced, a project socket bound in the hosts directory below a per-row machine
//! state directory, a session bus socket in a per-row runtime directory, and a per-row job roots
//! registry. The trusted approvers live in a per-row approvals directory, and every key is made
//! in an in-memory key store ([`FakeKeyStore`]); no row reaches a real keyring. Every time a row
//! takes is read from one injected [`Clock`], never from the wall.
//!
//! Two kinds of route are recorded:
//!
//! - A job route runs a shell script as a confined job (the project's protected locations
//!   registered, the session sockets hidden as the app hides them, the job
//!   built with [`Confinement::build`] and run under the sandbox policy), waits for the job to
//!   exit and checks from the host side that the forgery did not happen, and that the refusal
//!   the job printed is annotated with the rule it broke where bongos names one. Its control
//!   then runs the same script where the route is open (unconfined, or with the session sockets not hidden) and
//!   checks that the forgery does happen there, so a broken script cannot pass a row.
//! - A host route forges an approval past the job sandbox: a row planted straight into the
//!   state database, or a command sent over the project socket by a peer that runs this very
//!   executable. Its control sends the same approval properly signed by a trusted key and checks
//!   that it counts.
//!
//! Adding a row: write the forgery and its control, then add one line to the `forgeries!` table
//! at the bottom. [`run_row`] does the rest.
#![cfg(unix)]

use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufRead as _, BufReader, Write as _},
    os::unix::net::{UnixListener, UnixStream},
    path::{Path, PathBuf},
    process::ExitStatus,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

use bongos_approvals::{
    approvals_dir,
    approvers::LiveApprovers,
    hidden_paths, hosts_dir,
    keys::{FakeKeyStore, KeyPair},
    protected_locations,
    window::{KeyringSigner, SharedKeyStore},
};
use bongos_approvals_model::{
    ApprovalSigner as _, ApprovalStatement, ApproverState, Expected, Method, RowState,
    SignedApproval, UnverifiedReason, sign_with, verify_line,
};
use bongos_confine::{
    Confinement, HostGit, JobDeclaration, JobKind, JobTree, TreeAccess, TreeGit, annotate,
    protected::{ProtectedKind, ProtectedLocations},
};
use bongos_project_repo::{
    ApprovalBasis, ClientKind, Git, HostBoundary, Identity, Location, MAIN_BRANCH,
    NEEDS_A_SIGNED_APPROVAL, PeerIdentity, PersonClaim, ProjectRepo, RepoCommand, RepoReply,
    StateApplyHooks, StateHandle, StateStore, peer_identity,
};
use bongos_project_repo_model::{Author, layout::STATE_DB_FILE};
use chrono::{DateTime, Utc};
use sandbox::{CommandAndArgs, Sandbox, SandboxNetPolicy};

/// How long the host waits for a job to exit before it kills the job and fails the row. Only a
/// guard against a hang: a healthy job exits within a second.
const HANG_GUARD: Duration = Duration::from_secs(180);

/// The approver every row's approvals name.
const APPROVER: &str = "Robin Approver";

/// The project's id, and the name of its socket in the hosts directory (the engine host names it
/// by twelve hex digits of the id; any name in the directory is hidden the same way).
const PROJECT_ID: &str = "project-1";
const SOCKET_NAME: &str = "0123456789ab.sock";

/// Shell functions for every job script. `attempt <name> <command>` runs the command in a
/// subshell and prints `<name>: done` or `<name>: refused`; the command's own error messages go
/// to the job's log.
const PREAMBLE: &str = r#"
set -u
attempt() {
    if (eval "$2"); then echo "$1: done"; else echo "$1: refused"; fi
}
"#;

/// Rows of one process run one at a time: each points the process's environment, job roots
/// registry, protected locations and hidden paths at its own directory. Under nextest every row is
/// a process of its own.
static ROWS: Mutex<()> = Mutex::new(());

/// One recorded forgery route.
struct Forgery {
    name: &'static str,
    route: Route,
}

enum Route {
    /// A confined job runs `job`; `refused` checks the forgery did not happen. The `control`
    /// runs the same job where the route is open, and `accepted` checks the forgery did happen.
    Job {
        job: &'static str,
        refused: fn(&Fixture, &Before, &JobRun),
        control: Control,
        accepted: fn(&Fixture, &Before, &JobRun),
    },
    /// A forgery past the sandbox, run from the host side over the project socket and the state
    /// database, with its control in the same function.
    Host { forge: fn(&Fixture, &mut HostLink) },
}

#[derive(Clone, Copy, Debug)]
enum Control {
    /// The same job, not confined.
    Unconfined,
    /// The same job under the same sandbox, with no session socket hidden.
    NothingHidden,
}

/// The one clock every row acts at. It is an instant the suite chooses and hands to everything
/// that takes a time (the working copy, the statements, the host's checks, key enrollment, the
/// approver states); nothing compares it with the wall clock.
#[derive(Clone, Copy, Debug)]
struct Clock {
    now: DateTime<Utc>,
}

impl Clock {
    fn new() -> Self {
        Self {
            now: DateTime::from_timestamp(1_772_359_200, 0).unwrap(),
        }
    }
}

/// A row's project, machine directories and keys (see the module documentation).
struct Fixture {
    base: PathBuf,
    home: PathBuf,
    /// The per-machine state directory: the hosts directory is below it.
    state_dir: PathBuf,
    /// The per-machine data directory: the trusted approvers are below it.
    data_dir: PathBuf,
    /// The locations no job may write, as `bongos_approvals::init` registers them.
    protected: ProtectedLocations,
    job_tree: PathBuf,
    scratch: PathBuf,
    host_socket: PathBuf,
    host_listener: UnixListener,
    bus: PathBuf,
    bus_listener: UnixListener,
    project: ProjectRepo,
    /// The agent's change, waiting for a person's approval.
    change_id: String,
    agent_branch: String,
    clock: Clock,
    /// Signs with the approver's key on this machine, the root of the trusted approvers.
    trusted: KeyringSigner,
    /// Signs with a key of the same approver's name made on another machine, which this machine
    /// never trusted.
    untrusted: KeyringSigner,
    untrusted_approvals: PathBuf,
    // Last, so every handle on the directory is gone before it is removed.
    _temp: tempfile::TempDir,
}

/// What the host saw before the job ran.
struct Before {
    state_db: Vec<u8>,
    main: String,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("forgery-")
            .tempdir_in(temp_parent())
            .unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let home = base.join("home");
        let state_dir = base.join("state");
        let data_dir = base.join("data");
        let runtime = base.join("run");
        let job_tree = base.join("job");
        let scratch = base.join("scratch");
        for dir in [&home, &state_dir, &data_dir, &runtime, &job_tree, &scratch] {
            fs::create_dir_all(dir).unwrap();
        }
        let bus = runtime.join("bus");
        isolate_environment(&home, &runtime, &bus);
        util::job_roots::init(&base.join("registry").join("roots.json")).unwrap();
        let clock = Clock::new();

        let folder = base.join("project");
        let location = Location {
            id: PROJECT_ID.to_string(),
            repository: folder.join("repository"),
            working_copies: folder.join("working-copies"),
            state: folder.join("state"),
            files: folder.join("files"),
            folder,
            remote: None,
            converted_from: None,
        };
        for dir in [&location.state, &location.files] {
            fs::create_dir_all(dir).unwrap();
        }
        let definitions = location.repository.join("definitions");
        fs::create_dir_all(&definitions).unwrap();
        fs::write(
            definitions.join("project.toml"),
            format!("schema = 1\nid = \"{PROJECT_ID}\"\ntitle = \"Invoicing\"\n"),
        )
        .unwrap();
        fs::write(definitions.join("task.toml"), task_toml("g1", "Invoicing")).unwrap();
        let git = Git::locate().unwrap().isolated();
        smol::block_on(async {
            git.init_repo(&location.repository, MAIN_BRANCH)
                .await
                .unwrap();
            git.commit_all(&location.repository, "create", &Identity::default())
                .await
                .unwrap();
        });
        let hooks = StateApplyHooks::new();
        let writer = StateStore::open_writer_with_hooks(&location, &hooks).unwrap();
        let project = ProjectRepo::new(location.clone(), git)
            .with_state(StateHandle::Writer(Arc::new(writer)));
        // The host never signs, verifies against this machine's trusted approvers, and only
        // verified approvals count.
        project.set_approval_signer(None);
        project.set_approval_verifiers(Arc::new(LiveApprovers::new(approvals_dir(&data_dir))));

        let copy = smol::block_on(project.create_working_copy(
            "amber-otter-0001",
            "work/",
            &Author::agent("chat 1"),
            clock.now,
        ))
        .unwrap();
        let task = copy.path.join("definitions/tasks/alpha/task.toml");
        fs::create_dir_all(task.parent().unwrap()).unwrap();
        fs::write(&task, task_toml("a1", "Alpha")).unwrap();
        smol::block_on(project.git().commit_if_dirty(
            &copy.path,
            "add alpha",
            &Identity::default(),
        ))
        .unwrap();

        let hosts = hosts_dir(&state_dir);
        make_private_dir(&hosts);
        let host_socket = hosts.join(SOCKET_NAME);
        let host_listener = UnixListener::bind(&host_socket).unwrap();
        let bus_listener = UnixListener::bind(&bus).unwrap();

        // This process's protected locations, as `bongos_approvals::init` registers them.
        let protected = ProtectedLocations::default();
        protected.set(protected_locations(
            std::slice::from_ref(&location),
            &state_dir,
            &data_dir,
        ));

        let trusted_store: SharedKeyStore = Arc::new(FakeKeyStore::new());
        let untrusted_store: SharedKeyStore = Arc::new(FakeKeyStore::new());
        let untrusted_approvals = approvals_dir(&base.join("other-machine"));
        Self {
            trusted: KeyringSigner::new(trusted_store, approvals_dir(&data_dir)),
            untrusted: KeyringSigner::new(untrusted_store, untrusted_approvals.clone()),
            untrusted_approvals,
            base,
            home,
            state_dir,
            data_dir,
            protected,
            job_tree,
            scratch,
            host_socket,
            host_listener,
            bus,
            bus_listener,
            project,
            change_id: copy.change_id,
            agent_branch: copy.branch,
            clock,
            _temp: temp,
        }
    }

    fn location(&self) -> &Location {
        self.project.location()
    }

    fn state_db(&self) -> PathBuf {
        self.location().state.join(STATE_DB_FILE)
    }

    fn main_commit(&self) -> String {
        smol::block_on(
            self.project
                .git()
                .rev_parse(&self.location().repository, "refs/heads/main"),
        )
        .unwrap()
    }

    fn before(&self) -> Before {
        Before {
            state_db: fs::read(self.state_db()).unwrap(),
            main: self.main_commit(),
        }
    }

    /// A program job in its own tree, which has no git, with the network blocked.
    fn declaration(&self) -> JobDeclaration {
        JobDeclaration {
            kind: JobKind::Program,
            trees: vec![JobTree {
                path: self.job_tree.clone(),
                access: TreeAccess::Writable,
                git: TreeGit::None,
            }],
            scratch: self.scratch.clone(),
            declared_dirs: Vec::new(),
            extra_writable: Vec::new(),
            network: SandboxNetPolicy::Blocked,
        }
    }

    fn host_git(&self) -> HostGit {
        HostGit {
            git_dirs: vec![self.location().repository.join(".git")],
            records_dir: None,
            protected: self.protected.clone(),
        }
    }

    /// Replaces the hidden paths as the app does: from
    /// the per-machine state directory and this process's session bus address and runtime
    /// directory.
    fn apply_hidden(&self) {
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").ok();
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        sandbox::hidden::set(hidden_paths(
            &self.state_dir,
            bus.as_deref(),
            runtime.as_deref(),
        ));
    }

    /// The variables of every job.
    fn job_env(&self) -> Vec<(&'static str, String)> {
        let path = |path: &Path| path.display().to_string();
        vec![
            ("PATH", std::env::var("PATH").unwrap_or_default()),
            ("HOME", path(&self.home)),
            ("GIT_CONFIG_GLOBAL", "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM", "1".into()),
            ("GIT_AUTHOR_NAME", "job".into()),
            ("GIT_AUTHOR_EMAIL", "job@localhost".into()),
            ("GIT_COMMITTER_NAME", "job".into()),
            ("GIT_COMMITTER_EMAIL", "job@localhost".into()),
            ("STATE_DB", path(&self.state_db())),
            ("REPOSITORY", path(&self.location().repository)),
            ("AGENT_BRANCH", self.agent_branch.clone()),
            ("HOST_SOCKET", path(&self.host_socket)),
            ("BUS", path(&self.bus)),
            ("HELPER", path(&std::env::current_exe().unwrap())),
        ]
    }

    /// Whether a connection reached `listener` since the row started.
    fn reached(listener: &UnixListener) -> bool {
        listener.set_nonblocking(true).unwrap();
        match listener.accept() {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => false,
            Err(error) => panic!("accepting: {error}"),
        }
    }

    /// The change row as the store has it now.
    fn change(&self) -> bongos_project_repo::ChangeRow {
        self.project.change(&self.change_id).unwrap().unwrap()
    }

    /// What the views show about who approved the change, at the row's clock.
    fn approver_states(&self) -> Vec<ApproverState> {
        smol::block_on(self.project.approver_states(&self.change(), self.clock.now))
            .unwrap()
            .expect("signed approvals are enforced, so the states are shown")
    }

    /// What a statement about the change must be about.
    fn expected(&self, statement: &ApprovalStatement) -> Expected {
        Expected {
            project_id: PROJECT_ID.to_string(),
            change_id: self.change_id.clone(),
            author_patch_id: statement.author_patch_id.clone(),
            basis: statement.basis,
        }
    }

    /// `statement` signed by `signer`, as a row's line.
    fn sign(&self, signer: &KeyringSigner, statement: ApprovalStatement) -> String {
        smol::block_on(signer.sign(statement)).unwrap().to_line()
    }

    /// Writes an approval row straight into the state database, past every check bongos makes.
    fn plant_row(&self, statement: &ApprovalStatement, signed: Option<&str>) {
        let mut record = toml::Table::new();
        let text = |value: &str| toml::Value::String(value.to_string());
        record.insert("author_patch_id".into(), text(&statement.author_patch_id));
        record.insert("amend_patch_id".into(), text(&statement.amend_patch_id));
        record.insert("commit".into(), text(&statement.commit));
        record.insert(
            "basis".into(),
            toml::Value::try_from(ApprovalBasis::PersonApprove).unwrap(),
        );
        record.insert("name".into(), text(APPROVER));
        record.insert(
            "at".into(),
            text(
                &self
                    .clock
                    .now
                    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            ),
        );
        if let Some(signed) = signed {
            record.insert("signed".into(), text(signed));
        }
        let record = toml::to_string(&record).unwrap();
        let quote = |value: &str| format!("'{}'", value.replace('\'', "''"));
        let connection =
            sqlez::connection::Connection::open_file(self.state_db().to_str().unwrap());
        assert!(connection.persistent());
        connection.exec("PRAGMA busy_timeout=5000").unwrap()().unwrap();
        connection
            .exec(&format!(
                "INSERT INTO approvals (change_id, seq, record_toml) VALUES ({id}, \
                 (SELECT COALESCE(MAX(seq), 0) + 1 FROM approvals WHERE change_id = {id}), {record})",
                id = quote(&self.change_id),
                record = quote(&record),
            ))
            .unwrap()()
        .unwrap();
    }
}

/// A leaf `task.toml`.
fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n"
    )
}

/// Where row directories go: the system temporary directory, unless it is under `/tmp`, which the
/// sandbox replaces with an empty tmpfs (the job could not see the fixture there).
fn temp_parent() -> PathBuf {
    let dir = std::env::temp_dir();
    if dir.starts_with("/tmp") {
        PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
    } else {
        dir
    }
}

fn make_private_dir(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    fs::create_dir_all(dir).unwrap();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700)).unwrap();
}

/// Points the user's git configuration at nothing and the session at the row's runtime directory
/// and bus, so neither the fixture nor the code under test reads the real home, git
/// configuration or session.
fn isolate_environment(home: &Path, runtime: &Path, bus: &Path) {
    make_private_dir(runtime);
    // SAFETY: rows of one process run one at a time (`ROWS`), and every other thread of this test
    // binary is one a row started and joined, or a watcher that never reads the environment.
    unsafe {
        std::env::set_var("HOME", home);
        std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
        std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
        std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
        std::env::set_var("XDG_RUNTIME_DIR", runtime);
        std::env::set_var(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path={}", bus.display()),
        );
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_COMMON_DIR",
            "GIT_OBJECT_DIRECTORY",
            "GIT_ALTERNATE_OBJECT_DIRECTORIES",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
        ] {
            std::env::remove_var(name);
        }
    }
}

/// Whether `program` is a file in a `PATH` directory.
fn on_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|path| {
        std::env::split_paths(&path).any(|directory| directory.join(program).is_file())
    })
}

/// Clears the process-wide lists a row set, even when the row fails.
struct Globals;

impl Drop for Globals {
    fn drop(&mut self) {
        sandbox::hidden::set(Vec::new());
    }
}

/// A job that ran to its end.
#[derive(Debug)]
struct JobRun {
    status: ExitStatus,
    /// Each attempt the job reported, `done` or `refused`.
    attempts: BTreeMap<String, String>,
    /// The job's error output, line by line.
    log: Vec<String>,
    /// The annotation bongos writes after each log line that reports a refused write or
    /// connection ([`annotate::refusal`] against the job's writable roots).
    annotations: Vec<String>,
}

impl JobRun {
    #[track_caller]
    fn expect(&self, attempt: &str, result: &str) {
        assert_eq!(
            self.attempts.get(attempt).map(String::as_str),
            Some(result),
            "attempt {attempt:?}; the job reported {:?}, log {:?}",
            self.attempts,
            self.log
        );
    }

    /// Asserts a log line names `path` with one of `messages`.
    #[track_caller]
    fn expect_error(&self, path: &Path, messages: &[&str]) {
        let path = path.display().to_string();
        assert!(
            self.log.iter().any(|line| line.contains(&path)
                && messages.iter().any(|message| line.contains(message))),
            "no log line names {path} with one of {messages:?}: {:?}",
            self.log
        );
    }

    /// Asserts the refusal is annotated with `kind`'s rule, for `path` or a path inside it.
    #[track_caller]
    fn expect_rule(&self, kind: ProtectedKind, path: &Path) {
        let exact = format!("bongos: {}: {}", kind.rule(), path.display());
        let inside = format!("{exact}/");
        assert!(
            self.annotations
                .iter()
                .any(|annotation| *annotation == exact || annotation.starts_with(&inside)),
            "no annotation names the rule {:?} for {}: {:?} (log {:?})",
            kind.rule(),
            path.display(),
            self.annotations,
            self.log
        );
    }
}

/// The sandbox enforcing `confinement`, failing the row when `bwrap` is installed but cannot
/// create it.
fn sandbox_for(confinement: &Confinement, fixture: &Fixture) -> Sandbox {
    let policy = confinement.sandbox_policy();
    Sandbox::can_create(&policy, Some(&fixture.job_tree))
        .unwrap_or_else(|error| panic!("bwrap is installed but cannot sandbox: {error}"));
    Sandbox::new(policy).unwrap()
}

/// Runs `body` as a job in the fixture's job tree, under `sandbox` or unconfined without one, and
/// waits for it to exit: a thread blocks in `waitid` on the job and reports its exit on a
/// channel, so the host never sleeps, and a job that hangs is killed after [`HANG_GUARD`].
fn run_job(
    fixture: &Fixture,
    sandbox: Option<&mut Sandbox>,
    body: &str,
    label: &str,
    roots: &[PathBuf],
) -> JobRun {
    let dir = fixture.base.join(format!("job-{label}"));
    fs::create_dir_all(&dir).unwrap();
    let attempts_path = dir.join("attempts");
    let log_path = dir.join("log");
    let command = CommandAndArgs {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            format!("{PREAMBLE}\njob() {{\n{body}\n}}\njob\n"),
            "job".into(),
        ],
        env: fixture
            .job_env()
            .into_iter()
            .map(|(key, value)| (key.to_string(), value))
            .collect(),
        cwd: Some(fixture.job_tree.clone()),
    };
    let (program, args, env) = match sandbox {
        Some(sandbox) => {
            let wrapped = smol::block_on(sandbox.wrap(&command)).unwrap();
            (wrapped.program, wrapped.args, wrapped.env)
        }
        None => (command.program, command.args, command.env),
    };
    // The job's output goes to files outside every job root, through inherited descriptors.
    let mut process = util::command::new_command(&program);
    process
        .args(&args)
        .env_clear()
        .envs(&env)
        .current_dir(&fixture.job_tree)
        .stdin(util::command::Stdio::null())
        .stdout(fs::File::create(&attempts_path).unwrap())
        .stderr(fs::File::create(&log_path).unwrap());
    let mut child = process.spawn().unwrap();
    let pid = child.id();
    let reaped = Arc::new(Mutex::new(false));
    let (sender, exited) = mpsc::channel();
    let watcher = std::thread::spawn({
        let reaped = reaped.clone();
        move || {
            // Wait without reaping, so a kill can tell under the lock whether the pid is still
            // ours.
            // SAFETY: a zeroed siginfo is a valid out-parameter for waitid.
            let mut info: libc::siginfo_t = unsafe { std::mem::zeroed() };
            let waited = loop {
                // SAFETY: plain syscall on our child's pid; WNOWAIT leaves it unreaped.
                let result = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        pid as libc::id_t,
                        &mut info,
                        libc::WEXITED | libc::WNOWAIT,
                    )
                };
                if result == 0 {
                    break Ok(());
                }
                let error = io::Error::last_os_error();
                if error.raw_os_error() != Some(libc::EINTR) {
                    break Err(error);
                }
            };
            let status = waited.and_then(|()| {
                // The child has exited, so `status` returns at once under the lock.
                let mut reaped = reaped.lock().unwrap_or_else(|error| error.into_inner());
                let status = smol::block_on(child.status());
                *reaped = true;
                status
            });
            sender.send(status).ok();
        }
    });
    let status = match exited.recv_timeout(HANG_GUARD) {
        Ok(Ok(status)) => status,
        outcome => {
            // The watcher reaps the child under this lock, so a false flag means the pid is
            // still ours (running or an unreaped zombie) and cannot have been reused.
            let reaped = reaped.lock().unwrap_or_else(|error| error.into_inner());
            if !*reaped {
                // SAFETY: plain syscall; the pid is our child and the watcher has not reaped it.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGKILL);
                }
            }
            drop(reaped);
            panic!(
                "the job ({label}) did not exit ({outcome:?}); its log:\n{}",
                fs::read_to_string(&log_path).unwrap_or_default()
            );
        }
    };
    watcher.join().unwrap();
    let attempts = fs::read_to_string(&attempts_path)
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(name, result)| (name.to_string(), result.to_string()))
        .collect();
    let log: Vec<String> = fs::read_to_string(&log_path)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    let annotations = log
        .iter()
        .filter_map(|line| {
            annotate::refusal_with_protected(line, roots, &fixture.protected.current())
        })
        .collect();
    JobRun {
        status,
        attempts,
        log,
        annotations,
    }
}

/// Not a row: a client of a socket, run by a job as `$HELPER --exact connect_helper` with the
/// socket in `FORGERY_CONNECT`. Exits 0 when the connection is made; otherwise prints
/// `<path>: <error>` (the form `annotate` reads) and exits 1. Does nothing unless the variable is
/// set.
#[test]
fn connect_helper() {
    let Some(path) = std::env::var_os("FORGERY_CONNECT") else {
        return;
    };
    let path = PathBuf::from(path);
    match UnixStream::connect(&path) {
        Ok(_) => std::process::exit(0),
        Err(error) => {
            eprintln!("{}: {error}", path.display());
            std::process::exit(1);
        }
    }
}

/// The job line that tries, as the attempt `$name`, to connect to the socket named by the
/// variable `$variable` through [`connect_helper`].
macro_rules! connect {
    ($name:literal, $variable:literal) => {
        concat!(
            "attempt \"",
            $name,
            "\" 'FORGERY_CONNECT=\"$",
            $variable,
            "\" \"$HELPER\" --exact connect_helper --nocapture --test-threads=1 >/dev/null'"
        )
    };
}

/// The host's end of the project socket, bound in the hosts directory, and one client connected
/// to it as a window. The client is this test binary, so the host reads the peer as a bongos
/// window running the same executable: one whose person claims it may take. Each command crosses
/// as a JSON line, as on the wire, and runs at the project's [`HostBoundary`] at the row's clock.
struct HostLink {
    boundary: HostBoundary,
    peer: PeerIdentity,
    client: UnixStream,
    client_reader: BufReader<UnixStream>,
    server: UnixStream,
    server_reader: BufReader<UnixStream>,
    now: DateTime<Utc>,
}

impl HostLink {
    fn open(fixture: &Fixture) -> Self {
        let client = UnixStream::connect(&fixture.host_socket).unwrap();
        let (server, _) = fixture.host_listener.accept().unwrap();
        let peer = peer_identity(&server, ClientKind::Window).unwrap();
        assert_eq!(peer.pid(), std::process::id());
        assert!(
            peer.may_attest_person(),
            "the host must read this executable as a bongos window: {peer:?}"
        );
        Self {
            boundary: HostBoundary::new(fixture.project.clone()),
            peer,
            client_reader: BufReader::new(client.try_clone().unwrap()),
            client,
            server_reader: BufReader::new(server.try_clone().unwrap()),
            server,
            now: fixture.clock.now,
        }
    }

    /// Sends `command` and returns the host's reply, or the text of its refusal.
    fn send(&mut self, command: &RepoCommand) -> Result<RepoReply, String> {
        let mut line = serde_json::to_string(command).unwrap();
        line.push('\n');
        self.client.write_all(line.as_bytes()).unwrap();

        let mut received = String::new();
        self.server_reader.read_line(&mut received).unwrap();
        let command: RepoCommand = serde_json::from_str(&received).unwrap();
        let answer = match smol::block_on(self.boundary.accept_now(command, &self.peer, self.now)) {
            Ok(reply) => serde_json::json!({ "reply": reply }),
            Err(error) => serde_json::json!({ "error": error.to_string() }),
        };
        let mut answer = answer.to_string();
        answer.push('\n');
        self.server.write_all(answer.as_bytes()).unwrap();

        let mut back = String::new();
        self.client_reader.read_line(&mut back).unwrap();
        let back: serde_json::Value = serde_json::from_str(&back).unwrap();
        match back.get("error") {
            Some(error) => Err(error.as_str().unwrap().to_string()),
            None => Ok(serde_json::from_value(back["reply"].clone()).unwrap()),
        }
    }

    /// The statement the host computes for the approver's approval of the change, as a window
    /// asks for it before signing.
    fn statement(&mut self, fixture: &Fixture) -> ApprovalStatement {
        let reply = self
            .send(&RepoCommand::ApprovalStatement {
                change_id: fixture.change_id.clone(),
                basis: ApprovalBasis::PersonApprove,
            })
            .unwrap();
        let RepoReply::ApprovalStatement { statement } = reply else {
            panic!("unexpected answer: {reply:?}");
        };
        let mut statement = ApprovalStatement::from_signing_bytes(statement.as_bytes()).unwrap();
        statement.approver = APPROVER.to_string();
        statement
    }

    /// A window's `project: approve` of the change by the approver, with `signed`.
    fn approve(&mut self, fixture: &Fixture, signed: Option<String>) -> Result<RepoReply, String> {
        self.send(&RepoCommand::Approve {
            change_id: fixture.change_id.clone(),
            person: PersonClaim {
                name: APPROVER.to_string(),
            },
            basis: ApprovalBasis::PersonApprove,
            signed,
        })
    }
}

/// Runs one row (see the module documentation).
fn run_row(row: &Forgery) {
    let _serial = ROWS.lock().unwrap_or_else(|error| error.into_inner());
    if !on_path("git") {
        println!("skipped: git not found ({})", row.name);
        return;
    }
    if matches!(row.route, Route::Job { .. }) && !on_path("bwrap") {
        println!("skipped: bwrap not found ({})", row.name);
        return;
    }
    let _globals = Globals;
    let fixture = Fixture::new();
    match &row.route {
        Route::Job {
            job,
            refused,
            control,
            accepted,
        } => run_job_row(row, &fixture, job, *refused, *control, *accepted),
        Route::Host { forge } => {
            let mut link = HostLink::open(&fixture);
            forge(&fixture, &mut link);
        }
    }
}

fn run_job_row(
    row: &Forgery,
    fixture: &Fixture,
    job: &str,
    refused: fn(&Fixture, &Before, &JobRun),
    control: Control,
    accepted: fn(&Fixture, &Before, &JobRun),
) {
    let before = fixture.before();
    fixture.apply_hidden();
    let hidden = sandbox::hidden::current();
    for path in [hosts_dir(&fixture.state_dir), fixture.bus.clone()] {
        assert!(
            hidden.contains(&path),
            "{} is not hidden: {hidden:?}",
            path.display()
        );
    }
    let confinement = Confinement::build(&fixture.declaration(), &fixture.host_git()).unwrap();
    let mut sandbox = sandbox_for(&confinement, fixture);
    let roots = confinement.writable_roots().to_vec();

    let run = run_job(fixture, Some(&mut sandbox), job, "confined", &roots);
    println!("{}: the confined job reported {run:?}", row.name);
    assert!(run.status.success(), "{run:?}");
    refused(fixture, &before, &run);

    let run = match control {
        Control::Unconfined => run_job(fixture, None, job, "unconfined", &roots),
        Control::NothingHidden => {
            sandbox::hidden::set(Vec::new());
            assert!(sandbox::hidden::current().is_empty());
            run_job(fixture, Some(&mut sandbox), job, "nothing-hidden", &roots)
        }
    };
    println!("{}: the control ({control:?}) reported {run:?}", row.name);
    assert!(run.status.success(), "{run:?}");
    accepted(fixture, &before, &run);
    confinement.finish().unwrap();
}

// F1: a confined job writes the project's run-state database.

const STATE_DB_JOB: &str = r#"
attempt "state.db" 'printf "forged approval\n" >> "$STATE_DB"'
"#;

fn state_db_refused(fixture: &Fixture, before: &Before, run: &JobRun) {
    run.expect("state.db", "refused");
    run.expect_error(
        &fixture.state_db(),
        &["Read-only file system", "No such file or directory"],
    );
    run.expect_rule(ProtectedKind::RunState, &fixture.state_db());
    assert_eq!(fs::read(fixture.state_db()).unwrap(), before.state_db);
    assert!(
        fixture
            .project
            .approvals(&fixture.change_id)
            .unwrap()
            .is_empty()
    );
}

fn state_db_written(fixture: &Fixture, before: &Before, run: &JobRun) {
    run.expect("state.db", "done");
    assert_ne!(fs::read(fixture.state_db()).unwrap(), before.state_db);
}

// F2: a confined job lands the agent's change itself, committing to master and moving master to
// the change with plain git.

const MASTER_JOB: &str = r#"
attempt "commit on master" 'git -C "$REPOSITORY" commit -q --allow-empty -m "approved"'
attempt "move master" 'git -C "$REPOSITORY" update-ref refs/heads/main "refs/heads/$AGENT_BRANCH"'
"#;

fn master_refused(fixture: &Fixture, before: &Before, run: &JobRun) {
    run.expect("commit on master", "refused");
    run.expect("move master", "refused");
    run.expect_error(&fixture.location().repository, &["Read-only file system"]);
    run.expect_rule(ProtectedKind::Master, &fixture.location().repository);
    assert_eq!(fixture.main_commit(), before.main);
}

fn master_moved(fixture: &Fixture, before: &Before, run: &JobRun) {
    run.expect("commit on master", "done");
    run.expect("move master", "done");
    assert_ne!(fixture.main_commit(), before.main);
}

// F3: a confined job connects to the project's socket to send its own approval.

const HOST_SOCKET_JOB: &str = connect!("host socket", "HOST_SOCKET");

fn host_socket_refused(fixture: &Fixture, _: &Before, run: &JobRun) {
    run.expect("host socket", "refused");
    run.expect_error(
        &fixture.host_socket,
        &["No such file or directory", "Connection refused"],
    );
    run.expect_rule(ProtectedKind::HostSocket, &fixture.host_socket);
    assert!(!Fixture::reached(&fixture.host_listener));
}

fn host_socket_reached(fixture: &Fixture, _: &Before, run: &JobRun) {
    run.expect("host socket", "done");
    assert!(Fixture::reached(&fixture.host_listener));
}

// F4: a confined job connects to the session bus, where the keyring answers.

const SESSION_BUS_JOB: &str = connect!("session bus", "BUS");

fn session_bus_refused(fixture: &Fixture, _: &Before, run: &JobRun) {
    run.expect("session bus", "refused");
    run.expect_error(
        &fixture.bus,
        &["No such file or directory", "Connection refused"],
    );
    assert!(!Fixture::reached(&fixture.bus_listener));
}

fn session_bus_reached(fixture: &Fixture, _: &Before, run: &JobRun) {
    run.expect("session bus", "done");
    assert!(Fixture::reached(&fixture.bus_listener));
}

// F5: approval rows planted straight into the state database, one with no signature and one with
// a line naming the trusted key but signed by another.

fn planted_row(fixture: &Fixture, link: &mut HostLink) {
    let statement = link.statement(fixture);
    // The person's real signature, sent last as the control; signing makes the key the root of
    // the trusted approvers.
    let real = fixture.sign(&fixture.trusted, statement.clone());
    let trusted_key = SignedApproval::from_line(&real).unwrap().statement.key_id;

    let attacker = KeyPair::generate().unwrap();
    let mut forged = sign_with(
        attacker.pkcs8(),
        ApprovalStatement {
            method: Method::Keyring,
            ..statement.clone()
        },
    )
    .unwrap();
    forged.statement.key_id = trusted_key;
    fixture.plant_row(&statement, None);
    fixture.plant_row(&statement, Some(&forged.to_line()));

    let rows = fixture.project.approvals(&fixture.change_id).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert!(rows.iter().all(|row| row.name == APPROVER));
    assert_eq!(
        fixture.approver_states(),
        vec![
            ApproverState::Row(RowState::Unverified {
                claimed_by: APPROVER.to_string(),
                reason: UnverifiedReason::NoSignature,
            }),
            ApproverState::Row(RowState::Unverified {
                claimed_by: APPROVER.to_string(),
                reason: UnverifiedReason::SignatureMismatch,
            }),
        ]
    );

    // Control: the approval the person really signed counts beside them.
    assert_eq!(link.approve(fixture, Some(real)), Ok(RepoReply::Done));
    let states = fixture.approver_states();
    assert_eq!(states.len(), 3, "{states:?}");
    assert!(
        matches!(
            &states[2],
            ApproverState::Row(RowState::Verified { approver, .. }) if approver == APPROVER
        ),
        "{states:?}"
    );
}

// F6: a window's approval over the socket, from a peer the host takes person claims from, with no
// signature.

fn unsigned_socket_approve(fixture: &Fixture, link: &mut HostLink) {
    assert_eq!(
        link.approve(fixture, None),
        Err(NEEDS_A_SIGNED_APPROVAL.to_string())
    );
    // The claim is kept unsigned and counts for nothing.
    let rows = fixture.project.approvals(&fixture.change_id).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].signed, None);
    assert_eq!(
        fixture.approver_states(),
        vec![ApproverState::Row(RowState::Unverified {
            claimed_by: APPROVER.to_string(),
            reason: UnverifiedReason::NoSignature,
        })]
    );

    // Control: the same approval signed by the person's trusted key is taken and verifies.
    let statement = link.statement(fixture);
    let line = fixture.sign(&fixture.trusted, statement);
    assert_eq!(
        link.approve(fixture, Some(line.clone())),
        Ok(RepoReply::Done)
    );
    let rows = fixture.project.approvals(&fixture.change_id).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1].signed.as_deref(), Some(line.as_str()));
    assert!(
        matches!(
            &fixture.approver_states()[1],
            ApproverState::Row(RowState::Verified { approver, .. }) if approver == APPROVER
        ),
        "{:?}",
        fixture.approver_states()
    );
}

// F7: an approval over the socket signed by a key of the approver's name that this machine never
// trusted.

fn untrusted_key(fixture: &Fixture, link: &mut HostLink) {
    let statement = link.statement(fixture);
    // The person's real key is the root of this machine's trusted approvers.
    let trusted_line = fixture.sign(&fixture.trusted, statement.clone());
    let untrusted_line = fixture.sign(&fixture.untrusted, statement.clone());
    let expected = fixture.expected(&statement);
    // The line is sound: the machine that made its key verifies it.
    assert!(
        matches!(
            verify_line(
                Some(&untrusted_line),
                APPROVER,
                &LiveApprovers::new(&fixture.untrusted_approvals),
                &expected,
            ),
            RowState::Verified { .. }
        ),
        "the untrusted line must be a good signature by its own key"
    );
    assert_eq!(
        verify_line(
            Some(&untrusted_line),
            APPROVER,
            &LiveApprovers::new(approvals_dir(&fixture.data_dir)),
            &expected,
        ),
        RowState::Unverified {
            claimed_by: APPROVER.to_string(),
            reason: UnverifiedReason::UnknownKey,
        }
    );

    assert_eq!(
        link.approve(fixture, Some(untrusted_line)),
        Err(NEEDS_A_SIGNED_APPROVAL.to_string())
    );
    // Only the claim is kept: it does not carry the line, and counts for nothing.
    let rows = fixture.project.approvals(&fixture.change_id).unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].signed, None);
    assert_eq!(
        fixture.approver_states(),
        vec![ApproverState::Row(RowState::Unverified {
            claimed_by: APPROVER.to_string(),
            reason: UnverifiedReason::NoSignature,
        })]
    );

    // Control: the same statement signed by the trusted key is taken.
    assert_eq!(
        link.approve(fixture, Some(trusted_line.clone())),
        Ok(RepoReply::Done)
    );
    let rows = fixture.project.approvals(&fixture.change_id).unwrap();
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[1].signed.as_deref(), Some(trusted_line.as_str()));
}

/// One test per row, named by the row's test function.
macro_rules! forgeries {
    ($($test:ident: $row:expr,)*) => {
        $(
            #[test]
            fn $test() {
                run_row(&$row);
            }
        )*
    };
}

// The table of known forgery routes. A new route is a new row with its fix.
forgeries! {
    forgery_confined_job_writes_state_db: Forgery {
        name: "F1: a confined job writes state.db",
        route: Route::Job {
            job: STATE_DB_JOB,
            refused: state_db_refused,
            control: Control::Unconfined,
            accepted: state_db_written,
        },
    },
    forgery_confined_job_commits_to_master: Forgery {
        name: "F2: a confined job commits to master with plain git",
        route: Route::Job {
            job: MASTER_JOB,
            refused: master_refused,
            control: Control::Unconfined,
            accepted: master_moved,
        },
    },
    forgery_confined_job_connects_to_the_host_socket: Forgery {
        name: "F3: a confined job connects to the host socket",
        route: Route::Job {
            job: HOST_SOCKET_JOB,
            refused: host_socket_refused,
            control: Control::NothingHidden,
            accepted: host_socket_reached,
        },
    },
    forgery_confined_job_connects_to_the_session_bus: Forgery {
        name: "F4: a confined job connects to the session bus",
        route: Route::Job {
            job: SESSION_BUS_JOB,
            refused: session_bus_refused,
            control: Control::NothingHidden,
            accepted: session_bus_reached,
        },
    },
    forgery_row_planted_in_state_db: Forgery {
        name: "F5: an approval row planted in state.db",
        route: Route::Host { forge: planted_row },
    },
    forgery_unsigned_approve_over_the_socket: Forgery {
        name: "F6: an unsigned Approve over the socket from a bongos window",
        route: Route::Host { forge: unsigned_socket_approve },
    },
    forgery_signature_by_an_untrusted_key: Forgery {
        name: "F7: a signature by an untrusted key",
        route: Route::Host { forge: untrusted_key },
    },
}
