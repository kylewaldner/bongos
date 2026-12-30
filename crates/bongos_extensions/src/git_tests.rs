use std::ffi::OsString;
use std::path::{Path, PathBuf};

use bongos_extensions_model::{Layout, RevSpec, SourceUrl};
use tempfile::TempDir;

use super::*;

/// A scrubbed git environment: a temp home, no global or system config and a fixed identity.
struct Sandbox {
    temp: TempDir,
    env: Vec<(OsString, OsString)>,
    isolation: bongos_test_support::git::Isolation,
}

impl Sandbox {
    fn new() -> Self {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let isolation = bongos_test_support::git::Isolation::new();
        let env = [
            ("HOME", home.as_os_str().to_owned()),
            ("XDG_CONFIG_HOME", home.join(".config").into_os_string()),
        ]
        .into_iter()
        .map(|(k, v)| (OsString::from(k), v))
        .chain(isolation.env().map(|(k, v)| (OsString::from(k), v)))
        .collect();
        Self {
            temp,
            env,
            isolation,
        }
    }

    fn runner(&self) -> RealGit {
        RealGit::with_env(self.env.clone())
    }

    fn layout(&self) -> Layout {
        Layout::new(self.temp.path().join("extensions"))
    }

    async fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.isolation.git_in(dir, args)
    }

    async fn commit(&self, repo: &Path, file: &str) -> String {
        std::fs::write(repo.join(file), file).unwrap();
        self.git(repo, &["add", file]).await;
        self.git(repo, &["commit", "--quiet", "-m", file]).await;
        self.git(repo, &["rev-parse", "HEAD"]).await
    }

    /// A source repository on branch `main` with one commit; returns its path and URL.
    async fn source(&self) -> (PathBuf, SourceUrl) {
        let repo = self.temp.path().join("source");
        std::fs::create_dir_all(&repo).unwrap();
        self.git(&repo, &["init", "--quiet", "-b", "main"]).await;
        let url = SourceUrl::parse(&format!("file://{}", repo.display())).unwrap();
        (repo, url)
    }
}

fn name(n: &str) -> RevSpec {
    RevSpec::Name(n.to_string())
}

#[test]
fn real_resolves_a_lightweight_tag() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        let tagged = sandbox.commit(&repo, "a").await;
        sandbox.git(&repo, &["tag", "v1"]).await;
        sandbox.commit(&repo, "b").await;
        let commit = resolve(&sandbox.runner(), &url, &name("v1")).await.unwrap();
        assert_eq!(commit, tagged);
    });
}

#[test]
fn real_resolves_an_annotated_tag_to_its_commit() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        let tagged = sandbox.commit(&repo, "a").await;
        sandbox
            .git(&repo, &["tag", "-a", "v2", "-m", "release"])
            .await;
        let tag_object = sandbox.git(&repo, &["rev-parse", "v2"]).await;
        assert_ne!(tag_object, tagged);
        let commit = resolve(&sandbox.runner(), &url, &name("v2")).await.unwrap();
        assert_eq!(commit, tagged);
    });
}

#[test]
fn real_resolves_a_branch() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        sandbox.commit(&repo, "a").await;
        sandbox
            .git(&repo, &["checkout", "--quiet", "-b", "dev"])
            .await;
        let dev = sandbox.commit(&repo, "b").await;
        sandbox.git(&repo, &["checkout", "--quiet", "main"]).await;
        let commit = resolve(&sandbox.runner(), &url, &name("dev"))
            .await
            .unwrap();
        assert_eq!(commit, dev);
    });
}

#[test]
fn real_resolves_the_default_branch() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        sandbox.commit(&repo, "a").await;
        let main = sandbox.commit(&repo, "b").await;
        sandbox.git(&repo, &["branch", "other", "HEAD~1"]).await;
        let commit = resolve(&sandbox.runner(), &url, &RevSpec::Default)
            .await
            .unwrap();
        assert_eq!(commit, main);
    });
}

