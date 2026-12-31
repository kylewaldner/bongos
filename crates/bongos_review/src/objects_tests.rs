//! Tests of the object store against real git and a local directory standing in for GitHub.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_git::testing::{hostile_child, in_hostile_child, passed};
use bongos_review_model::{FileStatus, PrKey, parse_pr_ref};
use bongos_test_support::git::{Isolation, TempRepo};

use crate::objects::{
    Blob, DiffBase, FetchRequest, ObjectStore, ObjectsError, ReviewRef, Store, review_ref,
};

pub(crate) const PR: u64 = 2;

pub(crate) struct Fixture {
    repo: TempRepo,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        // The repository's work tree is the seed; the bare remote and mirrors sit beside it.
        let fixture = Self {
            repo: TempRepo::new(),
        };
        std::fs::create_dir_all(fixture.remote().parent().unwrap()).unwrap();
        fixture.git(
            fixture.root(),
            &[
                "init",
                "--bare",
                "-b",
                "main",
                fixture.remote().to_str().unwrap(),
            ],
        );
        for (key, value) in [
            ("uploadpack.allowFilter", "true"),
            ("uploadpack.allowAnySHA1InWant", "true"),
        ] {
            fixture.git(&fixture.remote(), &["config", key, value]);
        }
        fixture
    }

    fn root(&self) -> &Path {
        self.repo.path().parent().unwrap()
    }

    pub(crate) fn envs(&self) -> Vec<(&'static str, String)> {
        let mut envs: Vec<(&'static str, String)> = self
            .repo
            .env()
            .into_iter()
            .map(|(key, value)| (key, value.to_string_lossy().into_owned()))
            .collect();
        envs.push(("GIT_TERMINAL_PROMPT", "0".into()));
        envs
    }

    /// The "GitHub": `<base>/acme/widgets.git`.
    pub(crate) fn base(&self) -> PathBuf {
        self.root().join("github")
    }

    pub(crate) fn remote(&self) -> PathBuf {
        self.base().join("acme").join("widgets.git")
    }

    /// A clone the commits are made in, pushed to the remote.
    pub(crate) fn seed(&self) -> PathBuf {
        self.repo.path().to_path_buf()
    }

    pub(crate) fn mirrors(&self) -> PathBuf {
        self.root().join("mirrors")
    }

    pub(crate) fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.repo.git_in(dir, args)
    }

    pub(crate) fn commit(&self, files: &[(&str, &[u8])], message: &str) -> String {
        for (path, content) in files {
            let full = self.seed().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
        self.git(&self.seed(), &["add", "--all"]);
        self.git(&self.seed(), &["commit", "-m", message]);
        self.git(&self.seed(), &["rev-parse", "HEAD"])
    }

    pub(crate) fn push(&self, commit: &str, reference: &str) {
        let spec = format!("+{commit}:{reference}");
        self.git(
            &self.seed(),
            &["push", self.remote().to_str().unwrap(), &spec],
        );
    }

    /// `main` with `base.txt`, `parent` adding `parent.txt`, and pull request 2 on `parent`
    /// adding `child.txt`. Returns the head of the pull request.
    pub(crate) fn stack(&self) -> String {
        let main = self.commit(&[("base.txt", b"base\n")], "base");
        self.push(&main, "refs/heads/main");
        self.git(&self.seed(), &["checkout", "-b", "parent"]);
        let parent = self.commit(&[("parent.txt", b"parent\n")], "parent");
        self.push(&parent, "refs/heads/parent");
        self.git(&self.seed(), &["checkout", "-b", "child"]);
        let child = self.commit(&[("child.txt", b"child\n")], "child");
        self.push(&child, &format!("refs/pull/{PR}/head"));
        child
    }

    pub(crate) fn store(&self) -> ObjectStore {
        let mut store = ObjectStore::new("git", self.mirrors())
            .with_clone_base(format!("file://{}", self.base().display()));
        for (key, value) in self.envs() {
            store = store.with_env(key, value);
        }
        store
    }

    pub(crate) fn mirror_path(&self) -> PathBuf {
        self.mirrors().join("acme").join("widgets.git")
    }
}

