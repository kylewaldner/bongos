use std::{
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
};

use bongos_project_repo_model::documents::TaskFolder;
use bongos_workflow_model::FailureReason;

use crate::checkouts::REPOSITORIES_DIR;
use crate::documents_view::{
    DOCUMENTS_SOURCE_DIR, LOW_SPEED_LIMIT, LOW_SPEED_TIME, ProjectDocuments, refuse_inside,
};
use crate::scrub::Scrub;

const TOKEN: &str = "tok-5d0c4a-documents-secret";
const SECRET: &str = "HOSTED_PROJECT_TOKEN";

/// A temporary directory with an empty home, so git never reads the user's or system's
/// configuration.
struct Fixture {
    _temp: tempfile::TempDir,
    base: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let home = base.join("home");
        fs::create_dir_all(&home).unwrap();
        Self {
            _temp: temp,
            base,
            home,
        }
    }

    fn git(&self, directory: &Path, args: &[&str]) -> String {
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
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A bare project repository whose `main` holds `files`, served with filters allowed; its
    /// `file://` URL and its `main` commit.
    fn project(&self, files: &[(&str, &str)]) -> (String, String) {
        let bare = self.base.join("project.git");
        let source = self.base.join("project-source");
        fs::create_dir_all(&source).unwrap();
        self.git(
            &self.base,
            &["init", "-q", "--bare", bare.to_str().unwrap()],
        );
        self.git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        self.git(&source, &["init", "-q"]);
        fs::write(source.join("project.toml"), "schema = 1\n").unwrap();
        for (path, text) in files {
            let file = source.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        self.git(&source, &["add", "-A"]);
        self.git(&source, &["commit", "-q", "-m", "one"]);
        self.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);
        let head = self.git(&source, &["rev-parse", "HEAD"]);
        (format!("file://{}", bare.display()), head)
    }

    fn state_dir(&self) -> PathBuf {
        self.base.join("state")
    }

    fn documents(&self, url: &str, trees: &[PathBuf]) -> ProjectDocuments {
        self.documents_in(&self.state_dir(), url, trees).unwrap()
    }

    fn documents_in(
        &self,
        state_dir: &Path,
        url: &str,
        trees: &[PathBuf],
    ) -> Result<ProjectDocuments, crate::documents_view::DocumentsFetchError> {
        ProjectDocuments::with_token(
            state_dir,
            url,
            SECRET,
            Some(OsString::from(TOKEN)),
            &self.base.join("bin").join("bongos-headless"),
            trees,
        )
        .map(|documents| {
            documents
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("HOME", self.home.clone())
        })
    }
}

fn folder(name: &str) -> TaskFolder {
    TaskFolder::new(name).expect("a task folder")
}

#[test]
fn hosted_documents_of_a_project_with_no_documents_folders_read_empty() {
    let fixture = Fixture::new();
    let (url, head) = fixture.project(&[("definitions/tasks/t1/task.toml", "title = \"t1\"\n")]);
    let documents = fixture.documents(&url, &[]);

    let commit = smol::block_on(documents.fetch_main()).unwrap();

    assert_eq!(commit, head);
    for name in ["tasks/t1", "tasks/missing"] {
        let files = smol::block_on(documents.read_folder(&commit, &folder(name))).unwrap();
        assert!(files.is_empty(), "{name}: {files:?}");
    }
    assert_eq!(
        documents.git_dir(),
        fixture.state_dir().join(DOCUMENTS_SOURCE_DIR)
    );
}

#[test]
fn hosted_documents_read_only_the_folder_asked_for_at_main() {
    let fixture = Fixture::new();
    let (url, head) = fixture.project(&[
        ("definitions/tasks/g/documents/shared.md", "shared\n"),
        ("definitions/tasks/g/tasks/t1/documents/plan.md", "plan\n"),
        ("definitions/tasks/g/tasks/t1/documents/notes/a.md", "a\n"),
        ("definitions/tasks/g/tasks/t1/task.toml", "title = \"t1\"\n"),
    ]);
    let documents = fixture.documents(&url, &[]);

    let commit = smol::block_on(documents.fetch_main()).unwrap();
    let mut task =
        smol::block_on(documents.read_folder(&commit, &folder("tasks/g/tasks/t1"))).unwrap();
    task.sort();
    let group = smol::block_on(documents.read_folder(&commit, &folder("tasks/g"))).unwrap();

    assert_eq!(commit, head);
    assert_eq!(
        task,
        vec![
            ("notes/a.md".to_string(), b"a\n".to_vec()),
            ("plan.md".to_string(), b"plan\n".to_vec()),
        ]
    );
    assert_eq!(group, vec![("shared.md".to_string(), b"shared\n".to_vec())]);
}

#[test]
fn a_failed_hosted_documents_fetch_never_holds_the_token() {
    let fixture = Fixture::new();
    // The URL holds the token's value, so git's error does too until it is redacted.
    let missing = format!(
        "file://{}",
        fixture.base.join(format!("gone-{TOKEN}.git")).display()
    );
    let documents = fixture.documents(&missing, &[]);

    let error = smol::block_on(documents.fetch_main()).unwrap_err();

    assert_eq!(error.failure_reason(), FailureReason::RepositoryUnavailable);
    let shown = error.to_string();
    let debugged = format!("{error:?}");
    let chained = format!("{:#}", anyhow::Error::new(error.clone()));
    for text in [&shown, &debugged, &chained, &error.detail().to_string()] {
        assert!(!text.contains(TOKEN), "{text}");
    }
    assert!(shown.contains("<redacted>"), "{shown}");
    assert!(shown.contains(SECRET), "{shown}");
    assert!(!format!("{documents:?}").contains(TOKEN));
}