#[test]
fn real_missing_ref_fails_naming_it_and_the_url() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        sandbox.commit(&repo, "a").await;
        let err = resolve(&sandbox.runner(), &url, &name("nope"))
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("`nope`"), "{err}");
        assert!(err.contains(url.as_str()), "{err}");
    });
}

#[test]
fn real_stages_a_commit_not_on_any_ref() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        sandbox.commit(&repo, "a").await;
        let hidden = sandbox.commit(&repo, "b").await;
        sandbox
            .git(&repo, &["reset", "--quiet", "--hard", "HEAD~1"])
            .await;
        sandbox
            .git(&repo, &["config", "uploadpack.allowAnySHA1InWant", "true"])
            .await;
        let refs = sandbox.runner().ls_remote(&url).await.unwrap();
        assert!(refs.iter().all(|r| r.oid != hidden));

        let runner = sandbox.runner();
        let layout = sandbox.layout();
        let staged = stage(&runner, &layout, &url, &hidden, None).await.unwrap();
        assert_eq!(staged.commit(), hidden);
        assert_eq!(runner.head(staged.dir()).await.unwrap(), hidden);
        assert!(staged.dir().join("b").is_file());
        assert_eq!(runner.remote_url(staged.dir()).await.unwrap(), url.as_str());

        let copy = sandbox.temp.path().join("copy");
        runner.clone_local(staged.dir(), &copy).await.unwrap();
        assert_eq!(runner.head(&copy).await.unwrap(), hidden);
        assert_eq!(
            runner.remote_url(&copy).await.unwrap(),
            url.as_str(),
            "a local clone keeps the source's origin"
        );
    });
}

#[test]
fn real_dropped_stage_leaves_no_folder() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        let commit = sandbox.commit(&repo, "a").await;
        let layout = sandbox.layout();
        let staged = stage(&sandbox.runner(), &layout, &url, &commit, None)
            .await
            .unwrap();
        let dir = staged.dir().to_path_buf();
        assert!(dir.join("a").is_file());
        drop(staged);
        assert!(!dir.exists());
        assert_eq!(std::fs::read_dir(layout.staging_dir()).unwrap().count(), 0);

        let kept = stage(&sandbox.runner(), &layout, &url, &commit, None)
            .await
            .unwrap()
            .keep();
        assert!(kept.join("a").is_file());
    });
}

#[test]
fn real_stage_refuses_a_symlinked_subdirectory_leaving_the_checkout() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        std::fs::create_dir_all(repo.join("ext")).unwrap();
        std::fs::write(repo.join("ext/extension.toml"), "x").unwrap();
        std::os::unix::fs::symlink("../..", repo.join("escape")).unwrap();
        sandbox.git(&repo, &["add", "ext", "escape"]).await;
        sandbox.git(&repo, &["commit", "--quiet", "-m", "x"]).await;
        let commit = sandbox.git(&repo, &["rev-parse", "HEAD"]).await;
        let runner = sandbox.runner();
        let layout = sandbox.layout();

        let staged = stage(&runner, &layout, &url, &commit, Some("ext"))
            .await
            .unwrap();
        assert_eq!(staged.root(), staged.dir().join("ext"));
        assert!(staged.root().join("extension.toml").is_file());
        drop(staged);

        for path in ["escape", "escape/staging"] {
            let err = stage(&runner, &layout, &url, &commit, Some(path))
                .await
                .unwrap_err()
                .to_string();
            assert!(err.contains(url.as_str()), "{err}");
            assert!(err.contains(path), "{err}");
            assert_eq!(std::fs::read_dir(layout.staging_dir()).unwrap().count(), 0);
        }
    });
}

