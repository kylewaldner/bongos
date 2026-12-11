//! Tests of the docs home: the Notion URL and the defaults of the prompts, the probe the notes
//! list reads, and the refusal of a `notion:` command in a git home.

use std::path::{Path, PathBuf};

use bongos_notes::{Scope, ScopeKind, docs_home_is_git};
use bongos_work_model::fixtures;
use bongos_work_model::{DocsHome, DocsHomeKind, ProjectFile};
use gpui::TestAppContext;

use crate::actions::LastToast;
use crate::actions_tests::{dispatch, set_enabled, use_default_settings, workspace_with_actions};
use crate::docs_home::*;

fn scope() -> Scope {
    Scope {
        kind: ScopeKind::Project,
        directory: PathBuf::from("/w/projects/p/notes"),
        id: "p".to_string(),
        title: "p".to_string(),
        writable: true,
        archived: false,
    }
}

fn notion(page: &str) -> DocsHome {
    DocsHome::Notion {
        page: page.to_string(),
        extra: Default::default(),
    }
}

#[test]
fn notion_urls_are_recognized() {
    for good in [
        "https://www.notion.so/Docs-0123abcd",
        "  https://notion.so/workspace/Docs-0123abcd  ",
        "https://team.notion.site/Docs-0123abcd",
    ] {
        assert_eq!(parse_notion_url(good).as_deref(), Some(good.trim()));
    }
    for bad in [
        "",
        "docs",
        "http://www.notion.so/Docs",
        "https://www.notion.so",
        "https://www.notion.so/",
        "https://example.com/notion.so/Docs",
        "https://notion.so.example.com/Docs",
        "https://www.notion.so/two words",
    ] {
        assert_eq!(parse_notion_url(bad), None, "{bad:?}");
    }
}

#[test]
fn the_root_prompt_starts_with_the_clipboard_only_when_it_is_a_notion_url() {
    assert_eq!(
        initial_root_input(Some(" https://www.notion.so/Docs-1 ")),
        "https://www.notion.so/Docs-1"
    );
    assert_eq!(initial_root_input(Some("some text")), "");
    assert_eq!(initial_root_input(None), "");
}

#[test]
fn the_path_default_is_the_current_path_or_docs() {
    assert_eq!(default_git_path(None), "docs");
    assert_eq!(default_git_path(Some(&notion("x"))), "docs");
    let current = DocsHome::Git {
        path: "handbook".to_string(),
        extra: Default::default(),
    };
    assert_eq!(default_git_path(Some(&current)), "handbook");
    assert_eq!(
        git_home("", Some(&current)),
        DocsHome::Git {
            path: "handbook".to_string(),
            extra: Default::default()
        }
    );
    assert!(matches!(git_home(" a/b ", None), DocsHome::Git { path, .. } if path == "a/b"));
}

#[test]
fn the_root_answer_is_empty_or_a_notion_url() {
    assert_eq!(notion_home("  ").unwrap(), notion(""));
    assert_eq!(
        notion_home("https://www.notion.so/Docs-1").unwrap(),
        notion("https://www.notion.so/Docs-1")
    );
    assert!(notion_home("nope").is_err());
}

#[test]
fn the_home_of_a_directory_is_its_projects() {
    let mut tree = fixtures::tree(vec![]);
    assert_eq!(
        home_for_dir(&tree, Path::new("/w/projects/p/notes")),
        DocsHomeKind::Git
    );
    let mut file = ProjectFile::new("p");
    file.docs_home = Some(notion("https://www.notion.so/Docs-1"));
    tree.projects[0].file = Some(file);
    assert_eq!(
        home_for_dir(&tree, Path::new("/w/projects/p/notes")),
        DocsHomeKind::Notion {
            root: Some("https://www.notion.so/Docs-1".to_string())
        }
    );
    assert_eq!(
        home_for_dir(&tree, Path::new("/elsewhere")),
        DocsHomeKind::Git
    );
}

#[gpui::test]
fn the_probe_answers_notion_only_while_enabled(cx: &mut TestAppContext) {
    use_default_settings(cx);
    // The first time the setting is on the real probe is installed; replace it afterwards.
    set_enabled(cx, true);
    set_enabled(cx, false);
    cx.update(|cx| install_probe_with(|_, _| DocsHomeKind::Notion { root: None }, cx));
    cx.update(|cx| assert!(docs_home_is_git(&scope(), cx), "notion.enabled is off"));
    set_enabled(cx, true);
    cx.update(|cx| assert!(!docs_home_is_git(&scope(), cx), "a notion home offers sync"));
    set_enabled(cx, false);
    cx.update(|cx| assert!(docs_home_is_git(&scope(), cx), "off again"));

    cx.update(|cx| install_probe_with(|_, _| DocsHomeKind::Git, cx));
    set_enabled(cx, true);
    cx.update(|cx| assert!(docs_home_is_git(&scope(), cx), "a git home"));
}

#[gpui::test]
async fn a_git_home_refuses_a_notion_command(cx: &mut TestAppContext) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    set_enabled(cx, true);
    dispatch("notion::Pull", cx);
    cx.update(|_, cx| {
        assert_eq!(
            cx.global::<LastToast>().0,
            "This project keeps its docs in git; run project: set docs home to use Notion."
        );
        cx.remove_global::<LastToast>();
    });
    workspace.update(cx, |workspace, cx| {
        assert!(require_home(
            &DocsHomeKind::Notion { root: None },
            workspace,
            cx
        ));
    });
    cx.update(|_, cx| assert!(cx.try_global::<LastToast>().is_none()));
}
