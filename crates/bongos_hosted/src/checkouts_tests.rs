use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
};

use bongos_hosted_model::plan::PlanRepository;
use bongos_hosted_model::tokens::TokenRef;
use bongos_workflow_model::FailureReason;

use crate::cache_words::WarmRepository;
use crate::checkouts::{
    CheckoutError, GitSetup, REPOSITORIES_DIR, Repository, classify_git_failure,
    configure_checkout, credential_helper, is_transient_git_failure, prepare_at_tip_with,
    prepare_with,
};

const TOKEN: &str = "tok-91c2e7-secret-value";
const SECRET: &str = "HOSTED_REPO_TOKEN";

/// A temporary directory with an empty home, so git never reads the user's or system's
/// configuration, a source repository and a bare repository to clone from.
struct Fixture {
    _temp: tempfile::TempDir,
    base: PathBuf,
    home: PathBuf,
    headless: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let home = base.join("home");
        fs::create_dir_all(&home).unwrap();
        Self {
            _temp: temp,
            headless: base.join("bin dir").join("bongos-headless"),
            base,
            home,
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.base.join("state")
    }

    fn envs(&self) -> Vec<(OsString, OsString)> {
        [
            ("GIT_CONFIG_NOSYSTEM", OsString::from("1")),
            ("GIT_CONFIG_GLOBAL", OsString::from("/dev/null")),
            ("HOME", self.home.clone().into_os_string()),
        ]
        .into_iter()
        .map(|(key, value)| (OsString::from(key), value))
        .collect()
    }

    /// Runs real git, isolated like the code under test, and returns its trimmed output.
    fn git<S: AsRef<OsStr>>(&self, directory: &Path, args: &[S]) -> String {
        let mut command = util::command::new_command("git");
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(name);
        }
        command
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &self.home)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args);
        let output = smol::block_on(command.output()).unwrap();
        assert!(
            output.status.success(),
            "git {:?} failed: {}",
            args.iter().map(|arg| arg.as_ref()).collect::<Vec<_>>(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A bare repository `<name>.git` with one commit on `main`, served with partial clone
    /// filters allowed; returns its `file://` URL and the source checkout that pushes to it.
    fn bare(&self, name: &str) -> (String, PathBuf) {
        let bare = self.base.join(format!("{name}.git"));
        let source = self.base.join(format!("{name}-source"));
        fs::create_dir_all(&source).unwrap();
        self.git(
            &self.base,
            &["init", "-q", "--bare", bare.to_str().unwrap()],
        );
        self.git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        self.git(&source, &["init", "-q"]);
        fs::write(source.join("README"), "one\n").unwrap();
        self.git(&source, &["add", "README"]);
        self.git(&source, &["commit", "-q", "-m", "one"]);
        self.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);
        (format!("file://{}", bare.display()), source)
    }

    /// The repository-local `credential.helper` values of the repository in `dir`, in order.
    fn helpers(&self, dir: &Path) -> Vec<String> {
        let listed = self.git(
            dir,
            &[
                "config",
                "--local",
                "--null",
                "--get-all",
                "credential.helper",
            ],
        );
        let mut values: Vec<String> = listed.split('\0').map(str::to_string).collect();
        // Each value ends with a NUL, so the split leaves an empty last item.
        assert_eq!(values.pop().as_deref(), Some(""), "{listed:?}");
        values
    }

    fn repository(&self, name: &str, url: &str) -> Repository {
        Repository {
            name: name.to_string(),
            url: url.to_string(),
            token_variable: SECRET.to_string(),
            keep: Vec::new(),
        }
    }

    fn prepare_at_tip(&self, repositories: &[Repository]) -> Result<Vec<PathBuf>, CheckoutError> {
        let lookup = |name: &str| (name == SECRET).then(|| OsString::from(TOKEN));
        let mut setup = GitSetup::new(&lookup);
        setup.envs = self.envs();
        smol::block_on(prepare_at_tip_with(
            &self.state_dir(),
            &self.headless,
            repositories,
            &setup,
        ))
    }

    fn prepare(&self, repositories: &[Repository]) -> Result<Vec<PathBuf>, CheckoutError> {
        let lookup = |name: &str| (name == SECRET).then(|| OsString::from(TOKEN));
        let mut setup = GitSetup::new(&lookup);
        setup.envs = self.envs();
        smol::block_on(prepare_with(
            &self.state_dir(),
            &self.headless,
            repositories,
            &setup,
        ))
    }
}

/// Every file below `dir`, symlinks not followed.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            } else {
                files.push(entry.path());
            }
        }
    }
    files
}

