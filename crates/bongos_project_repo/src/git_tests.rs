use std::ffi::OsString;

use futures::executor::block_on;
use tempfile::TempDir;

use crate::{Git, GitError, Identity, git::refuse_job_written_repository_with};

fn git() -> Git {
    Git::locate().expect("git is installed").isolated()
}

#[test]
fn init_commit_and_rev_parse_work_on_a_real_repository() {
    let dir = TempDir::new().unwrap();
    let git = git();
    block_on(async {
        git.init_repo(dir.path(), "main").await.unwrap();
        std::fs::write(dir.path().join("a.txt"), "a\n").unwrap();
        let commit = git
            .commit_all(dir.path(), "first", &Identity::default())
            .await
            .unwrap();
        assert_eq!(commit.len(), 40);
        assert_eq!(git.rev_parse(dir.path(), "main").await.unwrap(), commit);
        assert!(git.rev_parse(dir.path(), "nope").await.is_err());
    });
}

#[test]
fn a_path_without_git_names_git() {
    let empty = TempDir::new().unwrap();
    let error = Git::locate_in(&OsString::from(empty.path())).unwrap_err();
    assert!(matches!(error, GitError::GitMissing));
    assert_eq!(
        error.to_string(),
        "git is not installed (needed for project repositories); install git and try again"
    );
    assert_eq!(GitError::missing_message(), error.to_string());
}

/// Commits `files` (path, text) on top of what `directory` has checked out.
async fn commit_files(git: &Git, directory: &std::path::Path, files: &[(&str, &str)]) -> String {
    for (path, text) in files {
        std::fs::write(directory.join(path), text).unwrap();
    }
    git.commit_all(directory, "edit", &Identity::default())
        .await
        .unwrap()
}

#[test]
fn the_patch_id_sees_whitespace_inside_a_line_and_survives_a_rebase() {
    let dir = TempDir::new().unwrap();
    let git = git();
    let lines: Vec<String> = (1..=20).map(|n| format!("line {n}\n")).collect();
    let file = lines.concat();
    block_on(async {
        git.init_repo(dir.path(), "main").await.unwrap();
        let base = commit_files(&git, dir.path(), &[("a.txt", &file)]).await;
        let edited = |line: &str| file.replacen("line 10\n", line, 1);
        let spaced = commit_files(&git, dir.path(), &[("a.txt", &edited("rm -rf /tmp/x\n"))]).await;
        let id = git.patch_id(dir.path(), &base, &spaced).await.unwrap();
        git.run(dir.path(), &["reset", "-q", "--hard", &base])
            .await
            .unwrap();
        let split = commit_files(&git, dir.path(), &[("a.txt", &edited("rm -rf / tmp/x\n"))]).await;
        let split_id = git.patch_id(dir.path(), &base, &split).await.unwrap();
        assert_ne!(id, split_id);

        // Master gains lines before and after the edit (new blob ids, shifted hunk numbers);
        // the edit rebased onto it keeps its id.
        git.run(dir.path(), &["reset", "-q", "--hard", &base])
            .await
            .unwrap();
        let moved_file = file
            .replacen("line 1\n", "line 1\nline one and a half\n", 1)
            .replacen("line 18\n", "line eighteen\n", 1);
        let moved = commit_files(&git, dir.path(), &[("a.txt", &moved_file)]).await;
        let rebased = commit_files(
            &git,
            dir.path(),
            &[(
                "a.txt",
                &moved_file.replacen("line 10\n", "rm -rf /tmp/x\n", 1),
            )],
        )
        .await;
        assert_eq!(
            git.patch_id(dir.path(), &moved, &rebased).await.unwrap(),
            id
        );
        assert_eq!(
            git.patch_id(dir.path(), &base, &base).await.unwrap(),
            "empty"
        );
    });
}

/// Set in the child process of `inherited_git_variables_do_not_redirect_a_command`.
const CHILD: &str = "BONGOS_TEST_GIT_ENV_CHILD";

