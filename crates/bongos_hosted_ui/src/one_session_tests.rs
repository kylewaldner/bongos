//! The window and the headless apply set up and regenerate through one session and one set of
//! writes; these tests run both front ends over two copies of the same git repositories and
//! compare every ref and every file of the two results.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_forge::{CallOptions, FakeForge, Forge, RepoRef};
use bongos_hosted::requirements_api::ApiLimits;
use bongos_hosted::retry::Clock;
use bongos_hosted::scrub::Scrub;
use bongos_hosted::set_up::{
    Choices, Outcome, Proposal, RegeneratePlan, SetUpInput, apply_regenerate, plan_regenerate,
    propose,
};
use bongos_hosted::setup_listing::existing_workflows;
use bongos_hosted_model::generate::{FileTarget, GenerateOptions, HASH_MARKER, content_hash};
use bongos_hosted_model::plan::fixtures::private_with_host;
use bongos_hosted_setup::git_writes::GitWrites;
use bongos_hosted_setup::session::{
    HeadlessFrontEnd, Proposed, SetUpEnding, SetUpSession, propose as propose_listing,
};

use crate::regenerate::{plan_for, question, record};
use crate::set_up::{WindowAsk, WindowFrontEnd};

const PROJECT: &str = "owner/project";
const HOST: &str = "owner/actions-host";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// A clock that only moves when the code under test sleeps; it never reads the wall clock.
#[derive(Default)]
struct FakeClock(Mutex<Duration>);

impl Clock for FakeClock {
    fn now(&self) -> Duration {
        *self.0.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.0.lock().unwrap() += duration;
    }
}

fn isolated() -> Vec<(&'static str, &'static str)> {
    vec![
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.com"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ]
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = smol::process::Command::new("git");
    command.current_dir(dir).args(args);
    for (key, value) in isolated() {
        command.env(key, value);
    }
    let output = smol::block_on(command.output()).expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn input() -> SetUpInput {
    SetUpInput {
        local_authority: false,
        plan: private_with_host().build(),
        options: GenerateOptions {
            definitions_commit: COMMIT.into(),
        },
        call: CallOptions::default(),
        project_repository: RepoRef::parse(PROJECT),
    }
}

/// The folder of bare repositories `<owner>/<name>.git` of a project: one with a README each.
struct Origin {
    root: tempfile::TempDir,
}

impl Origin {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        for (slug, branch) in [(PROJECT, "main"), (HOST, "trunk")] {
            let bare = root.path().join("origin").join(format!("{slug}.git"));
            std::fs::create_dir_all(&bare).unwrap();
            git(&bare, &["init", "--quiet", "--bare", "-b", branch]);
            let work = root.path().join("seed").join(slug);
            std::fs::create_dir_all(&work).unwrap();
            git(&work, &["init", "--quiet", "-b", branch]);
            std::fs::write(work.join("README.md"), "hello\n").unwrap();
            git(&work, &["add", "README.md"]);
            git(&work, &["commit", "--quiet", "-m", "first"]);
            git(&work, &["push", "--quiet", bare.to_str().unwrap(), branch]);
        }
        Self { root }
    }

    fn base(&self) -> PathBuf {
        self.root.path().join("origin")
    }

    /// Commits `files` (`(path, text)`) onto the default branch of `slug`, as a person would.
    fn commit(&self, slug: &str, files: &[(String, String)]) {
        let work = self.root.path().join("edit").join(slug);
        std::fs::create_dir_all(work.parent().unwrap()).unwrap();
        let bare = self.base().join(format!("{slug}.git"));
        git(
            work.parent().unwrap(),
            &[
                "clone",
                "--quiet",
                bare.to_str().unwrap(),
                work.file_name().unwrap().to_str().unwrap(),
            ],
        );
        for (path, text) in files {
            let target = work.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, text).unwrap();
            git(&work, &["add", path]);
        }
        git(&work, &["commit", "--quiet", "-m", "by hand"]);
        git(&work, &["push", "--quiet", "origin", "HEAD"]);
    }

    /// A copy of every repository, in its own folder under this one.
    fn copy(&self, name: &str) -> Copy {
        let base = self.root.path().join(name);
        for slug in [PROJECT, HOST] {
            let bare = base.join(format!("{slug}.git"));
            std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
            let origin = self.base().join(format!("{slug}.git"));
            git(
                bare.parent().unwrap(),
                &[
                    "clone",
                    "--quiet",
                    "--bare",
                    origin.to_str().unwrap(),
                    bare.file_name().unwrap().to_str().unwrap(),
                ],
            );
        }
        let forge = FakeForge::over_git(&base);
        forge.set_pr_url_base("https://example.com");
        forge.default_secret_names(Ok(Vec::new()));
        forge.default_workflow_enable(Ok(()));
        forge.default_environment_put(Ok(()));
        Copy { base, forge }
    }
}

