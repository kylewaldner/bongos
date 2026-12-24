use std::{
    ffi::{OsStr, OsString},
    fs,
    path::{Path, PathBuf},
};

use bongos_workflow_model::FailureReason;

use crate::checkouts::{
    CheckoutError, GitSetup, REPOSITORIES_DIR, Repository, classify_git_failure,
    configure_checkout, credential_helper, prepare_with,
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
        }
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
            &["config", "--get", "remote.origin.partialclonefilter"]
        ),
        "blob:none"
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
    };
    let clone = crate::checkouts::clone_path(Path::new("{home}/.local/state/bongos"), &repository);
    assert_eq!(
        clone,
        PathBuf::from(format!(
            "{}/app",
            bongos_hosted_model::generate::CLONES_DIR
        ))
    );
    assert!(bongos_hosted_model::generate::CLONES_DIR.ends_with(&format!("/{REPOSITORIES_DIR}")));
}