#[test]
fn real_stages_a_reachable_commit_the_server_will_not_serve_directly() {
    smol::block_on(async {
        let sandbox = Sandbox::new();
        let (repo, url) = sandbox.source().await;
        sandbox.commit(&repo, "a").await;
        sandbox
            .git(&repo, &["checkout", "--quiet", "-b", "dev"])
            .await;
        let wanted = sandbox.commit(&repo, "b").await;
        sandbox.commit(&repo, "c").await;
        sandbox.git(&repo, &["checkout", "--quiet", "main"]).await;
        for key in [
            "uploadpack.allowAnySHA1InWant",
            "uploadpack.allowReachableSHA1InWant",
            "uploadpack.allowTipSHA1InWant",
        ] {
            sandbox.git(&repo, &["config", key, "false"]).await;
        }

        // Protocol v0 enforces the want checks, so the shallow fetch is refused and the full
        // fetch fallback has to find the commit.
        let mut env = sandbox.env.clone();
        env.extend(
            [
                ("GIT_CONFIG_COUNT", "1"),
                ("GIT_CONFIG_KEY_0", "protocol.version"),
                ("GIT_CONFIG_VALUE_0", "0"),
            ]
            .map(|(k, v)| (OsString::from(k), OsString::from(v))),
        );
        let runner = RealGit::with_env(env);
        let layout = sandbox.layout();
        let staged = stage(&runner, &layout, &url, &wanted, None).await.unwrap();
        assert_eq!(runner.head(staged.dir()).await.unwrap(), wanted);
        assert!(staged.dir().join("b").is_file());
        assert!(!staged.dir().join("c").exists());
        // Only the fallback leaves a complete, not shallow, history.
        assert!(!staged.dir().join(".git/shallow").exists());
    });
}

const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const TAG_OBJECT: &str = "1111111111111111111111111111111111111111";
const BRANCH: &str = "2222222222222222222222222222222222222222";

fn fake_url() -> SourceUrl {
    SourceUrl::parse("https://example.invalid/ext.git").unwrap()
}

#[test]
fn fake_records_the_prompt_free_env() {
    smol::block_on(async {
        let fake = FakeGit::new();
        let url = fake_url();
        fake.set_refs(&url, &[("HEAD", COMMIT)]);
        resolve(&fake, &url, &RevSpec::Default).await.unwrap();
        let envs = fake.recorded_envs();
        assert_eq!(envs.len(), 1);
        assert!(envs[0].set.contains(&("GIT_TERMINAL_PROMPT", "0")));
        assert!(envs[0].remove.contains(&"GIT_ASKPASS"));
        assert_eq!(envs[0], git_env());
        let user_chose_ssh =
            std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some();
        assert_eq!(
            envs[0]
                .set
                .contains(&("GIT_SSH_COMMAND", BATCH_SSH_COMMAND)),
            !user_chose_ssh
        );
    });
}

