//! `hosted-protected` over trees read from a real repository through `tree_facts`: an Agent's
//! change is refused for a new hosted workflow, a mode-only change and a project file that is not
//! UTF-8.

use futures::executor::block_on;
use tempfile::TempDir;

use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::checks::CheckOutcome;

use crate::builtin_checks::{hosted_tree, tree_facts};
use crate::protected::{HostedProtectedInput, hosted_protected};
use crate::{Git, Identity};

const WORKFLOW: &str = ".github/workflows/bongos-dispatch.yml";

fn write(dir: &std::path::Path, path: &str, bytes: &[u8]) {
    let full = dir.join(path);
    std::fs::create_dir_all(full.parent().unwrap()).unwrap();
    std::fs::write(full, bytes).unwrap();
}

async fn commit(git: &Git, dir: &std::path::Path) -> String {
    git.commit_all(dir, "edit", &Identity::default())
        .await
        .unwrap()
}

async fn judge(
    git: &Git,
    dir: &std::path::Path,
    master: &str,
    new: &str,
    author: AuthorKind,
) -> CheckOutcome {
    let master = tree_facts(git, dir, master, &[]).await.unwrap();
    let new = tree_facts(git, dir, new, &[]).await.unwrap();
    hosted_protected(&HostedProtectedInput {
        master: hosted_tree(&master),
        new: hosted_tree(&new),
        author,
    })
}

#[test]
fn a_real_landing_by_an_agent_is_judged_over_the_tree_facts() {
    let dir = TempDir::new().unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(dir.path(), "main").await.unwrap();
        write(
            dir.path(),
            "definitions/project.toml",
            b"schema = 1\nid = \"p\"\ntitle = \"P\"\n",
        );
        write(dir.path(), "definitions/lanes/lanes.toml", b"schema = 1\n");
        let base = commit(&git, dir.path()).await;

        // A new hosted workflow: an agent is refused, a person is not.
        write(dir.path(), WORKFLOW, b"name: dispatch\n");
        let added = commit(&git, dir.path()).await;
        let refused = judge(&git, dir.path(), &base, &added, AuthorKind::Agent).await;
        assert_ne!(refused, CheckOutcome::Pass);
        assert!(format!("{refused:?}").contains(WORKFLOW));
        assert_eq!(
            judge(&git, dir.path(), &base, &added, AuthorKind::Person).await,
            CheckOutcome::Pass
        );

        // A mode-only change of that workflow.
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            dir.path().join(WORKFLOW),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let moded = commit(&git, dir.path()).await;
        let refused = judge(&git, dir.path(), &added, &moded, AuthorKind::Agent).await;
        assert_ne!(refused, CheckOutcome::Pass);

        // A project file that is not UTF-8 is a parse error, not a missing file.
        write(
            dir.path(),
            "definitions/project.toml",
            b"schema = 1\ntitle = \"\xff\"\n",
        );
        let broken = commit(&git, dir.path()).await;
        let refused = judge(&git, dir.path(), &moded, &broken, AuthorKind::Agent).await;
        assert_ne!(refused, CheckOutcome::Pass);
        assert!(format!("{refused:?}").contains("does not parse"));
    });
}