pub(crate) fn pr() -> PrKey {
    parse_pr_ref(&format!("acme/widgets#{PR}")).unwrap()
}

fn request<'a>(base: &'a str, trunk: Option<&'a str>, head: &'a str) -> FetchRequest<'a> {
    FetchRequest {
        base,
        trunk,
        expected_head: head,
    }
}

async fn mirror_with_fetch(
    fixture: &Fixture,
    store: &ObjectStore,
    head: &str,
) -> (Store, crate::objects::Fetched) {
    let mirror = store.resolve_store(&pr(), None).await.unwrap();
    let fetched = store
        .fetch_pr(&mirror, &pr(), request("parent", Some("main"), head))
        .await
        .unwrap();
    let _ = fixture;
    (mirror, fetched)
}

fn paths(files: &[bongos_review_model::PrFile]) -> Vec<&str> {
    files.iter().map(|file| file.path.as_str()).collect()
}

#[test]
fn a_stacked_list_leaves_out_the_parents_files_and_trunk_includes_them() {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let store = fixture.store();
    smol::block_on(async {
        let (mirror, fetched) = mirror_with_fetch(&fixture, &store, &head).await;
        assert_eq!(fetched.head, head);
        assert!(fetched.trunk.is_some());
        let own = store.pr_files(&mirror, &pr(), DiffBase::Own).await.unwrap();
        assert_eq!(paths(&own), ["child.txt"]);
        assert_eq!(own[0].status, FileStatus::Added);
        assert_eq!(own[0].added, 1);
        let trunk = store
            .pr_files(&mirror, &pr(), DiffBase::Trunk)
            .await
            .unwrap();
        assert_eq!(paths(&trunk), ["child.txt", "parent.txt"]);
    });
}

#[test]
fn a_rename_keeps_both_paths() {
    let fixture = Fixture::new();
    let content = "line of text that is long enough to be recognized as a rename\n".repeat(20);
    let main = fixture.commit(&[("old/name.txt", content.as_bytes())], "base");
    fixture.push(&main, "refs/heads/main");
    fixture.git(&fixture.seed(), &["mv", "old/name.txt", "new_name.txt"]);
    fixture.git(&fixture.seed(), &["commit", "-m", "rename"]);
    let head = fixture.git(&fixture.seed(), &["rev-parse", "HEAD"]);
    fixture.push(&head, &format!("refs/pull/{PR}/head"));
    let store = fixture.store();
    smol::block_on(async {
        let mirror = store.resolve_store(&pr(), None).await.unwrap();
        store
            .fetch_pr(&mirror, &pr(), request("main", None, &head))
            .await
            .unwrap();
        let files = store.pr_files(&mirror, &pr(), DiffBase::Own).await.unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].status, FileStatus::Renamed);
        assert_eq!(files[0].path, "new_name.txt");
        assert_eq!(files[0].old_path.as_deref(), Some("old/name.txt"));
    });
}

#[test]
fn a_binary_file_is_flagged() {
    let fixture = Fixture::new();
    let main = fixture.commit(&[("a.txt", b"a\n")], "base");
    fixture.push(&main, "refs/heads/main");
    let head = fixture.commit(
        &[
            ("logo.bin", &[0, 159, 146, 150, 0, 255, 0]),
            ("b.txt", b"b\n"),
        ],
        "add a binary",
    );
    fixture.push(&head, &format!("refs/pull/{PR}/head"));
    let store = fixture.store();
    smol::block_on(async {
        let mirror = store.resolve_store(&pr(), None).await.unwrap();
        store
            .fetch_pr(&mirror, &pr(), request("main", None, &head))
            .await
            .unwrap();
        let files = store.pr_files(&mirror, &pr(), DiffBase::Own).await.unwrap();
        let binary = files.iter().find(|file| file.path == "logo.bin").unwrap();
        assert!(binary.binary);
        assert_eq!((binary.added, binary.removed), (0, 0));
        let text = files.iter().find(|file| file.path == "b.txt").unwrap();
        assert!(!text.binary);
    });
}

