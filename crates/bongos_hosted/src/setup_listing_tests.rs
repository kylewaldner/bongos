use bongos_forge::{CallOptions, FakeForge, FileContent, ForgeError, RepoInfo, RepoRef};
use bongos_hosted_model::generate::{GenerateOptions, HASH_MARKER, content_hash};
use bongos_hosted_model::plan::fixtures::{host_is_project, private_with_host};
use bongos_hosted_model::setup::{FileChange, Target};

use crate::set_up::{Proposal, SetUpInput, propose};
use crate::setup_listing::{existing_workflows, listing, regenerate_listing};

fn proposal_of(fixture: &bongos_hosted_model::plan::fixtures::Fixture) -> Proposal {
    propose(&SetUpInput {
        local_authority: false,
        plan: fixture.build(),
        options: GenerateOptions {
            definitions_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        },
        call: CallOptions::default(),
        project_repository: RepoRef::parse("owner/project"),
    })
    .expect("a proposal")
}

/// An older generation of `content`: another body, with a header that matches it.
fn stale_of(content: &str) -> String {
    let marker_end = content.find(HASH_MARKER).unwrap();
    let line_end = content[marker_end..].find('\n').unwrap() + marker_end + 1;
    let body = format!("{}# an older generation\n", &content[line_end..]);
    let head = &content[..marker_end];
    format!("{head}{HASH_MARKER}{}\n{body}", content_hash(&body))
}

fn repo_info() -> RepoInfo {
    RepoInfo {
        default_branch: "main".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }
}

fn file(text: &str) -> Result<FileContent, ForgeError> {
    Ok(FileContent {
        text: text.to_string(),
        sha: "s".into(),
    })
}

/// The change of the file at `index`: the files cycle through unchanged, missing, stale and edited.
fn expected_change(index: usize) -> FileChange {
    match index % 4 {
        0 => FileChange::Unchanged,
        1 => FileChange::New,
        2 => FileChange::Changed,
        _ => FileChange::EditedByHand,
    }
}

/// A forge whose files, in proposal order, cycle through [`expected_change`].
fn cycling_forge(proposal: &Proposal) -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(repo_info()));
    for (index, generated) in proposal.files.iter().enumerate() {
        forge.push_file_view(match index % 4 {
            0 => file(&generated.content),
            1 => Err(ForgeError::NotFound),
            2 => file(&stale_of(&generated.content)),
            _ => file(&format!("{}# by hand\n", generated.content)),
        });
    }
    forge
}

#[test]
fn the_listing_marks_new_changed_unchanged_and_edited_files_per_repository() {
    let proposal = proposal_of(&private_with_host());
    assert!(proposal.files.len() >= 4, "{:?}", proposal.files);
    let forge = cycling_forge(&proposal);
    let listing = listing(&proposal, &*forge, &CallOptions::default());
    assert_eq!(listing.writes.len(), proposal.files.len());
    let mut targets = Vec::new();
    for (index, write) in listing.writes.iter().enumerate() {
        assert_eq!(write.path, proposal.files[index].path);
        assert_eq!(write.change, expected_change(index), "{}", write.path);
        targets.push(write.target);
    }
    // Both repositories are listed: the workflow host and the project repository.
    assert!(targets.contains(&Target::WorkflowHost));
    assert!(targets.contains(&Target::ProjectRepository));
    let lines = listing.lines();
    assert!(!listing.nothing_to_change());
    let host_lines = lines
        .iter()
        .take_while(|line| line.starts_with("workflow host: "));
    let words: Vec<&str> = lines
        .iter()
        .filter_map(|line| line.rsplit_once(" (").map(|(_, word)| word))
        .collect();
    assert!(host_lines.count() >= 1);
    for word in ["new)", "changed)", "unchanged)", "edited by hand)"] {
        assert!(words.contains(&word), "{word} in {lines:?}");
    }
    // Grouped by repository: the lines of one repository are together.
    let first_project = lines
        .iter()
        .position(|line| line.starts_with("project repository: "))
        .unwrap();
    assert!(
        lines[first_project..]
            .iter()
            .all(|line| line.starts_with("project repository: ")),
        "{lines:?}"
    );
}

#[test]
fn an_empty_repository_lists_every_file_as_new() {
    for fixture in [private_with_host(), host_is_project()] {
        let proposal = proposal_of(&fixture);
        let forge = FakeForge::new();
        forge.default_repo_view(Ok(repo_info()));
        forge.default_file_view(Err(ForgeError::NotFound));
        let listing = listing(&proposal, &*forge, &CallOptions::default());
        assert_eq!(listing.writes.len(), proposal.files.len());
        assert!(
            listing
                .writes
                .iter()
                .all(|write| write.change == FileChange::New)
        );
        assert!(!listing.nothing_to_change());
    }
}

#[test]
fn files_as_generated_say_nothing_to_change() {
    let proposal = proposal_of(&host_is_project());
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(repo_info()));
    for generated in &proposal.files {
        forge.push_file_view(file(&generated.content));
    }
    let listing = listing(&proposal, &*forge, &CallOptions::default());
    assert!(listing.nothing_to_change());
    assert_eq!(listing.lines(), vec!["Nothing to change."]);
}