#[test]
fn inherited_git_variables_do_not_redirect_a_command() {
    if let Some(directory) = std::env::var_os("GIT_TEST_DIRECTORY") {
        // The child: git variables point at another repository.
        let top =
            block_on(git().run(directory.as_ref(), &["rev-parse", "--show-toplevel"])).unwrap();
        let expected = std::path::Path::new(&directory).canonicalize().unwrap();
        assert_eq!(std::path::Path::new(&top).canonicalize().unwrap(), expected);
        assert!(std::env::var_os(CHILD).is_some());
        return;
    }
    let dir = TempDir::new().unwrap();
    let work = dir.path().join("work");
    let decoy = dir.path().join("decoy");
    for path in [&work, &decoy] {
        std::fs::create_dir_all(path).unwrap();
        block_on(git().init_repo(path, "main")).unwrap();
    }
    let output = block_on(
        util::command::new_command(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "git_tests::inherited_git_variables_do_not_redirect_a_command",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("GIT_TEST_DIRECTORY", &work)
            .env("GIT_DIR", decoy.join(".git"))
            .env("GIT_WORK_TREE", &decoy)
            .env("GIT_INDEX_FILE", decoy.join(".git/index"))
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.bare")
            .env("GIT_CONFIG_VALUE_0", "true")
            .output(),
    )
    .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "the child run failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_replacement_ref_does_not_change_what_an_object_reads_as() {
    let dir = TempDir::new().unwrap();
    let git = git();
    block_on(async {
        git.init_repo(dir.path(), "main").await.unwrap();
        commit_files(
            &git,
            dir.path(),
            &[("a.txt", "the real a\n"), ("b.txt", "an impostor\n")],
        )
        .await;
        let a = git.rev_parse(dir.path(), "main:a.txt").await.unwrap();
        let b = git.rev_parse(dir.path(), "main:b.txt").await.unwrap();
        git.run(dir.path(), &["replace", &a, &b]).await.unwrap();
        assert_eq!(
            git.run(dir.path(), &["cat-file", "-p", "main:a.txt"])
                .await
                .unwrap(),
            "the real a"
        );
    });
}

#[test]
fn a_repository_whose_git_directory_lies_in_a_job_root_is_refused() {
    let dir = TempDir::new().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let roots = util::job_roots::JobRoots::new(&base.join("registry").join("roots.json"));
    let in_job_root = |path: &std::path::Path| roots.contains(path);
    let host = base.join("host");
    let job = base.join("job");
    std::fs::create_dir_all(host.join(".git")).unwrap();
    std::fs::create_dir_all(host.join("src")).unwrap();
    std::fs::create_dir_all(job.join("git")).unwrap();
    // A tree whose .git file points into the job root, as a job could have written it.
    let pointed = base.join("pointed");
    std::fs::create_dir_all(pointed.join("src")).unwrap();
    std::fs::write(
        pointed.join(".git"),
        format!("gitdir: {}\n", job.join("git").display()),
    )
    .unwrap();
    roots
        .register(&job, &[], util::job_roots::RootLifetime::Permanent)
        .unwrap();

    refuse_job_written_repository_with(&host.join("src"), &in_job_root).unwrap();
    let error = refuse_job_written_repository_with(&pointed.join("src"), &in_job_root).unwrap_err();
    assert!(matches!(error, GitError::Refused { .. }), "{error}");
    assert_eq!(
        error.to_string(),
        format!(
            "refusing to run git with a job-written git directory: {}",
            job.join("git").display()
        )
    );
}

#[test]
fn git_refuses_to_run_in_a_repository_inside_a_job_root() {
    let dir = TempDir::new().unwrap();
    let base = std::fs::canonicalize(dir.path()).unwrap();
    let roots = std::sync::Arc::new(util::job_roots::JobRoots::new(
        &base.join("registry").join("roots.json"),
    ));
    let job = base.join("job");
    let host = base.join("host");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::create_dir_all(&host).unwrap();
    let git = git().with_job_roots(roots.clone());
    block_on(async {
        git.init_repo(&job, "main").await.unwrap();
        git.init_repo(&host, "main").await.unwrap();
    });
    roots
        .register(&job, &[], util::job_roots::RootLifetime::Permanent)
        .unwrap();

    block_on(async {
        assert!(git.is_clean(&host).await.unwrap());
        let error = git.run(&job, &["status", "--porcelain"]).await.unwrap_err();
        assert!(matches!(error, GitError::Refused { .. }), "{error}");
        assert_eq!(
            error.to_string(),
            format!(
                "refusing to run git with a job-written git directory: {}",
                job.join(".git").display()
            )
        );
        assert!(matches!(
            git.is_clean(&job).await,
            Err(GitError::Refused { .. })
        ));
    });
}

mod remote_swap {
    use super::*;
    use crate::{PushFailure, RefSwap, classify_push_failure};
    use futures::future::pending;
    use std::path::Path;

    const STATE: &str = "refs/bongos/state";
    const OTHER: &str = "refs/bongos/other";

    fn swap(reference: &str, new: Option<&str>, expected: Option<&str>) -> RefSwap {
        RefSwap {
            reference: reference.to_string(),
            new: new.map(str::to_string),
            expected: expected.map(str::to_string),
        }
    }

    async fn bare(git: &Git) -> TempDir {
        let dir = TempDir::new().unwrap();
        git.run(dir.path(), &["init", "--bare", "-q", "."])
            .await
            .unwrap();
        dir
    }

    /// A local repository with one commit holding `text`.
    async fn local(git: &Git, text: &str) -> (TempDir, String) {
        let dir = TempDir::new().unwrap();
        git.init_repo(dir.path(), "main").await.unwrap();
        let commit = commit_files(git, dir.path(), &[("a.txt", text)]).await;
        (dir, commit)
    }

    fn url(dir: &Path) -> String {
        dir.to_string_lossy().to_string()
    }

    async fn remote_ref(git: &Git, remote: &Path, reference: &str) -> Option<String> {
        let found = git
            .list_remote_refs(remote, &url(remote), &[reference], pending())
            .await
            .unwrap();
        found.into_iter().next().map(|(_, oid)| oid)
    }

    #[test]
    fn first_use_creates_the_ref_once_and_a_second_creation_is_stale() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, commit) = local(&git, "one\n").await;
            let url = url(remote.path());
            assert_eq!(
                git.fetch_bongos_refs(repo.path(), &url, pending()).await,
                Ok(vec![])
            );
            assert_eq!(
                git.list_remote_refs(repo.path(), &url, &["refs/bongos/*"], pending())
                    .await,
                Ok(vec![])
            );
            let create = [swap(STATE, Some(&commit), None)];
            assert_eq!(
                git.push_cas(repo.path(), &url, &create, pending()).await,
                Ok(())
            );
            assert_eq!(
                remote_ref(&git, remote.path(), STATE).await,
                Some(commit.clone())
            );
            // The same value again is no change; a different one finds the ref present.
            assert_eq!(
                git.push_cas(repo.path(), &url, &create, pending()).await,
                Ok(())
            );
            let next = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            assert_eq!(
                git.push_cas(
                    repo.path(),
                    &url,
                    &[swap(STATE, Some(&next), None)],
                    pending()
                )
                .await,
                Err(PushFailure::Stale)
            );
            assert_eq!(remote_ref(&git, remote.path(), STATE).await, Some(commit));
        });
    }

    #[test]
    fn fetch_returns_pushed_refs_and_prunes_deleted_ones() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, commit) = local(&git, "one\n").await;
            let url = url(remote.path());
            git.push_cas(
                repo.path(),
                &url,
                &[swap(STATE, Some(&commit), None)],
                pending(),
            )
            .await
            .unwrap();
            let fetched = git
                .fetch_bongos_refs(repo.path(), &url, pending())
                .await
                .unwrap();
            assert_eq!(fetched, vec![("state".to_string(), commit.clone())]);
            let copy = git
                .rev_parse(repo.path(), "refs/bongos-remote/state")
                .await
                .unwrap();
            assert_eq!(copy, commit);
            git.push_cas(
                repo.path(),
                &url,
                &[swap(STATE, None, Some(&commit))],
                pending(),
            )
            .await
            .unwrap();
            assert_eq!(
                git.fetch_bongos_refs(repo.path(), &url, pending()).await,
                Ok(vec![])
            );
            assert!(
                git.rev_parse(repo.path(), "refs/bongos-remote/state")
                    .await
                    .is_err()
            );
        });
    }

    #[test]
    fn a_correct_lease_moves_the_ref_and_a_wrong_one_is_stale_and_changes_nothing() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, first) = local(&git, "one\n").await;
            let second = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            let third = commit_files(&git, repo.path(), &[("a.txt", "three\n")]).await;
            let url = url(remote.path());
            git.push_cas(
                repo.path(),
                &url,
                &[swap(STATE, Some(&first), None)],
                pending(),
            )
            .await
            .unwrap();
            let moved = [swap(STATE, Some(&second), Some(&first))];
            assert_eq!(
                git.push_cas(repo.path(), &url, &moved, pending()).await,
                Ok(())
            );
            assert_eq!(
                remote_ref(&git, remote.path(), STATE).await,
                Some(second.clone())
            );
            let wrong = [swap(STATE, Some(&third), Some(&first))];
            assert_eq!(
                git.push_cas(repo.path(), &url, &wrong, pending()).await,
                Err(PushFailure::Stale)
            );
            assert_eq!(remote_ref(&git, remote.path(), STATE).await, Some(second));
        });
    }

    #[test]
    fn an_atomic_push_with_one_wrong_lease_changes_neither_ref() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, first) = local(&git, "one\n").await;
            let second = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            let url = url(remote.path());
            git.push_cas(
                repo.path(),
                &url,
                &[
                    swap(STATE, Some(&first), None),
                    swap(OTHER, Some(&first), None),
                ],
                pending(),
            )
            .await
            .unwrap();
            let result = git
                .push_cas(
                    repo.path(),
                    &url,
                    &[
                        swap(STATE, Some(&second), Some(&first)),
                        swap(OTHER, Some(&second), Some(&second)),
                    ],
                    pending(),
                )
                .await;
            assert_eq!(result, Err(PushFailure::Stale));
            assert_eq!(
                remote_ref(&git, remote.path(), STATE).await,
                Some(first.clone())
            );
            assert_eq!(remote_ref(&git, remote.path(), OTHER).await, Some(first));
        });
    }

    #[test]
    fn a_missing_remote_is_unreachable_never_stale() {
        let git = git();
        block_on(async {
            let (repo, commit) = local(&git, "one\n").await;
            let gone = TempDir::new().unwrap();
            let missing = url(&gone.path().join("not-here"));
            assert_eq!(
                git.push_cas(
                    repo.path(),
                    &missing,
                    &[swap(STATE, Some(&commit), None)],
                    pending()
                )
                .await,
                Err(PushFailure::Unreachable)
            );
            assert_eq!(
                git.fetch_bongos_refs(repo.path(), &missing, pending())
                    .await,
                Err(PushFailure::Unreachable)
            );
            assert_eq!(
                git.list_remote_refs(repo.path(), &missing, &["refs/bongos/*"], pending())
                    .await,
                Err(PushFailure::Unreachable)
            );
            assert_eq!(
                git.probe_write(repo.path(), &missing, STATE, pending())
                    .await,
                Err(PushFailure::Unreachable)
            );
        });
    }

    #[test]
    fn two_callers_with_the_same_lease_get_one_success_and_one_stale() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (a, a_commit) = local(&git, "a\n").await;
            let (b, b_commit) = local(&git, "b\n").await;
            let url = url(remote.path());
            let (base_repo, base) = local(&git, "base\n").await;
            git.push_cas(
                base_repo.path(),
                &url,
                &[swap(STATE, Some(&base), None)],
                pending(),
            )
            .await
            .unwrap();
            let sequential = [
                (a.path(), swap(STATE, Some(&a_commit), Some(&base))),
                (b.path(), swap(STATE, Some(&b_commit), Some(&base))),
            ];
            let first = git
                .push_cas(sequential[0].0, &url, &[sequential[0].1.clone()], pending())
                .await;
            let second = git
                .push_cas(sequential[1].0, &url, &[sequential[1].1.clone()], pending())
                .await;
            assert_eq!(first, Ok(()));
            assert_eq!(second, Err(PushFailure::Stale));
            assert_eq!(remote_ref(&git, remote.path(), STATE).await, Some(a_commit));
        });
    }

    #[test]
    fn two_concurrent_callers_with_the_same_lease_get_one_success_and_one_stale() {
        let git = git();
        let remote = block_on(bare(&git));
        // The loser waits for the winner's ref lock instead of failing on it, so it always
        // sees the moved ref (a lease failure), whatever the interleaving.
        block_on(git.run(remote.path(), &["config", "core.filesRefLockTimeout", "-1"])).unwrap();
        let (a, a_commit) = block_on(local(&git, "a\n"));
        let (b, b_commit) = block_on(local(&git, "b\n"));
        let (base_repo, base) = block_on(local(&git, "base\n"));
        let url = url(remote.path());
        block_on(git.push_cas(
            base_repo.path(),
            &url,
            &[swap(STATE, Some(&base), None)],
            pending(),
        ))
        .unwrap();
        let results: Vec<Result<(), PushFailure>> = std::thread::scope(|scope| {
            let handles: Vec<_> = [(a.path(), &a_commit), (b.path(), &b_commit)]
                .into_iter()
                .map(|(path, commit)| {
                    let (git, url, base) = (&git, &url, &base);
                    scope.spawn(move || {
                        block_on(git.push_cas(
                            path,
                            url,
                            &[swap(STATE, Some(commit), Some(base))],
                            pending(),
                        ))
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert_eq!(
            results.iter().filter(|r| r.is_ok()).count(),
            1,
            "{results:?}"
        );
        assert_eq!(
            results
                .iter()
                .filter(|r| **r == Err(PushFailure::Stale))
                .count(),
            1,
            "{results:?}"
        );
        let winner = block_on(remote_ref(&git, remote.path(), STATE)).unwrap();
        assert!(winner == a_commit || winner == b_commit);
    }

    #[test]
    fn probe_write_succeeds_on_a_writable_remote_and_changes_nothing() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, commit) = local(&git, "one\n").await;
            let url = url(remote.path());
            assert_eq!(
                git.probe_write(repo.path(), &url, STATE, pending()).await,
                Ok(())
            );
            assert_eq!(remote_ref(&git, remote.path(), STATE).await, None);
            git.push_cas(
                repo.path(),
                &url,
                &[swap(STATE, Some(&commit), None)],
                pending(),
            )
            .await
            .unwrap();
            let second = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            assert_eq!(
                git.probe_write(repo.path(), &url, STATE, pending()).await,
                Ok(())
            );
            assert_eq!(remote_ref(&git, remote.path(), STATE).await, Some(commit));
            assert_ne!(second, "");
        });
    }

    #[test]
    fn deleting_a_ref_the_remote_no_longer_has_is_stale() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, commit) = local(&git, "one\n").await;
            let url = url(remote.path());
            git.push_cas(
                repo.path(),
                &url,
                &[swap(STATE, Some(&commit), None)],
                pending(),
            )
            .await
            .unwrap();
            let delete = [swap(STATE, None, Some(&commit))];
            assert_eq!(
                git.push_cas(repo.path(), &url, &delete, pending()).await,
                Ok(())
            );
            assert_eq!(remote_ref(&git, remote.path(), STATE).await, None);
            assert_eq!(
                git.push_cas(repo.path(), &url, &delete, pending()).await,
                Err(PushFailure::Stale)
            );
        });
    }

    #[test]
    fn no_swaps_is_no_push_and_bad_arguments_are_refused_before_git_runs() {
        let git = git();
        block_on(async {
            let (repo, commit) = local(&git, "one\n").await;
            // An unreachable remote shows that nothing ran: each call would fail otherwise.
            let gone = TempDir::new().unwrap();
            let missing = url(&gone.path().join("not-here"));
            assert_eq!(
                git.push_cas(repo.path(), &missing, &[], pending()).await,
                Ok(())
            );
            for reference in [
                "refs/heads/main",
                "refs/bongos/",
                "-refs/bongos/state",
                "refs/bongos/a:refs/bongos/b",
                "refs/bongos/a b",
                "refs/bongos/a..b",
                "refs/bongos/a\n",
            ] {
                let result = git
                    .push_cas(
                        repo.path(),
                        &missing,
                        &[swap(reference, Some(&commit), None)],
                        pending(),
                    )
                    .await;
                assert!(
                    matches!(result, Err(PushFailure::Other(_))),
                    "{reference:?}"
                );
                let probed = git
                    .probe_write(repo.path(), &missing, reference, pending())
                    .await;
                assert!(
                    matches!(probed, Err(PushFailure::Other(_))),
                    "{reference:?}"
                );
            }
            let upper = commit.to_uppercase();
            let short = &commit[..12];
            for oid in ["HEAD", "main", short, upper.as_str(), ""] {
                for bad in [swap(STATE, Some(oid), None), swap(STATE, None, Some(oid))] {
                    let result = git.push_cas(repo.path(), &missing, &[bad], pending()).await;
                    assert!(matches!(result, Err(PushFailure::Other(_))), "{oid:?}");
                }
            }
        });
    }

    const BRANCH: &str = "task-group";
    const BRANCH_REF: &str = "refs/heads/task-group";

    #[test]
    fn push_branch_cas_moves_branch_with_matching_lease() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, first) = local(&git, "one\n").await;
            let second = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            let url = url(remote.path());
            assert_eq!(
                git.push_branch_cas(repo.path(), &url, BRANCH, &first, None, pending())
                    .await,
                Ok(())
            );
            assert_eq!(
                remote_ref(&git, remote.path(), BRANCH_REF).await,
                Some(first.clone())
            );
            assert_eq!(
                git.push_branch_cas(repo.path(), &url, BRANCH, &second, Some(&first), pending())
                    .await,
                Ok(())
            );
            assert_eq!(
                remote_ref(&git, remote.path(), BRANCH_REF).await,
                Some(second)
            );
        });
    }

    #[test]
    fn push_branch_cas_with_stale_lease_is_stale_and_moves_nothing() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, first) = local(&git, "one\n").await;
            let second = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            let third = commit_files(&git, repo.path(), &[("a.txt", "three\n")]).await;
            let url = url(remote.path());
            git.push_branch_cas(repo.path(), &url, BRANCH, &second, None, pending())
                .await
                .unwrap();
            assert_eq!(
                git.push_branch_cas(repo.path(), &url, BRANCH, &third, Some(&first), pending())
                    .await,
                Err(PushFailure::Stale)
            );
            assert_eq!(
                remote_ref(&git, remote.path(), BRANCH_REF).await,
                Some(second)
            );
        });
    }

    #[test]
    fn push_branch_cas_with_absent_lease_creates_only_a_missing_branch() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, first) = local(&git, "one\n").await;
            let second = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            let url = url(remote.path());
            assert_eq!(remote_ref(&git, remote.path(), BRANCH_REF).await, None);
            assert_eq!(
                git.push_branch_cas(repo.path(), &url, BRANCH, &first, None, pending())
                    .await,
                Ok(())
            );
            assert_eq!(
                remote_ref(&git, remote.path(), BRANCH_REF).await,
                Some(first.clone())
            );
            assert_eq!(
                git.push_branch_cas(repo.path(), &url, BRANCH, &second, None, pending())
                    .await,
                Err(PushFailure::Stale)
            );
            assert_eq!(
                remote_ref(&git, remote.path(), BRANCH_REF).await,
                Some(first)
            );
        });
    }

    #[test]
    fn push_branch_cas_refuses_bad_branch_names_and_object_ids_before_git_runs() {
        let git = git();
        block_on(async {
            let (repo, commit) = local(&git, "one\n").await;
            // An unreachable remote shows that nothing ran: each call would fail otherwise.
            let gone = TempDir::new().unwrap();
            let missing = url(&gone.path().join("not-here"));
            for branch in [
                "",
                "-main",
                "a:b",
                "a..b",
                "a b",
                "a\tb",
                "a\n",
                "a\u{7f}b",
                "a\u{1}b",
                ".hidden",
                "a/.hidden",
                "a@{1}",
                "a.lock",
                "a/b.lock/c",
                "a/",
                "a.",
                "a//b",
                "/a",
                "a~1",
                "a^",
                "a?",
                "a*",
                "a[b",
                "a\\b",
                "refs/heads/main",
                "HEAD",
                "@",
            ] {
                let result = git
                    .push_branch_cas(repo.path(), &missing, branch, &commit, None, pending())
                    .await;
                assert!(matches!(result, Err(PushFailure::Other(_))), "{branch:?}");
                assert!(!crate::is_valid_branch_name(branch), "{branch:?}");
            }
            // The names the landing and the handoff push stay valid.
            for branch in ["main", "master", BRANCH, "work/t-1", "feature/x.y", "a@b"] {
                assert!(crate::is_valid_branch_name(branch), "{branch:?}");
            }
            let upper = commit.to_uppercase();
            let short = &commit[..12];
            for oid in ["HEAD", "main", short, upper.as_str(), ""] {
                let as_new = git
                    .push_branch_cas(repo.path(), &missing, BRANCH, oid, None, pending())
                    .await;
                assert!(matches!(as_new, Err(PushFailure::Other(_))), "{oid:?}");
                let as_expected = git
                    .push_branch_cas(repo.path(), &missing, BRANCH, &commit, Some(oid), pending())
                    .await;
                assert!(matches!(as_expected, Err(PushFailure::Other(_))), "{oid:?}");
            }
            // A good call against the same remote does reach git and is unreachable.
            assert_eq!(
                git.push_branch_cas(repo.path(), &missing, BRANCH, &commit, None, pending())
                    .await,
                Err(PushFailure::Unreachable)
            );
        });
    }

    #[test]
    fn push_branch_cas_second_caller_with_the_same_lease_is_stale() {
        let git = git();
        block_on(async {
            let remote = bare(&git).await;
            let (repo, first) = local(&git, "one\n").await;
            let second = commit_files(&git, repo.path(), &[("a.txt", "two\n")]).await;
            let third = commit_files(&git, repo.path(), &[("a.txt", "three\n")]).await;
            let url = url(remote.path());
            git.push_branch_cas(repo.path(), &url, BRANCH, &first, None, pending())
                .await
                .unwrap();
            assert_eq!(
                git.push_branch_cas(repo.path(), &url, BRANCH, &second, Some(&first), pending())
                    .await,
                Ok(())
            );
            assert_eq!(
                git.push_branch_cas(repo.path(), &url, BRANCH, &third, Some(&first), pending())
                    .await,
                Err(PushFailure::Stale)
            );
            assert_eq!(
                remote_ref(&git, remote.path(), BRANCH_REF).await,
                Some(second)
            );
        });
    }

    #[test]
    fn push_branch_cas_to_a_missing_remote_is_unreachable_never_stale() {
        let git = git();
        block_on(async {
            let (repo, commit) = local(&git, "one\n").await;
            let gone = TempDir::new().unwrap();
            let missing = url(&gone.path().join("not-here"));
            for expected in [None, Some(commit.as_str())] {
                assert_eq!(
                    git.push_branch_cas(
                        repo.path(),
                        &missing,
                        BRANCH,
                        &commit,
                        expected,
                        pending()
                    )
                    .await,
                    Err(PushFailure::Unreachable)
                );
            }
            assert!(!gone.path().join("not-here").exists());
        });
    }

    #[test]
    fn push_failures_are_classified_from_sample_output() {
        let stale =
            "To /r\n!\trefs/bongos/state:refs/bongos/state\t[rejected] (stale info)\nDone\n";
        assert_eq!(
            classify_push_failure(false, stale, "error: failed to push some refs to '/r'"),
            PushFailure::Stale
        );
        let lock = "remote: error: cannot lock ref 'refs/bongos/state': is at aa but expected bb\nerror: failed to push some refs to '/r'";
        assert_eq!(classify_push_failure(false, "", lock), PushFailure::Stale);
        // A lock another writer holds is a write lost to it: retried, never fatal.
        for text in [
            "remote: error: cannot lock ref 'refs/bongos/state': Unable to create '/r/refs/bongos/state.lock': File exists.\nerror: failed to push some refs to '/r'",
            "remote: error: cannot lock ref 'refs/bongos/state/v1/lane/hosted-build-1/build-1': Unable to create '/r/refs/bongos/state/v1/lane/hosted-build-1/build-1.lock': File exists.\nerror: failed to push some refs to '/r'",
            "error: cannot lock ref 'refs/bongos-remote/state/v1/lane/hosted-build-1/build-1': is at aa but expected bb",
            "error: Unable to create '/r/packed-refs.lock': File exists.",
        ] {
            assert_eq!(
                classify_push_failure(false, "", text),
                PushFailure::Stale,
                "{text}"
            );
        }
        // A ref-name clash or an unresolvable reference never heals by retrying.
        for text in [
            "remote: error: cannot lock ref 'refs/bongos/state/x': 'refs/bongos/state' exists; cannot create 'refs/bongos/state/x'",
            "error: cannot lock ref 'refs/bongos-remote/state': unable to resolve reference",
        ] {
            assert!(
                matches!(
                    classify_push_failure(false, "", text),
                    PushFailure::Other(_)
                ),
                "{text}"
            );
        }
        let refused = "remote: error: cannot lock ref 'refs/bongos/state': Unable to create '/r/refs/bongos/state.lock': Permission denied";
        assert_eq!(
            classify_push_failure(false, "", refused),
            PushFailure::Denied
        );
        let fetch_first = "!\trefs/bongos/s:refs/bongos/s\t[rejected] (fetch first)\n";
        assert_eq!(
            classify_push_failure(false, fetch_first, ""),
            PushFailure::Stale
        );
        // The words "stale" and "rejected" elsewhere do not make a missing path stale.
        let missing = "fatal: '/x' does not appear to be a git repository\nfatal: Could not read from remote repository.\nstale rejected";
        assert_eq!(
            classify_push_failure(false, "", missing),
            PushFailure::Unreachable
        );
        for text in [
            "fatal: unable to access 'https://h/r.git/': Could not resolve host: h",
            "ssh: connect to host h port 22: Connection refused\nfatal: Could not read from remote repository.",
            "fatal: unable to access 'https://h/': Connection timed out after 1 milliseconds",
        ] {
            assert_eq!(
                classify_push_failure(false, "", text),
                PushFailure::Unreachable
            );
        }
        for text in [
            "git@h: Permission denied (publickey).\nfatal: Could not read from remote repository.",
            "fatal: Authentication failed for 'https://h/r.git/'",
            "fatal: unable to access 'https://h/r.git/': The requested URL returned error: 403",
            "remote: error: access denied\n ! [remote rejected] x -> y (pre-receive hook declined)",
            "remote: not authorized",
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled",
        ] {
            assert_eq!(classify_push_failure(false, "", text), PushFailure::Denied);
        }
        assert_eq!(
            classify_push_failure(false, "", "fatal: something odd"),
            PushFailure::Other("fatal: something odd".to_string())
        );
    }
}

