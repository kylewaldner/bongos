//! The fixture of the object store tests: real git in a temporary directory standing in for GitHub.
//! Shared with the tests of `bongos_review_ui`.

use std::path::{Path, PathBuf};

use bongos_review_model::{PrKey, parse_pr_ref};
use bongos_test_support::git::TempRepo;

use crate::objects::ObjectStore;

pub const PR: u64 = 2;

pub struct Fixture {
    pub repo: TempRepo,
}

impl Fixture {
    pub fn new() -> Self {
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

    pub fn root(&self) -> &Path {
        self.repo.path().parent().unwrap()
    }

    pub fn envs(&self) -> Vec<(&'static str, String)> {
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
    pub fn base(&self) -> PathBuf {
        self.root().join("github")
    }

    pub fn remote(&self) -> PathBuf {
        self.base().join("acme").join("widgets.git")
    }

    /// A clone the commits are made in, pushed to the remote.
    pub fn seed(&self) -> PathBuf {
        self.repo.path().to_path_buf()
    }

    pub fn mirrors(&self) -> PathBuf {
        self.root().join("mirrors")
    }

    pub fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.repo.git_in(dir, args)
    }

    pub fn commit(&self, files: &[(&str, &[u8])], message: &str) -> String {
        for (path, content) in files {
            let full = self.seed().join(path);
            std::fs::create_dir_all(full.parent().unwrap()).unwrap();
            std::fs::write(full, content).unwrap();
        }
        self.git(&self.seed(), &["add", "--all"]);
        self.git(&self.seed(), &["commit", "-m", message]);
        self.git(&self.seed(), &["rev-parse", "HEAD"])
    }

    pub fn push(&self, commit: &str, reference: &str) {
        let spec = format!("+{commit}:{reference}");
        self.git(
            &self.seed(),
            &["push", self.remote().to_str().unwrap(), &spec],
        );
    }

    /// `main` with `base.txt`, `parent` adding `parent.txt`, and pull request 2 on `parent`
    /// adding `child.txt`. Returns the head of the pull request.
    pub fn stack(&self) -> String {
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

    pub fn store(&self) -> ObjectStore {
        let mut store = ObjectStore::new("git", self.mirrors())
            .with_clone_base(format!("file://{}", self.base().display()));
        for (key, value) in self.envs() {
            store = store.with_env(key, value);
        }
        store
    }

    pub fn mirror_path(&self) -> PathBuf {
        self.mirrors().join("acme").join("widgets.git")
    }
}

pub fn pr() -> PrKey {
    parse_pr_ref(&format!("acme/widgets#{PR}")).unwrap()
}