#[test]
fn prepare_clones_with_the_helper_and_writes_no_token() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let clones = fixture.prepare(&[fixture.repository("app", &url)]).unwrap();

    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    assert_eq!(clones, vec![clone.clone()]);
    assert_eq!(fs::read_to_string(clone.join("README")).unwrap(), "one\n");
    assert_eq!(
        fixture.git(&clone, &["rev-parse", "HEAD"]),
        fixture.git(&source, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        fixture.git(&clone, &["config", "--get", "remote.origin.url"]),
        url
    );
    let helper = credential_helper(&fixture.headless, SECRET).unwrap();
    assert_eq!(
        helper,
        format!(
            "!'{}' --git-credential '{SECRET}'",
            fixture.headless.display()
        )
    );
    assert_eq!(fixture.helpers(&clone), ["", helper.as_str()]);
    assert_eq!(
        fixture.git(
            &clone,
            &[
                "config",
                "--get",
                "--default=",
                "remote.origin.partialclonefilter"
            ]
        ),
        ""
    );

    let files = files_below(&clone.join(".git"));
    assert!(!files.is_empty());
    for file in files {
        let contents = fs::read(&file).unwrap();
        assert!(
            !contents
                .windows(TOKEN.len())
                .any(|window| window == TOKEN.as_bytes()),
            "the token is in {}",
            file.display()
        );
    }
}

#[test]
fn prepare_again_fetches_new_commits() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let repositories = [fixture.repository("app", &url)];
    fixture.prepare(&repositories).unwrap();
    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    let marker = clone.join("untracked-marker");
    fs::write(&marker, "kept").unwrap();

    fs::write(source.join("README"), "two\n").unwrap();
    fixture.git(&source, &["commit", "-q", "-am", "two"]);
    let bare = fixture.base.join("app.git");
    fixture.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);
    let new_head = fixture.git(&source, &["rev-parse", "HEAD"]);

    fixture.prepare(&repositories).unwrap();
    assert_eq!(
        fixture.git(&clone, &["rev-parse", "refs/remotes/origin/main"]),
        new_head
    );
    // Fetched in place, not cloned again.
    assert!(marker.exists());
}

/// A private git on the clone shares its object directory with no promisor remote, so every
/// object of a fetched branch must be in the clone itself, never left for git to fetch lazily.
#[test]
fn prepare_again_fetches_every_blob_of_a_merged_branch() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let repositories = [fixture.repository("app", &url)];
    fixture.prepare(&repositories).unwrap();
    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");

    let bare = fixture.base.join("app.git");
    fixture.git(&source, &["branch", "feature"]);
    fs::write(source.join("b.txt"), "two\n").unwrap();
    fixture.git(&source, &["add", "b.txt"]);
    fixture.git(&source, &["commit", "-q", "-m", "two"]);
    fixture.git(&source, &["checkout", "-q", "feature"]);
    fixture.git(
        &source,
        &["merge", "-q", "--no-ff", "-m", "merge main", "main"],
    );
    fixture.git(
        &source,
        &["push", "-q", bare.to_str().unwrap(), "main", "feature"],
    );

    fixture.prepare(&repositories).unwrap();
    let missing = fixture.git(
        &clone,
        &[
            "rev-list",
            "--objects",
            "--missing=print",
            "refs/remotes/origin/feature",
        ],
    );
    assert!(
        !missing.lines().any(|line| line.starts_with('?')),
        "the clone lacks objects of origin/feature: {missing}"
    );
    fixture.git(&clone, &["merge", "-q", "--ff-only", "origin/feature"]);
    assert_eq!(fs::read_to_string(clone.join("b.txt")).unwrap(), "two\n");
}

/// A clone an earlier version made with `--filter=blob:none` becomes a full clone.
#[test]
fn prepare_makes_an_old_partial_clone_a_full_clone() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    // An old version of README that the partial clone never needs to check out.
    let bare = fixture.base.join("app.git");
    fs::write(source.join("README"), "zero\n").unwrap();
    fixture.git(&source, &["commit", "-q", "-a", "-m", "zero"]);
    fixture.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);
    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    fs::create_dir_all(clone.parent().unwrap()).unwrap();
    fixture.git(
        &fixture.base,
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--origin",
            "origin",
            url.as_str(),
            clone.to_str().unwrap(),
        ],
    );
    let filter = |fixture: &Fixture| {
        fixture.git(
            &clone,
            &[
                "config",
                "--get",
                "--default=",
                "remote.origin.partialclonefilter",
            ],
        )
    };
    assert_eq!(filter(&fixture), "blob:none");
    let missing = |fixture: &Fixture| {
        fixture.git(
            &clone,
            &["rev-list", "--objects", "--missing=print", "--all"],
        )
    };
    assert!(
        missing(&fixture).lines().any(|line| line.starts_with('?')),
        "the partial clone has every object"
    );

    fixture.git(&source, &["branch", "feature"]);
    fs::write(source.join("b.txt"), "two\n").unwrap();
    fixture.git(&source, &["add", "b.txt"]);
    fixture.git(&source, &["commit", "-q", "-m", "two"]);
    fixture.git(&source, &["checkout", "-q", "feature"]);
    fixture.git(
        &source,
        &["merge", "-q", "--no-ff", "-m", "merge main", "main"],
    );
    fixture.git(
        &source,
        &["push", "-q", bare.to_str().unwrap(), "main", "feature"],
    );

    fixture.prepare(&[fixture.repository("app", &url)]).unwrap();
    assert_eq!(filter(&fixture), "");
    let missing = fixture.git(
        &clone,
        &["rev-list", "--objects", "--missing=print", "--all"],
    );
    assert!(
        !missing.lines().any(|line| line.starts_with('?')),
        "the clone lacks objects: {missing}"
    );
}