mod hostile_environment {
    use super::*;
    use bongos_git::testing::{WORK_VARIABLE, hostile_child, in_hostile_child, passed};
    use futures::future::{pending, ready};

    const TEST: &str = "git_tests::hostile_environment::runner_acts_on_its_own_repository";

    /// Regression pin: the runner's entry points, run in a child whose environment really holds
    /// variables naming a decoy repository, act on the repository they are given.
    #[test]
    fn runner_acts_on_its_own_repository() {
        if in_hostile_child() {
            let work = std::path::PathBuf::from(std::env::var_os(WORK_VARIABLE).unwrap());
            let remote = work.parent().unwrap().join("remote");
            let index_dir = TempDir::new().unwrap();
            let index = index_dir.path().join("index");
            let job = TempDir::new().unwrap();
            let job = std::fs::canonicalize(job.path()).unwrap();
            let roots = std::sync::Arc::new(util::job_roots::JobRoots::new(
                &job.join("registry").join("roots.json"),
            ));
            let git = git().with_job_roots(roots.clone());
            block_on(async {
                let top = git.run(&work, &["rev-parse", "--show-toplevel"]).await;
                let expected = work.canonicalize().unwrap();
                assert_eq!(
                    std::path::Path::new(&top.unwrap()).canonicalize().unwrap(),
                    expected
                );

                git.run_on_index(&work, &index, &["read-tree", "HEAD"], None)
                    .await
                    .unwrap();
                let listed = git
                    .run_on_index(&work, &index, &["ls-files"], None)
                    .await
                    .unwrap();
                assert_eq!(String::from_utf8_lossy(&listed).trim(), "a.txt");

                let refspecs = ["+refs/heads/main:refs/remotes/up/main".to_string()];
                git.fetch_refspecs(&work, &remote.to_string_lossy(), &refspecs, pending())
                    .await
                    .unwrap();
                assert_eq!(
                    git.rev_parse(&work, "refs/remotes/up/main").await.unwrap(),
                    git.rev_parse(&remote, "main").await.unwrap()
                );

                let refused = job.join("repository");
                std::fs::create_dir_all(&refused).unwrap();
                git.init_repo(&refused, "main").await.unwrap();
                roots
                    .register(&job, &[], util::job_roots::RootLifetime::Permanent)
                    .unwrap();
                let error = git.run(&refused, &["status"]).await.unwrap_err();
                assert!(matches!(error, GitError::Refused { .. }), "{error}");
                let error = git
                    .run_on_index(&refused, &index, &["ls-files"], None)
                    .await
                    .unwrap_err();
                assert!(matches!(error, GitError::Refused { .. }), "{error}");
                let error = git
                    .fetch_refspecs(&refused, "origin", &refspecs, pending())
                    .await
                    .unwrap_err();
                assert!(matches!(error, GitError::Refused { .. }), "{error}");
            });
            return;
        }
        let dir = TempDir::new().unwrap();
        let [work, decoy, remote] = ["work", "decoy", "remote"].map(|name| dir.path().join(name));
        block_on(async {
            for path in [&work, &decoy, &remote] {
                std::fs::create_dir_all(path).unwrap();
                git().init_repo(path, "main").await.unwrap();
                commit_files(&git(), path, &[("a.txt", "a\n")]).await;
            }
        });
        let output = hostile_child(TEST, &decoy, &work);
        assert!(
            passed(&output),
            "the child run failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_bounded_run_whose_timeout_resolves_is_stopped_and_reported() {
        let dir = TempDir::new().unwrap();
        let work = dir.path().join("work");
        let remote = dir.path().join("remote");
        let git = git();
        block_on(async {
            for path in [&work, &remote] {
                std::fs::create_dir_all(path).unwrap();
                git.init_repo(path, "main").await.unwrap();
            }
            git.run(
                &work,
                &["config", "remote.slow.url", &remote.to_string_lossy()],
            )
            .await
            .unwrap();
            // The upload-pack program waits on stdin (the shell comment drops the path git
            // appends); only the timeout ends it, and it exits when git's pipe closes.
            git.run(
                &work,
                &["config", "remote.slow.uploadpack", "cat >/dev/null #"],
            )
            .await
            .unwrap();
            let error = git
                .fetch_refspecs(
                    &work,
                    "slow",
                    &["+refs/heads/*:refs/remotes/slow/*".to_string()],
                    ready(()),
                )
                .await
                .unwrap_err();
            assert_eq!(
                error.to_string(),
                "git -c protocol.ext.allow=never fetch -q --no-tags -- slow +refs/heads/*:refs/remotes/slow/* failed: timed out; the git process was stopped"
            );
        });
    }
}