#[test]
fn a_failed_file_read_is_reported_and_never_unchanged() {
    let proposal = proposal_of(&host_is_project());
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(repo_info()));
    // Every file as generated except the first, whose read fails.
    forge.push_file_view(Err(ForgeError::Offline));
    for generated in proposal.files.iter().skip(1) {
        forge.push_file_view(file(&generated.content));
    }
    let listing = listing(&proposal, &*forge, &CallOptions::default());
    let FileChange::ReadFailed(error) = &listing.writes[0].change else {
        panic!("{:?}", listing.writes[0]);
    };
    assert!(!error.is_empty());
    assert!(!listing.nothing_to_change());
    let lines = listing.lines();
    assert_eq!(
        lines[0],
        format!(
            "workflow host: {} (read failed: {error})",
            proposal.files[0].path
        )
    );
    assert!(!lines[0].contains("unchanged"));
}

#[test]
fn a_failed_default_branch_read_fails_every_file() {
    let proposal = proposal_of(&host_is_project());
    let forge = FakeForge::new();
    forge.default_repo_view(Err(ForgeError::Offline));
    let listing = listing(&proposal, &*forge, &CallOptions::default());
    assert!(listing.writes.iter().all(
        |write| matches!(&write.change, FileChange::ReadFailed(e) if e.contains("default branch"))
    ));
    assert!(!listing.nothing_to_change());
}

#[test]
fn the_regenerate_plan_lists_with_the_same_words() {
    use crate::set_up::{FileChange as Regenerate, PlannedFile, RegeneratePlan};
    use bongos_hosted_model::generate::FileTarget;
    let planned = |path: &str, target: FileTarget, change: Regenerate| PlannedFile {
        path: path.into(),
        target,
        change,
        current: None,
        generated: None,
    };
    let plan = RegeneratePlan {
        files: vec![
            planned("a.yml", FileTarget::WorkflowHost, Regenerate::Create),
            planned("b.yml", FileTarget::WorkflowHost, Regenerate::Replace),
            planned("c.yml", FileTarget::WorkflowHost, Regenerate::Unchanged),
            planned(
                "d.yml",
                FileTarget::ProjectRepository,
                Regenerate::KeepEdited,
            ),
            planned(
                "e.yml",
                FileTarget::ProjectRepository,
                Regenerate::OfferDelete,
            ),
        ],
    };
    assert_eq!(
        regenerate_listing(&plan).lines(),
        vec![
            "workflow host: a.yml (new)",
            "workflow host: b.yml (changed)",
            "workflow host: c.yml (unchanged)",
            "project repository: d.yml (edited by hand)",
            "project repository: e.yml (kept; use github: regenerate workflows in a window, or edit by hand)",
        ]
    );
    let unchanged = RegeneratePlan {
        files: vec![planned(
            "c.yml",
            FileTarget::WorkflowHost,
            Regenerate::Unchanged,
        )],
    };
    assert_eq!(
        regenerate_listing(&unchanged).lines(),
        vec!["Nothing to change."]
    );
}

fn workflows_repo() -> RepoRef {
    RepoRef::parse("owner/workflows").unwrap()
}

#[test]
fn existing_workflows_lists_the_full_paths_of_the_files_of_the_folder() {
    let forge = FakeForge::new();
    let repo = workflows_repo();
    let dir = bongos_hosted_model::generate::WORKFLOWS_DIR;
    forge.put_file(&repo, "main", &format!("{dir}/a.yml"), "a");
    forge.put_file(&repo, "main", &format!("{dir}/b.yml"), "b");
    forge.put_file(&repo, "main", "README.md", "x");
    assert_eq!(
        existing_workflows(&*forge, &CallOptions::default(), &repo),
        Ok(vec![format!("{dir}/a.yml"), format!("{dir}/b.yml")])
    );
}

#[test]
fn existing_workflows_of_a_readable_repository_without_the_folder_is_empty() {
    let forge = FakeForge::new();
    let repo = workflows_repo();
    forge.put_file(&repo, "main", "README.md", "x");
    assert_eq!(
        existing_workflows(&*forge, &CallOptions::default(), &repo),
        Ok(Vec::new())
    );
}

#[test]
fn existing_workflows_of_an_unreadable_repository_is_an_error() {
    let forge = FakeForge::new();
    let repo = workflows_repo();
    let dir = bongos_hosted_model::generate::WORKFLOWS_DIR;
    let error = existing_workflows(&*forge, &CallOptions::default(), &repo).unwrap_err();
    assert!(
        error.starts_with(&format!("listing {dir} of {repo}: ")),
        "{error}"
    );
}

#[test]
fn existing_workflows_reports_any_other_failure_as_an_error() {
    let forge = FakeForge::new();
    let repo = workflows_repo();
    forge.put_file(&repo, "main", "README.md", "x");
    forge.fail_always("list_dir", ForgeError::Unsupported);
    let dir = bongos_hosted_model::generate::WORKFLOWS_DIR;
    let error = existing_workflows(&*forge, &CallOptions::default(), &repo).unwrap_err();
    assert!(
        error.starts_with(&format!("listing {dir} of {repo}: ")),
        "{error}"
    );
}