/// One copy of the repositories and the forge over it.
struct Copy {
    base: PathBuf,
    forge: Arc<FakeForge>,
}

impl Copy {
    fn writes(&self) -> GitWrites {
        GitWrites {
            remote_base: self.base.to_str().unwrap().to_string(),
            project: RepoRef::parse(PROJECT),
            tokens: Vec::new(),
            headless: PathBuf::from("headless"),
            envs: isolated()
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        }
    }

    /// Every ref of every repository, with its mode, blob and text of each file, and the open
    /// pull requests. Commit ids are left out: they hold the time of the commit.
    fn snapshot(&self) -> BTreeMap<String, String> {
        let mut seen = BTreeMap::new();
        for slug in [PROJECT, HOST] {
            let bare = self.base.join(format!("{slug}.git"));
            seen.insert(
                format!("{slug} HEAD"),
                git(&bare, &["symbolic-ref", "HEAD"]),
            );
            let refs = git(&bare, &["for-each-ref", "--format=%(refname)"]);
            for git_ref in refs.lines() {
                seen.insert(format!("{slug} {git_ref}"), "ref".to_string());
                let tree = git(&bare, &["ls-tree", "-r", git_ref]);
                for line in tree.lines() {
                    let (meta, path) = line.split_once('\t').expect("a tree line");
                    let blob = format!("{git_ref}:{path}");
                    let text = git(&bare, &["show", &blob]);
                    seen.insert(
                        format!("{slug} {git_ref} {path}"),
                        format!("{meta}\n{text}"),
                    );
                }
            }
            let prs = self.forge.prs(&RepoRef::parse(slug).unwrap());
            seen.insert(format!("{slug} pull requests"), format!("{prs:?}"));
        }
        seen
    }
}

/// Fails with the paths whose refs or files differ between `window` and `headless`.
fn assert_same(window: &BTreeMap<String, String>, headless: &BTreeMap<String, String>) {
    let mut differing = Vec::new();
    for key in window.keys().chain(headless.keys()) {
        match (window.get(key), headless.get(key)) {
            (Some(a), Some(b)) if a == b => {}
            (Some(a), Some(b)) => differing.push(format!("{key}: window {a:?}, headless {b:?}")),
            (Some(_), None) => differing.push(format!("{key}: only the window wrote it")),
            (None, _) => differing.push(format!("{key}: only the headless apply wrote it")),
        }
    }
    differing.dedup();
    assert!(
        differing.is_empty(),
        "the two front ends differ:\n{}",
        differing.join("\n")
    );
}

/// An older generation of `content`: another body, with a header that matches it.
fn stale_of(content: &str) -> String {
    let marker_end = content.find(HASH_MARKER).unwrap();
    let line_end = content[marker_end..].find('\n').unwrap() + marker_end + 1;
    let body = format!("{}# an older generation\n", &content[line_end..]);
    let head = &content[..marker_end];
    format!("{head}{HASH_MARKER}{}\n{body}", content_hash(&body))
}

/// Set up through the window's front end: the asks go to this thread, which says yes to the
/// confirmation and collects the buffers the window would open.
fn set_up_in_window(copy: &Copy, input: &SetUpInput, proposed: &Proposed) -> Vec<(String, String)> {
    let (asks, answers) = smol::channel::unbounded();
    let front = WindowFrontEnd::new(asks, Scrub::default());
    let writes = copy.writes();
    let forge: &dyn Forge = &*copy.forge;
    let clock = FakeClock::default();
    let mut opened = Vec::new();
    std::thread::scope(|scope| {
        let session = scope.spawn(move || {
            let ending = smol::block_on(
                SetUpSession {
                    input,
                    forge,
                    writes: &writes,
                    limits: ApiLimits::default(),
                    clock: &clock,
                    verify: None,
                }
                .run(proposed, &front),
            );
            // The front end is dropped here, which ends the asks.
            matches!(ending, SetUpEnding::Finished(_))
        });
        while let Ok(ask) = answers.recv_blocking() {
            match ask {
                WindowAsk::Confirm(_, answer) => {
                    answer.try_send(true).ok();
                }
                WindowAsk::Report(title, text) => opened.push((title, text)),
            }
        }
        assert!(session.join().unwrap(), "the session was declined");
    });
    opened
}

/// Set up as the headless apply runs it; returns the lines it prints.
fn set_up_headless(copy: &Copy, input: &SetUpInput, proposed: &Proposed) -> Vec<String> {
    let front = HeadlessFrontEnd::new();
    let writes = copy.writes();
    let ending = smol::block_on(
        SetUpSession {
            input,
            forge: &*copy.forge,
            writes: &writes,
            limits: ApiLimits::default(),
            clock: &FakeClock::default(),
            verify: None,
        }
        .run(proposed, &front),
    );
    assert!(matches!(ending, SetUpEnding::Finished(_)));
    front.into_lines()
}