#[test]
fn prepare_at_tip_moves_an_existing_work_tree_to_the_new_tip_and_keeps_untracked_files() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let repositories = [fixture.repository("app", &url)];
    fixture.prepare_at_tip(&repositories).unwrap();
    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    let marker = clone.join("untracked-marker");
    fs::write(&marker, "kept").unwrap();

    fs::write(source.join("README"), "two\n").unwrap();
    fixture.git(&source, &["commit", "-q", "-am", "two"]);
    let bare = fixture.base.join("app.git");
    fixture.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);
    let new_head = fixture.git(&source, &["rev-parse", "HEAD"]);

    fixture.prepare_at_tip(&repositories).unwrap();
    assert_eq!(fixture.git(&clone, &["rev-parse", "HEAD"]), new_head);
    assert_eq!(fs::read_to_string(clone.join("README")).unwrap(), "two\n");
    assert!(marker.exists());
}

#[test]
fn prepare_at_tip_never_overwrites_a_changed_file() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let repositories = [fixture.repository("app", &url)];
    fixture.prepare_at_tip(&repositories).unwrap();
    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    fs::write(clone.join("README"), "local edit\n").unwrap();

    fs::write(source.join("README"), "two\n").unwrap();
    fixture.git(&source, &["commit", "-q", "-am", "two"]);
    let bare = fixture.base.join("app.git");
    fixture.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);

    let error = fixture.prepare_at_tip(&repositories).unwrap_err();
    assert_eq!(error.repository(), "app");
    assert!(!error.to_string().contains(TOKEN));
    assert_eq!(
        fs::read_to_string(clone.join("README")).unwrap(),
        "local edit\n"
    );
}

#[test]
fn prepare_fails_on_a_missing_repository_naming_it_and_its_secret() {
    let fixture = Fixture::new();
    let missing = format!("file://{}", fixture.base.join("missing.git").display());
    let error = fixture
        .prepare(&[fixture.repository("gone", &missing)])
        .unwrap_err();
    assert_eq!(error.failure_reason(), FailureReason::RepositoryUnavailable);
    assert_eq!(error.repository(), "gone");
    assert_eq!(error.secret(), SECRET);
    let message = error.to_string();
    assert!(
        message.contains("gone") && message.contains(SECRET),
        "{message}"
    );
    assert!(!message.contains(TOKEN), "{message}");
    assert!(
        !fixture
            .state_dir()
            .join(REPOSITORIES_DIR)
            .join("gone")
            .exists()
    );
}

#[test]
fn prepare_error_hides_the_token_rows_of_the_shared_table() {
    let mut ran = 0;
    for case in bongos_redact::cases::CASES
        .iter()
        .filter(|case| case.kind == bongos_redact::cases::Kind::Values)
        .filter(|case| case.name.starts_with("token-") && case.values.len() == 1)
        .filter(|case| !case.hidden.is_empty())
    {
        let fixture = Fixture::new();
        // The token is part of the missing path, which git repeats in its message.
        let url = format!(
            "file://{}/missing-{}.git",
            fixture.base.display(),
            case.values[0]
        );
        let lookup = |name: &str| (name == SECRET).then(|| OsString::from(case.values[0]));
        let mut setup = GitSetup::new(&lookup);
        setup.envs = fixture.envs();
        let error = smol::block_on(prepare_with(
            &fixture.state_dir(),
            &fixture.headless,
            &[fixture.repository("gone", &url)],
            &setup,
        ))
        .unwrap_err();
        // The fixture's random directory name is not part of what is checked; the table's kept
        // strings are text of the case, not of git's message.
        let message = error
            .to_string()
            .replace(&fixture.base.display().to_string(), "<base>");
        assert!(message.contains("missing-<redacted>.git"), "{}", case.name);
        let hidden_only = bongos_redact::cases::Case { kept: &[], ..*case };
        bongos_redact::check::assert_hidden(&hidden_only, &message);
        ran += 1;
    }
    assert!(ran > 0);
}

