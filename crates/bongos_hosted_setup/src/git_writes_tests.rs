use std::path::{Path, PathBuf};

use bongos_forge::RepoRef;
use bongos_hosted::set_up::Writes;
use bongos_hosted_model::generate::{FileTarget, GeneratedFile};
use bongos_hosted_model::tokens::TokenRef;
use smol::process::Command;

use crate::git_writes::GitWrites;

fn git(dir: &Path, args: &[&str]) -> String {
    let output = smol::block_on(
        Command::new("git")
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output(),
    )
    .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

struct Remote {
    _root: tempfile::TempDir,
    base: PathBuf,
    bare: PathBuf,
}

/// A bare repository `o/r.git` whose `main` holds `README`.
fn remote() -> Remote {
    let root = tempfile::tempdir().unwrap();
    let base = root.path().join("remotes");
    let bare = base.join("o").join("r.git");
    std::fs::create_dir_all(&bare).unwrap();
    git(
        &bare,
        &["init", "--quiet", "--bare", "--initial-branch=main"],
    );
    let seed = root.path().join("seed");
    std::fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "--quiet", "--initial-branch=main"]);
    std::fs::write(seed.join("README"), "hello\n").unwrap();
    git(&seed, &["add", "README"]);
    git(
        &seed,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "--quiet",
            "-m",
            "seed",
        ],
    );
    git(&seed, &["push", "--quiet", bare.to_str().unwrap(), "main"]);
    Remote {
        _root: root,
        base,
        bare,
    }
}

fn writes(remote: &Remote, project: bool) -> GitWrites {
    GitWrites {
        remote_base: remote.base.to_str().unwrap().to_string(),
        project: project.then(|| repo()),
        tokens: Vec::new(),
        headless: PathBuf::from("headless"),
        envs: vec![
            ("GIT_CONFIG_GLOBAL".into(), "/dev/null".into()),
            ("GIT_CONFIG_NOSYSTEM".into(), "1".into()),
        ],
    }
}

fn repo() -> RepoRef {
    RepoRef::parse("o/r").unwrap()
}

fn file(path: &str, content: &str) -> GeneratedFile {
    GeneratedFile {
        path: path.to_string(),
        content: content.to_string(),
        target: FileTarget::WorkflowHost,
    }
}

fn shown(remote: &Remote, branch: &str, path: &str) -> String {
    git(&remote.bare, &["show", &format!("{branch}:{path}")])
}

fn commits_ahead(remote: &Remote, branch: &str) -> usize {
    git(
        &remote.bare,
        &["rev-list", "--count", &format!("main..{branch}")],
    )
    .parse()
    .unwrap()
}

#[test]
fn a_push_creates_the_branch_with_the_files_in_one_commit() {
    let remote = remote();
    let files = [file(".github/workflows/a.yml", "a\n"), file("b.txt", "b\n")];
    writes(&remote, false)
        .push_branch(&repo(), "main", "set-up", &files, "add files")
        .unwrap();
    assert_eq!(shown(&remote, "set-up", ".github/workflows/a.yml"), "a");
    assert_eq!(shown(&remote, "set-up", "b.txt"), "b");
    assert_eq!(shown(&remote, "set-up", "README"), "hello");
    assert_eq!(commits_ahead(&remote, "set-up"), 1);
    assert_eq!(
        git(
            &remote.bare,
            &["log", "-1", "--format=%an <%ae>|%s", "set-up"]
        ),
        "bongos <bongos@users.noreply.github.com>|add files"
    );
}

#[test]
fn a_second_push_of_the_same_files_makes_no_commit() {
    let remote = remote();
    let files = [file("b.txt", "b\n")];
    let writes = writes(&remote, false);
    writes
        .push_branch(&repo(), "main", "set-up", &files, "add files")
        .unwrap();
    let head = git(&remote.bare, &["rev-parse", "set-up"]);
    writes
        .push_branch(&repo(), "main", "set-up", &files, "add files")
        .unwrap();
    assert_eq!(git(&remote.bare, &["rev-parse", "set-up"]), head);
}

#[test]
fn a_branch_with_older_content_is_updated() {
    let remote = remote();
    let writes = writes(&remote, false);
    writes
        .push_branch(&repo(), "main", "set-up", &[file("b.txt", "old\n")], "one")
        .unwrap();
    writes
        .push_branch(&repo(), "main", "set-up", &[file("b.txt", "new\n")], "two")
        .unwrap();
    assert_eq!(shown(&remote, "set-up", "b.txt"), "new");
    assert_eq!(commits_ahead(&remote, "set-up"), 2);
}

#[test]
fn two_pushes_of_one_branch_from_separate_clones_converge() {
    let remote = remote();
    let files = [file("b.txt", "b\n")];
    let first = writes(&remote, false);
    let second = writes(&remote, false);
    first
        .push_branch(&repo(), "main", "set-up", &files, "add files")
        .unwrap();
    second
        .push_branch(&repo(), "main", "set-up", &files, "add files")
        .unwrap();
    assert_eq!(commits_ahead(&remote, "set-up"), 1);
}