#[test]
fn hosted_documents_are_never_fetched_inside_a_code_worktree() {
    let fixture = Fixture::new();
    let (url, _) = fixture.project(&[]);
    let worktree = fixture.base.join("code");
    fs::create_dir_all(&worktree).unwrap();

    // A state directory inside a code worktree is refused.
    let inside = fixture.documents_in(
        &worktree.join("state"),
        &url,
        std::slice::from_ref(&worktree),
    );
    let error = inside.unwrap_err();
    assert!(
        error.to_string().contains("inside the code worktree"),
        "{error}"
    );
    assert!(!worktree.join("state").exists(), "nothing is made there");

    // The fetch sits beside the code clones of the state directory, never in them.
    let documents = fixture.documents(&url, std::slice::from_ref(&worktree));
    let clones = fixture.state_dir().join(REPOSITORIES_DIR);
    assert!(!documents.git_dir().starts_with(&clones));
    assert!(!documents.git_dir().starts_with(&worktree));
    smol::block_on(documents.fetch_main()).unwrap();
    assert!(refuse_inside(documents.git_dir(), &[worktree, clones]).is_ok());
    assert!(refuse_inside(&fixture.base.join("code/sub"), &[fixture.base.join("code")]).is_err());
}

#[test]
fn a_failed_hosted_documents_fetch_is_scrubbed_of_the_project_url() {
    let fixture = Fixture::new();
    // A private project repository whose URL git's error names.
    let path = fixture.base.join("acme-private-plans.git");
    let missing = format!("file://{}", path.display());
    // git names a `file://` remote by its path, so the scrub holds both forms.
    let path = path.display().to_string();
    let scrub = Scrub::new(
        [TOKEN],
        [missing.as_str(), path.as_str()],
        Some("https://github.com/acme/public-host"),
    );
    let documents = fixture.documents(&missing, &[]).scrubbed(scrub);

    let error = smol::block_on(documents.fetch_main()).unwrap_err();

    let shown = error.to_string();
    assert!(!shown.contains("acme-private-plans"), "{shown}");
    assert!(!shown.contains(TOKEN), "{shown}");
    assert!(shown.contains("<repository "), "{shown}");
    assert!(
        shown.contains(SECRET),
        "the token's secret is named: {shown}"
    );
}

#[test]
fn hosted_documents_fetches_give_up_a_stalled_transfer() {
    let fixture = Fixture::new();
    let (url, _) = fixture.project(&[]);
    let documents = fixture.documents(&url, &[]);
    smol::block_on(documents.ensure_git_dir()).unwrap();

    for (key, value) in [
        ("http.lowSpeedLimit", LOW_SPEED_LIMIT),
        ("http.lowSpeedTime", LOW_SPEED_TIME),
    ] {
        let output = smol::block_on(documents.run(&["config", "--get", key])).unwrap();
        assert_eq!(
            String::from_utf8_lossy(&output.stdout).trim(),
            value,
            "{key}"
        );
    }
}

#[test]
fn hosted_read_tree_reads_the_blobs_under_a_prefix_and_nothing_else() {
    let fixture = Fixture::new();
    let (url, head) = fixture.project(&[
        ("definitions/project.toml", "title = \"p\"\n"),
        ("definitions/records/deploys/2026-01-01.jsonl", "a\n"),
        ("definitions/records/deploys/2026-01-02.jsonl", "b\n"),
        ("definitions/records/deploys/old/2025.jsonl", "c\n"),
        ("definitions/records/builds/2026-01-01.jsonl", "d\n"),
    ]);
    let documents = fixture.documents(&url, &[]);
    assert_eq!(smol::block_on(documents.fetch_main()).unwrap(), head);

    let files = smol::block_on(documents.read_tree(&head, "definitions/records/deploys")).unwrap();
    let files: Vec<(String, String)> = files
        .into_iter()
        .map(|(rel, bytes)| (rel, String::from_utf8(bytes).unwrap()))
        .collect();
    assert_eq!(
        files,
        vec![
            ("2026-01-01.jsonl".to_string(), "a\n".to_string()),
            ("2026-01-02.jsonl".to_string(), "b\n".to_string()),
            ("old/2025.jsonl".to_string(), "c\n".to_string()),
        ]
    );
    let none = smol::block_on(documents.read_tree(&head, "definitions/records/none/")).unwrap();
    assert!(none.is_empty());

    let project = smol::block_on(documents.read_file(&head, "definitions/project.toml")).unwrap();
    assert_eq!(project.as_deref(), Some(&b"title = \"p\"\n"[..]));
    let absent = smol::block_on(documents.read_file(&head, "definitions/absent.toml")).unwrap();
    assert!(absent.is_none());
    let directory = smol::block_on(documents.read_file(&head, "definitions/records")).unwrap();
    assert!(directory.is_none());
}

#[test]
fn the_shared_token_rows_are_hidden_in_the_documents_view() {
    use bongos_redact::cases::{CASES, Kind};
    use bongos_redact::check::assert_hidden;

    let fixture = Fixture::new();
    let documents = fixture.documents("file:///unused.git", &[]);
    let mut ran = 0;
    for case in CASES
        .iter()
        .filter(|case| case.kind == Kind::Values && case.name.starts_with("token-documents-"))
    {
        assert_eq!(case.values, [TOKEN], "case {}", case.name);
        let output = documents.redact(case.text);
        assert_hidden(case, &output);
        assert_eq!(
            output,
            case.text.replace(TOKEN, "<redacted>"),
            "case {}",
            case.name
        );
        ran += 1;
    }
    assert!(ran > 0);
}