#[test]
fn prepare_reclones_an_unfinished_clone() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    // What a git killed midway leaves: a `.git` whose HEAD resolves to nothing.
    fs::create_dir_all(clone.join(".git")).unwrap();
    fs::write(clone.join(".git").join("HEAD"), "garbage\n").unwrap();
    fs::write(clone.join("stale-file"), "stale").unwrap();

    fixture.prepare(&[fixture.repository("app", &url)]).unwrap();
    assert!(!clone.join("stale-file").exists());
    assert_eq!(
        fixture.git(&clone, &["rev-parse", "HEAD"]),
        fixture.git(&source, &["rev-parse", "HEAD"])
    );
}

#[test]
fn prepare_with_no_repository_does_nothing() {
    let fixture = Fixture::new();
    assert_eq!(fixture.prepare(&[]).unwrap(), Vec::<PathBuf>::new());
    assert!(!fixture.state_dir().exists());
}

#[test]
fn prepare_refuses_a_name_that_is_not_a_folder() {
    let fixture = Fixture::new();
    let (url, _) = fixture.bare("app");
    for name in ["", ".", "..", "a/b", ".hidden"] {
        let error = fixture
            .prepare(&[fixture.repository(name, &url)])
            .unwrap_err();
        assert_eq!(
            error.failure_reason(),
            FailureReason::RepositoryUnavailable,
            "{name:?}"
        );
    }
    assert!(!fixture.state_dir().exists());
}

#[test]
fn configure_checkout_sets_the_helper() {
    let fixture = Fixture::new();
    let (_, source) = fixture.bare("app");
    smol::block_on(configure_checkout(&source, SECRET, &fixture.headless)).unwrap();
    let helper = credential_helper(&fixture.headless, SECRET).unwrap();
    assert_eq!(fixture.helpers(&source), ["", helper.as_str()]);
    // Again replaces rather than adds.
    smol::block_on(configure_checkout(&source, SECRET, &fixture.headless)).unwrap();
    assert_eq!(fixture.helpers(&source), ["", helper.as_str()]);
}

#[test]
fn credential_helper_quotes_for_the_shell_and_refuses_odd_names() {
    let helper = credential_helper(Path::new("/opt/it's here/bongos-headless"), "TOKEN_1").unwrap();
    assert_eq!(
        helper,
        r"!'/opt/it'\''s here/bongos-headless' --git-credential 'TOKEN_1'"
    );
    for name in ["", "1A", "A B", "A;rm", "$X"] {
        assert!(
            credential_helper(Path::new("/b"), name).is_err(),
            "{name:?}"
        );
    }
}

#[test]
fn classify_git_failure_finds_rate_limits() {
    let limited = [
        "remote: API rate limit exceeded for installation ID 123.\nfatal: unable to access 'https://github.com/o/r/': The requested URL returned error: 403",
        "remote: You have exceeded a secondary rate limit. Please wait a few minutes.\nfatal: unable to access 'https://github.com/o/r/': The requested URL returned error: 403",
        "error: RPC failed; HTTP 429 curl 22 The requested URL returned error: 429",
        "fatal: unable to access 'https://github.com/o/r/': The requested URL returned error: 429",
        "remote: Too Many Requests",
    ];
    for stderr in limited {
        assert_eq!(
            classify_git_failure(stderr),
            FailureReason::HostingRateLimit,
            "{stderr}"
        );
    }
    let other = [
        "fatal: repository 'https://github.com/o/r/' not found",
        "fatal: Authentication failed for 'https://github.com/o/r/'",
        "fatal: unable to access 'https://github.com/o/r/': The requested URL returned error: 403",
        "fatal: unable to access 'https://github.com/o/r/': Could not resolve host: github.com",
        "error: object 4290aa not found",
        "",
    ];
    for stderr in other {
        assert_eq!(
            classify_git_failure(stderr),
            FailureReason::RepositoryUnavailable,
            "{stderr}"
        );
    }
}

