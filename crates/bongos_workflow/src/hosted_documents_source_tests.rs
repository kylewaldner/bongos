use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use bongos_hosted::documents_view::ProjectDocuments;
use bongos_project_repo_model::documents::TaskFolder;

use crate::documents_source::HostedDocumentsSource;
use crate::present::documents_view::{
    MaterializedView, VIEW_DIR, VIEW_RECORD, materialize, remove_view,
};

const TOKEN: &str = "tok-7f31b9-hosted-view-secret";
const SECRET: &str = "HOSTED_PROJECT_TOKEN";

/// A temporary directory with an empty home, so git never reads the user's configuration.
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

    /// A bare project repository whose `main` holds `files`; its `file://` URL and commit.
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

    fn source(&self, url: &str) -> HostedDocumentsSource {
        let documents = ProjectDocuments::with_token(
            &self.base.join("state"),
            url,
            SECRET,
            Some(OsString::from(TOKEN)),
            &self.base.join("bin").join("bongos-headless"),
            &[],
        )
        .unwrap()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", self.home.clone());
        HostedDocumentsSource::new(documents)
    }

    fn run_dir(&self) -> PathBuf {
        let run_dir = self.base.join("work").join("runs").join("r1");
        fs::create_dir_all(&run_dir).unwrap();
        run_dir
    }
}

/// Removes the view when a test ends, so no read-only directory is left in the temp directory.
struct Unlock(PathBuf);

impl Drop for Unlock {
    fn drop(&mut self) {
        remove_view(&self.0);
    }
}

fn folder(name: &str) -> TaskFolder {
    TaskFolder::new(name).expect("a task folder")
}

#[test]
fn a_hosted_fetch_materializes_task_and_group_documents_in_the_engine_layout() {
    let fixture = Fixture::new();
    let (url, head) = fixture.project(&[
        ("definitions/tasks/g/documents/shared.md", "shared\n"),
        ("definitions/tasks/g/tasks/t1/documents/plan.md", "plan\n"),
        ("definitions/tasks/g/tasks/t1/documents/notes/a.md", "a\n"),
    ]);
    let run_dir = fixture.run_dir();
    let _unlock = Unlock(run_dir.clone());
    let source = fixture.source(&url);

    let view = materialize(&run_dir, &[], &source, &folder("tasks/g/tasks/t1"), false).unwrap();

    assert_eq!(view.view().commit, head);
    let task = run_dir.join(VIEW_DIR).join("task");
    let group = run_dir.join(VIEW_DIR).join("group");
    assert_eq!(view.task_dir(), task);
    assert_eq!(view.group_dir(), Some(group.clone()));
    assert_eq!(fs::read_to_string(task.join("plan.md")).unwrap(), "plan\n");
    assert_eq!(fs::read_to_string(task.join("notes/a.md")).unwrap(), "a\n");
    assert_eq!(
        fs::read_to_string(group.join("shared.md")).unwrap(),
        "shared\n"
    );
    assert!(
        fs::metadata(task.join("plan.md"))
            .unwrap()
            .permissions()
            .readonly()
    );
    // The engine reads the view back from its record.
    let loaded = MaterializedView::load(&run_dir).expect("the record is there");
    assert_eq!(loaded, view);
    assert_eq!(loaded.task_folder(), Some(folder("tasks/g/tasks/t1")));
    assert_eq!(loaded.group_folder(), Some(folder("tasks/g")));
}

#[test]
fn a_failed_hosted_documents_fetch_fails_the_run_start_without_the_token() {
    let fixture = Fixture::new();
    let missing = format!(
        "file://{}",
        fixture.base.join(format!("gone-{TOKEN}.git")).display()
    );
    let run_dir = fixture.run_dir();
    let _unlock = Unlock(run_dir.clone());
    let source = fixture.source(&missing);

    let failure = materialize(&run_dir, &[], &source, &folder("tasks/t1"), false).unwrap_err();

    for text in [failure.to_string(), format!("{failure:?}"), failure.detail] {
        assert!(!text.contains(TOKEN), "{text}");
        assert!(text.contains("<redacted>"), "{text}");
    }
    assert!(!run_dir.join(VIEW_DIR).exists());
    assert!(!run_dir.join(VIEW_RECORD).exists());
}

#[test]
fn a_hosted_documents_view_inside_a_code_worktree_is_refused() {
    let fixture = Fixture::new();
    let (url, _) = fixture.project(&[("definitions/tasks/t1/documents/plan.md", "plan\n")]);
    let worktree = fixture.base.join("work");
    let run_dir = fixture.run_dir();
    let _unlock = Unlock(run_dir.clone());
    let source = fixture.source(&url);

    let failure =
        materialize(&run_dir, &[worktree], &source, &folder("tasks/t1"), false).unwrap_err();

    assert!(failure.detail.contains("inside the worktree"), "{failure}");
    assert!(!run_dir.join(VIEW_DIR).exists());
}