#[test]
fn both_set_up_front_ends_write_the_same_refs_and_files() {
    let origin = Origin::new();
    let window = origin.copy("window");
    let headless = origin.copy("headless");
    let input = input();
    let propose_on = |copy: &Copy| match propose_listing(&input, &*copy.forge) {
        Ok(proposed) => proposed,
        Err(error) => panic!("no proposal: {error:?}"),
    };

    let opened = set_up_in_window(&window, &input, &propose_on(&window));
    let lines = set_up_headless(&headless, &input, &propose_on(&headless));

    let written = window.snapshot();
    assert!(
        written.keys().any(|key| key
            .starts_with(&format!("{PROJECT} refs/heads/main .github/workflows/"))
            || key.starts_with(&format!("{HOST} refs/heads/"))
                && key.contains(".github/workflows/")),
        "set up wrote no workflow file: {written:?}"
    );
    assert_same(&written, &headless.snapshot());
    // The same report, line by line, where the window opens it as a buffer.
    let applied = opened
        .iter()
        .find(|(title, _)| title == crate::set_up::SET_UP_TITLE)
        .expect("the set up buffer");
    for line in applied.1.lines() {
        assert!(lines.iter().any(|headless| headless == line), "{line}");
    }
}

/// The proposal of `input`, and the repositories seeded with its files in four states, in order:
/// as generated, missing, stale and edited by hand, over again.
fn stale_origin(input: &SetUpInput) -> (Origin, Proposal) {
    let origin = Origin::new();
    let proposal = propose(input).expect("a proposal");
    let mut by_repo: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (index, file) in proposal.files.iter().enumerate() {
        let repo = match file.target {
            FileTarget::WorkflowHost => proposal.host.clone(),
            FileTarget::ProjectRepository => proposal.project.clone().unwrap(),
        };
        let text = match index % 4 {
            0 => file.content.clone(),
            1 => continue,
            2 => stale_of(&file.content),
            _ => format!("{}# by hand\n", file.content),
        };
        by_repo
            .entry(repo.to_string())
            .or_default()
            .push((file.path.clone(), text));
    }
    for (repo, files) in &by_repo {
        origin.commit(repo, files);
    }
    (origin, proposal)
}

/// What the window's regenerate does with its default answers: the plan, no replacement of an
/// edited file and no deletion (every question is answered "Keep"), then the writes.
fn regenerate_in_window(copy: &Copy, proposal: &Proposal, input: &SetUpInput) -> RegeneratePlan {
    let plan = plan_for(proposal, &*copy.forge, &input.call).expect("a plan");
    let mut choices = Choices::default();
    for file in plan.questions() {
        if question(file).is_some() {
            record(&mut choices, file, false);
        }
    }
    assert_eq!(choices, Choices::default());
    let report = apply_regenerate(
        proposal,
        &plan,
        &choices,
        &input.call,
        &*copy.forge,
        &copy.writes(),
    );
    assert!(
        report
            .steps
            .iter()
            .all(|step| !matches!(step.outcome, Outcome::Failed(_))),
        "{report:?}"
    );
    plan
}

/// The headless regenerate: the plan from the workflows each repository holds, the default
/// choices, the writes.
fn regenerate_headless(copy: &Copy, proposal: &Proposal, input: &SetUpInput) -> RegeneratePlan {
    let forge: &dyn Forge = &*copy.forge;
    let mut existing: Vec<(FileTarget, String)> = Vec::new();
    for path in existing_workflows(forge, &input.call, &proposal.host).unwrap() {
        existing.push((FileTarget::WorkflowHost, path));
    }
    if let Some(project) = proposal.project.as_ref().filter(|p| **p != proposal.host) {
        for path in existing_workflows(forge, &input.call, project).unwrap() {
            existing.push((FileTarget::ProjectRepository, path));
        }
    }
    let plan = plan_regenerate(proposal, &input.call, forge, &existing).expect("a plan");
    let report = apply_regenerate(
        proposal,
        &plan,
        &Choices::default(),
        &input.call,
        forge,
        &copy.writes(),
    );
    assert!(
        report
            .steps
            .iter()
            .all(|step| !matches!(step.outcome, Outcome::Failed(_))),
        "{report:?}"
    );
    plan
}

#[test]
fn both_regenerate_front_ends_write_the_same_refs_and_files() {
    let input = input();
    let (origin, proposal) = stale_origin(&input);
    let window = origin.copy("window");
    let headless = origin.copy("headless");
    let before = window.snapshot();

    let planned = regenerate_in_window(&window, &proposal, &input);
    let planned_headless = regenerate_headless(&headless, &proposal, &input);

    assert!(planned.has_changes(), "the files were not stale");
    assert_eq!(planned.has_changes(), planned_headless.has_changes());
    let written = window.snapshot();
    assert_ne!(written, before, "regenerate wrote nothing");
    assert_same(&written, &headless.snapshot());
}