#[test]
fn a_ref_is_fetched_when_there_and_pushed_create_only() {
    use crate::checkouts::{RefPushed, fetch_ref_with, push_ref_create_with};

    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let repository = fixture.repository("app", &url);
    fixture.prepare(std::slice::from_ref(&repository)).unwrap();
    let lookup = |name: &str| (name == SECRET).then(|| OsString::from(TOKEN));
    let mut setup = GitSetup::new(&lookup);
    setup.envs = fixture.envs();
    let state = fixture.state_dir();
    let head = "refs/bongos/fan/f0123456789abcdef0123/head";

    // No such ref on the remote: none, and nothing fails.
    assert_eq!(
        smol::block_on(fetch_ref_with(&state, &repository, head, &setup)).unwrap(),
        None
    );

    // The driver pushed the head: it is fetched into the clone at its commit.
    let first = fixture.git(&source, &["rev-parse", "HEAD"]);
    fixture.git(
        &source,
        &[
            "push",
            "-q",
            fixture.base.join("app.git").to_str().unwrap(),
            &format!("HEAD:{head}"),
        ],
    );
    assert_eq!(
        smol::block_on(fetch_ref_with(&state, &repository, head, &setup)).unwrap(),
        Some(first.clone())
    );
    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    assert_eq!(fixture.git(&clone, &["rev-parse", head]), first);

    // A new commit in the clone is pushed create-only; again at the same commit is no change.
    fixture.git(&clone, &["commit", "-q", "--allow-empty", "-m", "two"]);
    let second = fixture.git(&clone, &["rev-parse", "HEAD"]);
    let branch = "refs/bongos/fan/f0123456789abcdef0123/branch-0-r1";
    let push = |commit: &str| {
        smol::block_on(push_ref_create_with(
            &state,
            &repository,
            branch,
            commit,
            &setup,
        ))
        .unwrap()
    };
    assert_eq!(push(&second), RefPushed::At);
    assert_eq!(push(&second), RefPushed::At);
    // Another commit finds the ref taken and leaves it where it is.
    assert_eq!(push(&first), RefPushed::Taken);
    let bare = fixture.base.join("app.git");
    assert_eq!(fixture.git(&bare, &["rev-parse", branch]), second);
}

#[test]
fn clone_path_under_the_default_state_dir_is_where_the_generated_files_look() {
    // A runner with no `XDG_STATE_HOME` has `~/.local/state/bongos` as its state directory; the
    // generated warm, lane and fan files place a keyed cache's relative paths in the clone there.
    let repository = Repository {
        name: "app".into(),
        url: "https://example.com/app.git".into(),
        token_variable: SECRET.into(),
        keep: Vec::new(),
    };
    let clone = crate::checkouts::clone_path(Path::new("{home}/.local/state/bongos"), &repository);
    assert_eq!(
        clone,
        PathBuf::from(format!("{}/app", bongos_hosted_model::generate::CLONES_DIR))
    );
    assert!(bongos_hosted_model::generate::CLONES_DIR.ends_with(&format!("/{REPOSITORIES_DIR}")));
}

/// A folder at the clone path of `name` that holds no clone, only `relative/file` with `text`.
fn restored_into_a_missing_clone(fixture: &Fixture, name: &str, relative: &str, text: &str) {
    let folder = fixture
        .state_dir()
        .join(REPOSITORIES_DIR)
        .join(name)
        .join(relative);
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("file"), text).unwrap();
}

#[test]
fn prepare_keep_holds_a_restored_path_of_one_repository_and_not_of_another() {
    let fixture = Fixture::new();
    let (app_url, _) = fixture.bare("app");
    let (lib_url, _) = fixture.bare("lib");
    restored_into_a_missing_clone(&fixture, "app", "target/debug", "app build");
    restored_into_a_missing_clone(&fixture, "lib", "target/debug", "lib build");
    let mut app = fixture.repository("app", &app_url);
    app.keep = vec!["target".to_string()];
    let lib = fixture.repository("lib", &lib_url);
    fixture.prepare(&[app, lib]).unwrap();

    let clones = fixture.state_dir().join(REPOSITORIES_DIR);
    assert_eq!(
        fs::read_to_string(clones.join("app/target/debug/file")).unwrap(),
        "app build"
    );
    assert_eq!(
        fs::read_to_string(clones.join("app/README")).unwrap(),
        "one\n"
    );
    assert!(!clones.join("lib/target").exists());
    assert!(clones.join("lib/README").exists());
    assert!(!fixture.state_dir().join("cache-hold/app").exists());
    assert!(!fixture.state_dir().join("cache-hold/lib").exists());
}

#[test]
fn prepare_keep_lets_a_tracked_path_win_over_the_held_copy() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    fs::create_dir_all(source.join("target")).unwrap();
    fs::write(source.join("target/tracked"), "tracked\n").unwrap();
    fixture.git(&source, &["add", "target/tracked"]);
    fixture.git(&source, &["commit", "-q", "-m", "track target"]);
    let bare = fixture.base.join("app.git");
    fixture.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);
    restored_into_a_missing_clone(&fixture, "app", "target", "held");
    restored_into_a_missing_clone(&fixture, "app", "other", "held other");
    let mut app = fixture.repository("app", &url);
    app.keep = vec!["target".to_string(), "other".to_string()];
    fixture.prepare(&[app]).unwrap();

    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    assert_eq!(
        fs::read_to_string(clone.join("target/tracked")).unwrap(),
        "tracked\n"
    );
    assert!(!clone.join("target/file").exists());
    // A path the clone has nothing at is restored beside it.
    assert_eq!(
        fs::read_to_string(clone.join("other/file")).unwrap(),
        "held other"
    );
    assert!(!fixture.state_dir().join("cache-hold/app").exists());
}