#[test]
fn env_policy_runs_ssh_in_batch_mode_unless_the_user_chose_ssh() {
    let batch = ("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    assert!(git_env_for(|_| false).set.contains(&batch));
    assert!(
        !git_env_for(|key| key == "GIT_SSH_COMMAND")
            .set
            .iter()
            .any(|(key, _)| *key == "GIT_SSH_COMMAND")
    );
    assert!(!git_env_for(|key| key == "GIT_SSH").set.contains(&batch));
}

#[test]
fn env_policy_scrubs_repository_selecting_variables() {
    let env = git_env_for(|_| false);
    for key in [
        "GIT_ASKPASS",
        "SSH_ASKPASS",
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_COMMON_DIR",
        "GIT_NAMESPACE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_ALLOW_PROTOCOL",
        "GIT_SHALLOW_FILE",
        "GIT_REPLACE_REF_BASE",
        "GIT_CEILING_DIRECTORIES",
    ] {
        assert!(env.remove.contains(&key), "{key}");
    }
    assert!(env.remove_prefixes.contains(&"GIT_CONFIG_KEY_"));
    assert!(env.remove_prefixes.contains(&"GIT_CONFIG_VALUE_"));
}

#[test]
fn scrub_drops_repository_selecting_and_injected_config_variables() {
    let policy = git_env_for(|_| false);
    let inherited = [
        "GIT_DIR",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "PATH",
        "HOME",
    ]
    .map(OsString::from);
    let remove = vars_to_remove(&policy, inherited);
    for key in [
        "GIT_DIR",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_0",
        "GIT_ALLOW_PROTOCOL",
    ] {
        assert!(remove.contains(&OsString::from(key)), "{key} is kept");
    }
    for key in ["PATH", "HOME"] {
        assert!(!remove.contains(&OsString::from(key)), "{key} is removed");
    }
}

#[test]
fn batch_ssh_command_keeps_the_configured_command() {
    assert_eq!(batch_ssh_command(None), BATCH_SSH_COMMAND);
    assert_eq!(batch_ssh_command(Some("  \n")), BATCH_SSH_COMMAND);
    assert_eq!(
        batch_ssh_command(Some("ssh -i /keys/id\n")),
        "ssh -i /keys/id -o BatchMode=yes"
    );
}

#[test]
fn real_ssh_command_reads_core_ssh_command_from_the_runner_env() {
    smol::block_on(async {
        if std::env::var_os("GIT_SSH_COMMAND").is_some() || std::env::var_os("GIT_SSH").is_some() {
            return;
        }
        let sandbox = Sandbox::new();
        assert_eq!(
            sandbox.runner().ssh_command(None).await.as_deref(),
            Some(BATCH_SSH_COMMAND)
        );

        let config = sandbox.temp.path().join("gitconfig");
        std::fs::write(&config, "[core]\n\tsshCommand = ssh -i /keys/id\n").unwrap();
        let mut env = sandbox.env.clone();
        env.retain(|(key, _)| key != "GIT_CONFIG_GLOBAL");
        env.push(("GIT_CONFIG_GLOBAL".into(), config.into_os_string()));
        assert_eq!(
            RealGit::with_env(env.clone())
                .ssh_command(None)
                .await
                .as_deref(),
            Some("ssh -i /keys/id -o BatchMode=yes")
        );

        env.push(("GIT_SSH".into(), "my-ssh".into()));
        let runner = RealGit::with_env(env);
        assert_eq!(runner.ssh_command(None).await, None);
        assert!(
            !runner
                .env_policy()
                .set
                .iter()
                .any(|(key, _)| *key == "GIT_SSH_COMMAND")
        );
    });
}

#[test]
fn fake_tag_wins_over_branch_and_peeled_wins() {
    smol::block_on(async {
        let fake = FakeGit::new();
        let url = fake_url();
        fake.set_refs(
            &url,
            &[
                ("refs/heads/v1", BRANCH),
                ("refs/tags/v1", TAG_OBJECT),
                ("refs/tags/v1^{}", COMMIT),
            ],
        );
        assert_eq!(resolve(&fake, &url, &name("v1")).await.unwrap(), COMMIT);
    });
}

#[test]
fn fake_commit_rev_does_no_network() {
    smol::block_on(async {
        let fake = FakeGit::new();
        let commit = resolve(&fake, &fake_url(), &RevSpec::Commit(COMMIT.to_string()))
            .await
            .unwrap();
        assert_eq!(commit, COMMIT);
        assert_eq!(fake.network_ops(), 0);
    });
}

#[test]
fn fake_ls_remote_failure_names_url_and_message() {
    smol::block_on(async {
        let fake = FakeGit::new();
        let url = fake_url();
        fake.fail_next_ls_remote(&url, "fatal: could not read Username");
        let err = resolve(&fake, &url, &RevSpec::Default)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(url.as_str()), "{err}");
        assert!(err.contains("could not read Username"), "{err}");
    });
}

#[test]
fn fake_first_use_creates_git_and_staging() {
    smol::block_on(async {
        let temp = TempDir::new().unwrap();
        let layout = Layout::new(temp.path().join("extensions"));
        assert!(!layout.git_dir().exists());
        let fake = FakeGit::new();
        let staged = stage(&fake, &layout, &fake_url(), COMMIT, None)
            .await
            .unwrap();
        assert!(layout.staging_dir().is_dir());
        assert!(staged.dir().starts_with(layout.staging_dir()));
        assert_eq!(staged.root(), staged.dir());
    });
}