#[test]
fn land_writes_the_files_onto_the_default_branch() {
    let remote = remote();
    let files = [file(".github/workflows/bongos-wake.yml", "wake\n")];
    let writes = writes(&remote, true);
    writes.land(&files, "add wake").unwrap();
    assert_eq!(
        shown(&remote, "main", ".github/workflows/bongos-wake.yml"),
        "wake"
    );
    let head = git(&remote.bare, &["rev-parse", "main"]);
    writes.land(&files, "add wake").unwrap();
    assert_eq!(git(&remote.bare, &["rev-parse", "main"]), head);
}

#[test]
fn land_without_a_project_repository_fails() {
    let remote = remote();
    let error = writes(&remote, false).land(&[], "m").unwrap_err();
    assert!(error.contains("project repository"), "{error}");
}

#[test]
fn an_unreachable_remote_fails_naming_the_step() {
    let remote = remote();
    let mut writes = writes(&remote, false);
    writes.remote_base = remote.base.join("missing").to_str().unwrap().to_string();
    let error = writes
        .push_branch(&repo(), "main", "set-up", &[file("b.txt", "b\n")], "m")
        .unwrap_err();
    assert!(error.starts_with("git clone:"), "{error}");
}

#[test]
fn a_path_outside_the_clone_is_refused() {
    let remote = remote();
    let error = writes(&remote, false)
        .push_branch(&repo(), "main", "set-up", &[file("../x", "x")], "m")
        .unwrap_err();
    assert!(error.contains("plain relative path"), "{error}");
}

#[cfg(unix)]
#[test]
fn a_new_branch_whose_first_push_is_rejected_is_pushed_by_the_retry() {
    use std::os::unix::fs::PermissionsExt;
    let remote = remote();
    let hook = remote.bare.join("hooks").join("pre-receive");
    let marker = remote.bare.join("rejected-once");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\nif [ -e '{0}' ]; then exit 0; fi\n: > '{0}'\necho rejected once >&2\nexit 1\n",
            marker.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    writes(&remote, false)
        .push_branch(&repo(), "main", "set-up", &[file("b.txt", "b\n")], "add")
        .unwrap();
    assert!(marker.exists());
    assert_eq!(shown(&remote, "set-up", "b.txt"), "b");
    assert_eq!(commits_ahead(&remote, "set-up"), 1);
}

#[test]
fn a_failure_never_shows_the_token() {
    // A variable every test process has; its value is the token, and it is in the remote's path so
    // that git's own message repeats it.
    let name = "CARGO_PKG_NAME";
    let token = std::env::var(name).expect("cargo sets CARGO_PKG_NAME for tests");
    assert!(!token.is_empty());
    let remote = remote();
    let mut writes = writes(&remote, false);
    writes.tokens = vec![(repo(), TokenRef::new(name))];
    writes.remote_base = remote
        .base
        .join(format!("missing-{token}"))
        .to_str()
        .unwrap()
        .to_string();
    let error = writes
        .push_branch(&repo(), "main", "set-up", &[file("b.txt", "b\n")], "m")
        .unwrap_err();
    assert!(error.starts_with("git clone:"), "{error}");
    assert!(error.contains("<redacted>"), "{error}");
    assert!(!error.contains(&token), "{error}");
}

#[test]
fn the_shared_token_rows_are_hidden_in_a_git_failure() {
    use bongos_redact::cases::{CASES, Kind};
    use bongos_redact::check::assert_hidden;

    let mut ran = 0;
    for case in CASES
        .iter()
        .filter(|case| case.kind == Kind::Values && case.name.starts_with("token-git-writes-"))
    {
        let [value] = case.values else {
            panic!("case {}: expected one value", case.name);
        };
        let token = Some((repo().to_string(), (*value).into()));
        let output = crate::git_writes::redact(case.text, &token);
        assert_hidden(case, &output);
        assert_eq!(
            output,
            case.text.replace(value, "<redacted>"),
            "case {}",
            case.name
        );
        ran += 1;
    }
    assert!(ran > 0);
}

#[test]
fn a_token_is_found_by_its_ref_and_an_empty_one_is_none() {
    let empty = RepoRef::parse("o/empty").unwrap();
    let unknown = RepoRef::parse("o/unknown").unwrap();
    let writes = GitWrites {
        remote_base: String::new(),
        project: None,
        tokens: vec![
            (repo(), TokenRef::new("APP_TOKEN")),
            (empty.clone(), TokenRef::new("EMPTY_TOKEN")),
        ],
        headless: PathBuf::from("headless"),
        envs: Vec::new(),
    };
    let lookup = |name: &str| -> Option<std::ffi::OsString> {
        match name {
            "APP_TOKEN" => Some("secret".into()),
            "EMPTY_TOKEN" => Some("".into()),
            _ => None,
        }
    };
    assert_eq!(
        writes.token_of_with(&repo(), &lookup),
        Some(("APP_TOKEN".to_string(), "secret".into()))
    );
    assert_eq!(writes.token_of_with(&empty, &lookup), None);
    assert_eq!(writes.token_of_with(&unknown, &lookup), None);
}

#[test]
fn the_credential_helper_names_the_flag_the_executables_answer() {
    let helper =
        bongos_hosted::checkouts::credential_helper(Path::new("/opt/bongos"), "TOKEN_1").unwrap();
    assert_eq!(
        helper,
        format!(
            "!'/opt/bongos' {} 'TOKEN_1'",
            bongos_engine_cli::git_credential::FLAG
        )
    );
}