#[test]
fn prepare_keep_removes_a_leftover_hold_and_never_restores_from_it() {
    let fixture = Fixture::new();
    let (url, _) = fixture.bare("app");
    let hold = fixture.state_dir().join("cache-hold/app/0");
    fs::create_dir_all(&hold).unwrap();
    fs::write(hold.join("file"), "stale").unwrap();
    let mut app = fixture.repository("app", &url);
    app.keep = vec!["target".to_string()];
    fixture.prepare(&[app]).unwrap();

    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    assert!(clone.join("README").exists());
    assert!(!clone.join("target").exists());
    assert!(!fixture.state_dir().join("cache-hold/app").exists());
}

#[cfg(unix)]
#[test]
fn prepare_keep_removes_a_symlink_without_following_it() {
    let fixture = Fixture::new();
    let (url, _) = fixture.bare("app");
    let outside = fixture.base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("file"), "precious").unwrap();
    let folder = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    fs::create_dir_all(&folder).unwrap();
    std::os::unix::fs::symlink(&outside, folder.join("target")).unwrap();
    let mut app = fixture.repository("app", &url);
    app.keep = vec!["target".to_string()];
    fixture.prepare(&[app]).unwrap();

    assert!(fs::symlink_metadata(folder.join("target")).is_err());
    assert_eq!(
        fs::read_to_string(outside.join("file")).unwrap(),
        "precious"
    );
    assert!(folder.join("README").exists());
    assert!(!fixture.state_dir().join("cache-hold/app").exists());
}

#[test]
fn prepare_keep_holds_the_outer_of_nested_kept_paths_in_either_order() {
    for keep in [
        ["target/debug/deps", "target"],
        ["target", "target/debug/deps"],
    ] {
        let fixture = Fixture::new();
        let (url, _) = fixture.bare("app");
        restored_into_a_missing_clone(&fixture, "app", "target/debug/deps", "deps");
        restored_into_a_missing_clone(&fixture, "app", "target/debug/other", "other");
        let mut app = fixture.repository("app", &url);
        app.keep = keep.iter().map(|path| path.to_string()).collect();
        fixture.prepare(&[app]).unwrap();

        let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
        assert_eq!(
            fs::read_to_string(clone.join("target/debug/deps/file")).unwrap(),
            "deps"
        );
        assert_eq!(
            fs::read_to_string(clone.join("target/debug/other/file")).unwrap(),
            "other"
        );
        assert!(!fixture.state_dir().join("cache-hold/app").exists());
    }
}

#[test]
fn prepare_keep_holds_a_repeated_kept_path_once() {
    let fixture = Fixture::new();
    let (url, _) = fixture.bare("app");
    restored_into_a_missing_clone(&fixture, "app", "target", "built");
    let mut app = fixture.repository("app", &url);
    app.keep = vec!["target".to_string(), "./target".to_string()];
    fixture.prepare(&[app]).unwrap();

    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    assert_eq!(
        fs::read_to_string(clone.join("target/file")).unwrap(),
        "built"
    );
}

#[test]
fn prepare_keep_ignores_paths_that_leave_the_clone_or_are_the_clone() {
    let fixture = Fixture::new();
    let (url, _) = fixture.bare("app");
    let outside = fixture.base.join("outside");
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("file"), "precious").unwrap();
    restored_into_a_missing_clone(&fixture, "app", "stale", "stale");
    let mut app = fixture.repository("app", &url);
    app.keep = vec![
        "..".to_string(),
        "../..".to_string(),
        outside.to_str().unwrap().to_string(),
        ".".to_string(),
        String::new(),
    ];
    fixture.prepare(&[app]).unwrap();

    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    assert_eq!(
        fs::read_to_string(outside.join("file")).unwrap(),
        "precious"
    );
    assert!(clone.join("README").exists());
    assert!(!clone.join("stale").exists());
    assert!(!fixture.state_dir().join("cache-hold/app").exists());
}

#[test]
fn prepare_keep_does_not_keep_a_regular_file_at_the_kept_path() {
    let fixture = Fixture::new();
    let (url, _) = fixture.bare("app");
    let folder = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("target"), "a file").unwrap();
    let mut app = fixture.repository("app", &url);
    app.keep = vec!["target".to_string()];
    fixture.prepare(&[app]).unwrap();

    assert!(folder.join("README").exists());
    assert!(!folder.join("target").exists());
    assert!(!fixture.state_dir().join("cache-hold/app").exists());
}