#[test]
fn a_moved_head_is_fetched_again_once() {
    let fixture = Fixture::new();
    fixture.stack();
    let new = fixture.commit(&[("later.txt", b"later\n")], "later");
    fixture.push(&new, "refs/heads/spare");
    let attempts = Arc::new(AtomicUsize::new(0));
    let remote = fixture.remote();
    let advance = {
        let attempts = attempts.clone();
        let isolation = Isolation::new();
        let new = new.clone();
        move |attempt: usize| {
            attempts.fetch_add(1, Ordering::SeqCst);
            if attempt == 1 {
                // The pull request's head moves between the first fetch and the second.
                let head = format!("refs/pull/{PR}/head");
                isolation.git_in(&remote, &["update-ref", &head, &new]);
            }
        }
    };
    let store = fixture.store().with_before_fetch(advance);
    smol::block_on(async {
        let mirror = store.resolve_store(&pr(), None).await.unwrap();
        let fetched = store
            .fetch_pr(&mirror, &pr(), request("parent", None, &new))
            .await
            .unwrap();
        assert_eq!(fetched.head, new);
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn a_head_that_never_matches_is_an_error_after_one_repeat() {
    let fixture = Fixture::new();
    fixture.stack();
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = attempts.clone();
    let store = fixture.store().with_before_fetch(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    });
    let wanted = "3".repeat(40);
    smol::block_on(async {
        let mirror = store.resolve_store(&pr(), None).await.unwrap();
        let error = store
            .fetch_pr(&mirror, &pr(), request("parent", None, &wanted))
            .await
            .unwrap_err();
        assert!(
            matches!(&error, ObjectsError::HeadMoved { expected, .. } if *expected == wanted),
            "{error}"
        );
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn a_fetch_into_the_users_clone_touches_nothing_of_theirs() {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let clone = fixture.root().join("user");
    fixture.git(
        fixture.root(),
        &[
            "clone",
            fixture.remote().to_str().unwrap(),
            clone.to_str().unwrap(),
        ],
    );
    std::fs::write(clone.join("scratch.txt"), "uncommitted\n").unwrap();
    fixture.git(&clone, &["add", "scratch.txt"]);
    std::fs::write(clone.join("base.txt"), "edited\n").unwrap();
    let snapshot = || {
        [
            fixture.git(&clone, &["branch", "-a", "-v"]),
            fixture.git(&clone, &["symbolic-ref", "HEAD"]),
            fixture.git(&clone, &["rev-parse", "HEAD"]),
            fixture.git(&clone, &["ls-files", "-s"]),
            fixture.git(&clone, &["status", "--porcelain"]),
            fixture.git(
                &clone,
                &[
                    "for-each-ref",
                    "--format=%(refname) %(objectname)",
                    "refs/heads",
                    "refs/remotes",
                    "refs/tags",
                ],
            ),
            std::fs::read_to_string(clone.join(".git/config")).unwrap(),
            std::fs::read_to_string(clone.join("base.txt")).unwrap(),
            clone.join(".git/FETCH_HEAD").exists().to_string(),
        ]
    };
    let before = snapshot();
    let store = fixture.store();
    smol::block_on(async {
        let user = store
            .resolve_store(&pr(), Some(clone.clone()))
            .await
            .unwrap();
        assert!(!user.is_mirror());
        let fetched = store
            .fetch_pr(&user, &pr(), request("parent", Some("main"), &head))
            .await
            .unwrap();
        assert_eq!(fetched.head, head);
    });
    assert_eq!(snapshot(), before);
    // The hidden refs are there.
    fixture.git(
        &clone,
        &["rev-parse", "--verify", &review_ref(PR, ReviewRef::Head)],
    );
    assert!(!fixture.mirror_path().exists());
}

#[test]
fn a_bad_ref_is_refused_before_git_runs() {
    let fixture = Fixture::new();
    let nowhere = fixture.root().join("no-such-git");
    let mut store = ObjectStore::new(&nowhere, fixture.mirrors());
    store = store.with_clone_base(fixture.base().display().to_string());
    let clone = fixture.root().join("user");
    let head = "a".repeat(40);
    smol::block_on(async {
        // Resolving to the user's clone runs nothing.
        let user = store.resolve_store(&pr(), Some(clone)).await.unwrap();
        for bad in [
            "-oops",
            "--upload-pack=x",
            "a..b",
            "x y",
            "",
            "a:b",
            "x.lock",
        ] {
            let error = store
                .fetch_pr(&user, &pr(), request(bad, None, &head))
                .await
                .unwrap_err();
            assert!(
                matches!(error, ObjectsError::InvalidRef { .. }),
                "{bad}: {error}"
            );
            let error = store
                .fetch_pr(&user, &pr(), request("main", Some(bad), &head))
                .await
                .unwrap_err();
            assert!(
                matches!(error, ObjectsError::InvalidRef { .. }),
                "{bad}: {error}"
            );
        }
        let error = store
            .fetch_pr(&user, &pr(), request("main", None, "--oops"))
            .await
            .unwrap_err();
        assert!(matches!(error, ObjectsError::InvalidOid(_)));
        // The same call with a good ref does try to run git, which proves the check is what
        // stopped the others.
        let error = store
            .fetch_pr(&user, &pr(), request("main", None, &head))
            .await
            .unwrap_err();
        assert!(matches!(error, ObjectsError::Spawn { .. }), "{error}");
    });
}

#[test]
fn a_fresh_mirror_is_partial_and_lacks_blobs() {
    let fixture = Fixture::new();
    fixture.stack();
    let store = fixture.store();
    let mirror = smol::block_on(store.resolve_store(&pr(), None)).unwrap();
    let listing = fixture.git(
        mirror.path(),
        &["rev-list", "--objects", "--missing=print", "HEAD"],
    );
    let missing = listing.lines().filter(|line| line.starts_with('?')).count();
    assert!(missing > 0, "no blob is missing from the mirror: {listing}");
}

#[test]
fn a_mirror_is_made_once_under_the_mirror_dir() {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let store = fixture.store();
    let other = store.clone();
    let key = pr();
    let (first, second) = smol::block_on(async {
        futures::join!(
            store.resolve_store(&key, None),
            other.resolve_store(&key, None)
        )
    });
    let (first, second) = (first.unwrap(), second.unwrap());
    assert_eq!(first, second);
    assert!(first.is_mirror());
    assert_eq!(first.path(), fixture.mirror_path());
    assert!(first.path().join("HEAD").exists());
    assert_eq!(store.clone_count(), 1);
    // The mirror works.
    smol::block_on(async {
        let fetched = store
            .fetch_pr(&first, &pr(), request("parent", None, &head))
            .await
            .unwrap();
        assert_eq!(fetched.head, head);
    });
    // A later call finds it and clones nothing.
    smol::block_on(store.resolve_store(&pr(), None)).unwrap();
    assert_eq!(store.clone_count(), 1);
}

#[test]
fn a_stale_lock_file_is_reported_with_its_path_and_left_alone() {
    let fixture = Fixture::new();
    let first = fixture.stack();
    let store = fixture.store();
    smol::block_on(async {
        let mirror = store.resolve_store(&pr(), None).await.unwrap();
        store
            .fetch_pr(&mirror, &pr(), request("parent", None, &first))
            .await
            .unwrap();
        let next = fixture.commit(&[("next.txt", b"next\n")], "next");
        fixture.push(&next, &format!("refs/pull/{PR}/head"));
        let lock = mirror.path().join("refs/bongos/review/2/head.lock");
        std::fs::write(&lock, "").unwrap();
        let error = store
            .fetch_pr(&mirror, &pr(), request("parent", None, &next))
            .await
            .unwrap_err();
        match error {
            ObjectsError::LockFile { path } => {
                assert_eq!(path.canonicalize().unwrap(), lock.canonicalize().unwrap());
            }
            other => panic!("expected a lock error, got {other}"),
        }
        assert!(lock.exists(), "the lock file must not be deleted");
    });
}

#[test]
fn a_failed_fetch_names_the_remote_and_keeps_the_refs_of_the_last_good_one() {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let store = fixture.store();
    smol::block_on(async {
        let (mirror, _) = mirror_with_fetch(&fixture, &store, &head).await;
        let before = fixture.git(
            mirror.path(),
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/bongos",
            ],
        );
        assert!(before.contains("/head"));
        std::fs::rename(fixture.base().join("acme"), fixture.base().join("moved")).unwrap();
        let error = store
            .fetch_pr(&mirror, &pr(), request("parent", Some("main"), &head))
            .await
            .unwrap_err();
        match &error {
            ObjectsError::Fetch { remote, .. } => {
                assert!(remote.ends_with("acme/widgets.git"), "{remote}");
            }
            other => panic!("expected a fetch error, got {other}"),
        }
        assert!(error.to_string().contains("acme/widgets.git"));
        let after = fixture.git(
            mirror.path(),
            &[
                "for-each-ref",
                "--format=%(refname) %(objectname)",
                "refs/bongos",
            ],
        );
        // Nothing the last good fetch made is gone or changed (prev-head may have been added).
        for line in before.lines() {
            assert!(after.lines().any(|kept| kept == line), "{line} is gone");
        }
    });
}

#[test]
fn review_refs_can_be_deleted() {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let store = fixture.store();
    smol::block_on(async {
        let (mirror, _) = mirror_with_fetch(&fixture, &store, &head).await;
        // A fetch of a moved head makes prev-head.
        let next = fixture.commit(&[("next.txt", b"next\n")], "next");
        fixture.push(&next, &format!("refs/pull/{PR}/head"));
        store
            .fetch_pr(&mirror, &pr(), request("parent", Some("main"), &next))
            .await
            .unwrap();
        let listing = |fixture: &Fixture| {
            fixture.git(
                mirror.path(),
                &["for-each-ref", "--format=%(refname)", "refs/bongos"],
            )
        };
        assert_eq!(listing(&fixture).lines().count(), 4);
        store.delete_prev_head(&mirror, &pr()).await.unwrap();
        assert_eq!(listing(&fixture).lines().count(), 3);
        store.delete_review_refs(&mirror, &pr()).await.unwrap();
        assert_eq!(listing(&fixture), "");
    });
}

#[test]
fn blobs_are_read_by_oid_and_generated_files_are_found() {
    let fixture = Fixture::new();
    let main = fixture.commit(&[("a.txt", b"a\n")], "base");
    fixture.push(&main, "refs/heads/main");
    let big = vec![b'x'; 300_000];
    let head = fixture.commit(
        &[
            (".gitattributes", b"gen.txt linguist-generated\n"),
            ("gen.txt", b"generated\n"),
            ("hand.txt", b"hand\n"),
            ("big.txt", &big),
        ],
        "add",
    );
    fixture.push(&head, &format!("refs/pull/{PR}/head"));
    let small_oid = fixture.git(&fixture.seed(), &["rev-parse", "HEAD:hand.txt"]);
    let big_oid = fixture.git(&fixture.seed(), &["rev-parse", "HEAD:big.txt"]);
    let store = fixture.store();
    smol::block_on(async {
        let mirror = store.resolve_store(&pr(), None).await.unwrap();
        store
            .fetch_pr(&mirror, &pr(), request("main", None, &head))
            .await
            .unwrap();
        let files = store.pr_files(&mirror, &pr(), DiffBase::Own).await.unwrap();
        let all: Vec<String> = files.iter().map(|file| file.path.clone()).collect();
        let generated = store.generated_paths(&mirror, &pr(), &all).await.unwrap();
        assert_eq!(generated.len(), 1);
        assert!(generated.contains("gen.txt"));

        let mut reader = store.blob_reader(&mirror).unwrap();
        assert_eq!(
            reader.read(&small_oid, 1000).await.unwrap(),
            Blob::Data(b"hand\n".to_vec())
        );
        assert_eq!(
            reader.read(&big_oid, 1000).await.unwrap(),
            Blob::TooLarge { size: 300_000 }
        );
        // The stream is still in step after the skipped blob.
        assert_eq!(
            reader.read(&big_oid, 1_000_000).await.unwrap(),
            Blob::Data(big.clone())
        );
        assert_eq!(
            reader.read(&"5".repeat(40), 1000).await.unwrap(),
            Blob::Missing
        );
        assert!(matches!(
            reader.read("not an oid\nx", 1000).await,
            Err(ObjectsError::InvalidOid(_))
        ));
        assert_eq!(
            reader.read(&small_oid, 1000).await.unwrap(),
            Blob::Data(b"hand\n".to_vec())
        );
    });
}

fn refs_of(fixture: &Fixture, mirror: &Store) -> String {
    fixture.git(
        mirror.path(),
        &[
            "for-each-ref",
            "--format=%(refname) %(objectname)",
            "refs/bongos",
        ],
    )
}

#[test]
fn prev_head_is_set_only_by_a_verified_fetch_of_a_new_head() {
    let fixture = Fixture::new();
    let first = fixture.stack();
    let store = fixture.store();
    let head_ref = review_ref(PR, ReviewRef::Head);
    let prev_ref = review_ref(PR, ReviewRef::PrevHead);
    smol::block_on(async {
        let (mirror, _) = mirror_with_fetch(&fixture, &store, &first).await;
        // The same head again: no prev-head.
        store
            .fetch_pr(&mirror, &pr(), request("parent", None, &first))
            .await
            .unwrap();
        assert!(!refs_of(&fixture, &mirror).contains("prev-head"));

        // A head that does not match what was expected changes no ref, and leaves no temporary.
        let next = fixture.commit(&[("next.txt", b"next\n")], "next");
        fixture.push(&next, &format!("refs/pull/{PR}/head"));
        let before = refs_of(&fixture, &mirror);
        let wanted = "3".repeat(40);
        let error = store
            .fetch_pr(&mirror, &pr(), request("parent", None, &wanted))
            .await
            .unwrap_err();
        assert!(matches!(error, ObjectsError::HeadMoved { .. }), "{error}");
        assert_eq!(refs_of(&fixture, &mirror), before);
        assert_eq!(fixture.git(mirror.path(), &["rev-parse", &head_ref]), first);

        // A failed fetch changes no ref either.
        std::fs::rename(fixture.base().join("acme"), fixture.base().join("moved")).unwrap();
        store
            .fetch_pr(&mirror, &pr(), request("parent", None, &next))
            .await
            .unwrap_err();
        std::fs::rename(fixture.base().join("moved"), fixture.base().join("acme")).unwrap();
        assert_eq!(refs_of(&fixture, &mirror), before);

        // A verified new head moves the old one to prev-head.
        store
            .fetch_pr(&mirror, &pr(), request("parent", None, &next))
            .await
            .unwrap();
        assert_eq!(fixture.git(mirror.path(), &["rev-parse", &head_ref]), next);
        assert_eq!(fixture.git(mirror.path(), &["rev-parse", &prev_ref]), first);
        assert!(!refs_of(&fixture, &mirror).contains("incoming"));
    });
}

#[test]
fn inherited_git_environment_that_redirects_git_is_scrubbed() {
    let names = [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
        "GIT_NAMESPACE",
        "GIT_CONFIG_PARAMETERS",
        "GIT_CONFIG_COUNT",
        "GIT_CONFIG_KEY_0",
        "GIT_CONFIG_VALUE_7",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
        "GIT_NO_LAZY_FETCH",
        "GIT_REPLACE_REF_BASE",
        "GIT_NO_REPLACE_OBJECTS",
        "GIT_GRAFT_FILE",
        "GIT_SHALLOW_FILE",
        "GIT_QUARANTINE_PATH",
    ];
    let kept = ["PATH", "HOME", "GIT_AUTHOR_NAME", "GIT_CONFIG_GLOBAL"];
    let all = names.iter().chain(&kept).map(std::ffi::OsString::from);
    let scrubbed = crate::objects::inherited_git_vars(all);
    assert_eq!(scrubbed.len(), names.len());
    for name in names {
        assert!(scrubbed.iter().any(|scrubbed| scrubbed == name), "{name}");
    }
}

#[test]
fn a_tree_oid_is_not_a_blob() {
    let fixture = Fixture::new();
    let head = fixture.stack();
    let store = fixture.store();
    let tree = fixture.git(&fixture.seed(), &["rev-parse", "HEAD^{tree}"]);
    let blob = fixture.git(&fixture.seed(), &["rev-parse", "HEAD:child.txt"]);
    smol::block_on(async {
        let (mirror, _) = mirror_with_fetch(&fixture, &store, &head).await;
        let mut reader = store.blob_reader(&mirror).unwrap();
        assert_eq!(reader.read(&tree, 1_000_000).await.unwrap(), Blob::Missing);
        assert_eq!(reader.read(&tree, 1).await.unwrap(), Blob::Missing);
        // The stream is still in step.
        assert_eq!(
            reader.read(&blob, 1000).await.unwrap(),
            Blob::Data(b"child\n".to_vec())
        );
    });
}

#[test]
fn a_set_mirror_dir_setting_is_used() {
    use crate::objects::mirror_dir_for;
    let (home, data) = (Path::new("/home/me"), Path::new("/data"));
    assert_eq!(
        mirror_dir_for(Some("/mirrors"), home, data),
        PathBuf::from("/mirrors")
    );
    assert_eq!(
        mirror_dir_for(Some("~/mirrors"), home, data),
        PathBuf::from("/home/me/mirrors")
    );
    assert_eq!(
        mirror_dir_for(None, home, data),
        crate::objects::default_mirror_dir(data)
    );
    assert_eq!(
        mirror_dir_for(Some("  "), home, data),
        crate::objects::default_mirror_dir(data)
    );
}

#[test]
fn the_default_mirror_dir_is_under_the_data_dir() {
    assert!(crate::objects::default_mirror_dir(Path::new("/data")).ends_with("review/mirrors"));
}

const HOSTILE_STORE_TEST: &str = "objects_tests::inherited_git_variables_do_not_redirect_the_store";

#[test]
fn inherited_git_variables_do_not_redirect_the_store() {
    if in_hostile_child() {
        // The child: GIT_DIR, GIT_WORK_TREE, GIT_INDEX_FILE and a numbered configuration entry
        // name the decoy repository, and the store still reads the repository it was given.
        let fixture = Fixture::new();
        let head = fixture.stack();
        let store = fixture.store();
        smol::block_on(async {
            let (mirror, fetched) = mirror_with_fetch(&fixture, &store, &head).await;
            assert_eq!(fetched.head, head);
            let own = store.pr_files(&mirror, &pr(), DiffBase::Own).await.unwrap();
            assert_eq!(paths(&own), ["child.txt"]);
        });
        assert!(fixture.mirror_path().join("HEAD").is_file());
        let decoy = std::env::var_os("GIT_WORK_TREE")
            .map(PathBuf::from)
            .unwrap();
        assert!(!decoy.join("child.txt").exists());
        return;
    }
    let (work, decoy) = (TempRepo::new(), TempRepo::new());
    let output = hostile_child(HOSTILE_STORE_TEST, decoy.path(), work.path());
    assert!(
        passed(&output),
        "the child run failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