#[test]
fn fake_two_stages_of_one_url_get_distinct_folders() {
    smol::block_on(async {
        let temp = TempDir::new().unwrap();
        let layout = Layout::new(temp.path().join("extensions"));
        let fake = FakeGit::new();
        let first = stage(&fake, &layout, &fake_url(), COMMIT, None)
            .await
            .unwrap();
        let second = stage(&fake, &layout, &fake_url(), COMMIT, None)
            .await
            .unwrap();
        assert_ne!(first.dir(), second.dir());
        assert!(first.dir().is_dir() && second.dir().is_dir());
    });
}

#[test]
fn fake_fetch_failure_deletes_staging_and_names_url() {
    smol::block_on(async {
        let temp = TempDir::new().unwrap();
        let layout = Layout::new(temp.path().join("extensions"));
        let fake = FakeGit::new();
        let url = fake_url();
        fake.fail_next_fetch(&url, "fatal: unable to access: Connection reset");
        let err = stage(&fake, &layout, &url, COMMIT, None)
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains(url.as_str()), "{err}");
        assert!(err.contains("Connection reset"), "{err}");
        assert_eq!(std::fs::read_dir(layout.staging_dir()).unwrap().count(), 0);

        // The failure was transient: the next attempt succeeds.
        let staged = stage(&fake, &layout, &url, COMMIT, None).await.unwrap();
        assert!(staged.dir().is_dir());
        assert_eq!(fake.network_ops(), 2);
    });
}

#[test]
fn fake_stage_refuses_a_path_outside_the_checkout() {
    smol::block_on(async {
        let temp = TempDir::new().unwrap();
        let layout = Layout::new(temp.path().join("extensions"));
        let fake = FakeGit::new();
        assert!(
            stage(&fake, &layout, &fake_url(), COMMIT, Some("../up"))
                .await
                .is_err()
        );
        assert_eq!(fake.network_ops(), 0);
    });
}

#[test]
fn parses_ls_remote_with_symref() {
    let refs = parse_ls_remote(&format!(
        "ref: refs/heads/main\tHEAD\n{COMMIT}\tHEAD\n{BRANCH}\trefs/heads/main\n"
    ));
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[0].name, "HEAD");
    assert_eq!(refs[1].oid, BRANCH);
}

mod git_environment {
    use bongos_git::testing::{WORK_VARIABLE, hostile_child, in_hostile_child, passed};

    use super::*;

    const TEST: &str = "git::tests::git_environment::reads_the_named_repository";

    /// A repository in `dir` with one commit and `origin` set to `url`.
    fn repository(isolation: &bongos_test_support::git::Isolation, dir: &Path, url: &str) {
        std::fs::create_dir_all(dir).unwrap();
        isolation.git_in(dir, &["init", "--quiet", "-b", "main"]);
        std::fs::write(dir.join("a"), url).unwrap();
        isolation.git_in(dir, &["add", "a"]);
        isolation.git_in(dir, &["commit", "--quiet", "-m", url]);
        isolation.git_in(dir, &["remote", "add", "origin", url]);
    }

    /// Regression pin: run in a child whose environment really holds variables naming a decoy
    /// repository, the runner reads the repository it is given.
    #[test]
    fn reads_the_named_repository() {
        if in_hostile_child() {
            let work = PathBuf::from(std::env::var_os(WORK_VARIABLE).unwrap());
            let runner = RealGit::new();
            smol::block_on(async {
                let named = std::fs::read_to_string(work.join(".git/refs/heads/main")).unwrap();
                assert_eq!(runner.head(&work).await.unwrap(), named.trim());
                assert_eq!(
                    runner.remote_url(&work).await.unwrap(),
                    "https://example.invalid/named.git"
                );
            });
            return;
        }
        let temp = TempDir::new().unwrap();
        let isolation = bongos_test_support::git::Isolation::new();
        let work = temp.path().join("work");
        let decoy = temp.path().join("decoy");
        repository(&isolation, &work, "https://example.invalid/named.git");
        repository(&isolation, &decoy, "https://example.invalid/decoy.git");
        let output = hostile_child(TEST, &decoy, &work);
        assert!(
            passed(&output),
            "the child run failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