fn plan_repository(token: &str) -> PlanRepository {
    PlanRepository {
        name: "app".into(),
        url: "https://github.com/o/app.git".into(),
        default_branch: Some("main".into()),
        merge_method: "squash".into(),
        merge_is_ship: true,
        deployments: false,
        token: token.into(),
        read_token: Some("APP_READ_TOKEN".into()),
        is_host: false,
        tokens: Vec::new(),
    }
}

#[test]
fn a_plan_repository_converts_as_it_was_built_by_hand() {
    for token in [SECRET, ""] {
        let repository = plan_repository(token);
        for keep in [Vec::new(), vec!["target".to_string()]] {
            let converted = Repository::for_plan(&repository, keep.clone());
            assert_eq!(
                converted,
                Repository {
                    name: repository.name.clone(),
                    url: repository.url.clone(),
                    token_variable: repository.token.clone(),
                    keep,
                }
            );
            assert_eq!(converted.token(), TokenRef::new(token));
        }
    }
}

#[test]
fn a_warm_repository_converts_as_it_was_built_by_hand() {
    for token in [SECRET, ""] {
        let repository = WarmRepository {
            name: "app".into(),
            url: "https://github.com/o/app.git".into(),
            token: token.into(),
        };
        let converted = Repository::for_warm(&repository);
        assert_eq!(
            converted,
            Repository {
                name: repository.name.clone(),
                url: repository.url.clone(),
                token_variable: repository.token.clone(),
                keep: Vec::new(),
            }
        );
        assert_eq!(converted.token(), TokenRef::new(token));
    }
}

/// Injects a failure into clones of `url` (a `file://` URL from [`Fixture::bare`]) with no
/// network: the clone goes over `ssh://`, and `GIT_SSH_COMMAND` is a script that counts its runs
/// in `<name>.count` (one line per run), fails with `message` on stderr while `failures` runs
/// have not yet happened, and then runs the command git asked for (`git-upload-pack <path>`)
/// locally. Returns the URL to clone, the setup variables and the counter file.
#[cfg(unix)]
fn failing_transport(
    fixture: &Fixture,
    url: &str,
    name: &str,
    message: &str,
    failures: usize,
) -> (String, Vec<(OsString, OsString)>, PathBuf) {
    use std::os::unix::fs::PermissionsExt as _;

    let counter = fixture.base.join(format!("{name}.count"));
    let script = fixture.base.join(format!("{name}.sh"));
    fs::write(
        &script,
        format!(
            "#!/bin/sh\n\
             echo run >> '{counter}'\n\
             runs=$(wc -l < '{counter}')\n\
             if [ \"$runs\" -le {failures} ]; then\n\
             echo \"{message}\" >&2\n\
             exit 128\n\
             fi\n\
             for argument; do command=\"$argument\"; done\n\
             exec sh -c \"$command\"\n",
            counter = counter.display(),
        ),
    )
    .unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let mut envs = fixture.envs();
    for (key, value) in [
        ("GIT_SSH_COMMAND", script.into_os_string()),
        ("GIT_SSH_VARIANT", OsString::from("simple")),
    ] {
        envs.push((OsString::from(key), value));
    }
    let path = url.strip_prefix("file://").unwrap();
    (format!("ssh://example.invalid{path}"), envs, counter)
}

/// Like [`failing_transport`], but the transport never answers: it reads its standard input
/// (which git holds open while it waits for the greeting) until the end, so it ends only when
/// git is killed. Returns the URL to clone and the setup variables.
#[cfg(unix)]
fn stalling_transport(
    fixture: &Fixture,
    url: &str,
    name: &str,
) -> (String, Vec<(OsString, OsString)>) {
    use std::os::unix::fs::PermissionsExt as _;

    let script = fixture.base.join(format!("{name}.sh"));
    // Standard output stays open and silent, so git waits for a greeting that never comes.
    fs::write(&script, "#!/bin/sh\nIFS= read -r line\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let mut envs = fixture.envs();
    for (key, value) in [
        ("GIT_SSH_COMMAND", script.into_os_string()),
        ("GIT_SSH_VARIANT", OsString::from("simple")),
    ] {
        envs.push((OsString::from(key), value));
    }
    let path = url.strip_prefix("file://").unwrap();
    (format!("ssh://example.invalid{path}"), envs)
}

#[cfg(unix)]
fn prepare_with_envs(
    fixture: &Fixture,
    envs: Vec<(OsString, OsString)>,
    repositories: &[Repository],
) -> Result<Vec<PathBuf>, CheckoutError> {
    prepare_with_setup(fixture, envs, repositories, |_| {})
}

/// [`prepare_with`] with no wait between clone attempts, and `adjust` applied to the setup.
#[cfg(unix)]
fn prepare_with_setup(
    fixture: &Fixture,
    envs: Vec<(OsString, OsString)>,
    repositories: &[Repository],
    adjust: impl FnOnce(&mut GitSetup<'_>),
) -> Result<Vec<PathBuf>, CheckoutError> {
    let lookup = |name: &str| (name == SECRET).then(|| OsString::from(TOKEN));
    let mut setup = GitSetup::new(&lookup);
    setup.envs = envs;
    setup.clone_pause = std::time::Duration::ZERO;
    adjust(&mut setup);
    smol::block_on(prepare_with(
        &fixture.state_dir(),
        &fixture.headless,
        repositories,
        &setup,
    ))
}

#[cfg(unix)]
#[test]
fn prepare_retries_a_clone_that_fails_once() {
    let fixture = Fixture::new();
    let (url, source) = fixture.bare("app");
    let (url, envs, counter) = failing_transport(
        &fixture,
        &url,
        "flaky",
        "fatal: the remote end hung up unexpectedly",
        1,
    );

    let clones = prepare_with_envs(&fixture, envs, &[fixture.repository("app", &url)]).unwrap();

    let clone = fixture.state_dir().join(REPOSITORIES_DIR).join("app");
    assert_eq!(clones, vec![clone.clone()]);
    assert_eq!(fs::read_to_string(clone.join("README")).unwrap(), "one\n");
    assert_eq!(
        fixture.git(&clone, &["rev-parse", "HEAD"]),
        fixture.git(&source, &["rev-parse", "HEAD"])
    );
    assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 2);
    for file in files_below(&clone) {
        if let Ok(text) = fs::read_to_string(&file) {
            assert!(!text.contains(TOKEN), "{}", file.display());
        }
    }
}

#[test]
fn transient_git_failures_are_told_from_refusals() {
    for transient in [
        "fatal: the remote end hung up unexpectedly\nfatal: Could not read from remote repository.\n\nPlease make sure you have the correct access rights\nand the repository exists.",
        "fatal: early EOF\nfatal: index-pack failed",
        "fatal: unable to access 'https://x/y.git/': Could not resolve host: x",
        "git clone stalled: no end within 1800s; stopped",
        "error: RPC failed; curl 56 GnuTLS recv error (-54): Error in the pull function.",
        "fatal: unable to access 'https://x/y.git/': GnuTLS recv error (-110)",
    ] {
        assert!(is_transient_git_failure(transient), "{transient}");
    }
    for refused in [
        "fatal: Authentication failed for 'https://x/y.git/'",
        "remote: Repository not found.\nfatal: repository 'https://x/y.git/' not found",
        "fatal: unable to access 'https://x/y.git/': The requested URL returned error: 403",
        "fatal: '/no/such/path' does not appear to be a git repository",
        "fatal: could not read Username for 'https://x': terminal prompts disabled",
        "fatal: unable to access 'https://x/y.git/': SSL certificate problem: unable to get local issuer certificate",
        "fatal: the helper is installed but the clone failed",
        "",
    ] {
        assert!(!is_transient_git_failure(refused), "{refused}");
    }
}

#[cfg(unix)]
#[test]
fn prepare_stops_a_clone_that_stalls() {
    let fixture = Fixture::new();
    let (url, _source) = fixture.bare("app");
    let (url, envs) = stalling_transport(&fixture, &url, "stalled");

    // The transport never answers, so the deadline always ends the clone; it is no race.
    let error = prepare_with_setup(
        &fixture,
        envs,
        &[fixture.repository("app", &url)],
        |setup| {
            setup.clone_attempts = 1;
            setup.clone_deadline = Some(std::time::Duration::from_millis(300));
        },
    )
    .unwrap_err();

    assert_eq!(error.failure_reason(), FailureReason::RepositoryUnavailable);
    assert!(error.detail().contains("stalled"), "{}", error.detail());
    assert!(
        !fixture
            .state_dir()
            .join(REPOSITORIES_DIR)
            .join("app")
            .exists()
    );
}

#[cfg(unix)]
#[test]
fn prepare_does_not_retry_an_authentication_refusal() {
    let fixture = Fixture::new();
    let (url, _source) = fixture.bare("app");
    let (url, envs, counter) = failing_transport(
        &fixture,
        &url,
        "refused",
        "fatal: Authentication failed for 'https://example.invalid/x.git'",
        1_000_000,
    );

    let error = prepare_with_envs(&fixture, envs, &[fixture.repository("app", &url)]).unwrap_err();

    assert_eq!(error.failure_reason(), FailureReason::RepositoryUnavailable);
    assert_eq!(error.repository(), "app");
    assert_eq!(fs::read_to_string(&counter).unwrap().lines().count(), 1);
    assert!(
        !fixture
            .state_dir()
            .join(REPOSITORIES_DIR)
            .join("app")
            .exists()
    );
}
