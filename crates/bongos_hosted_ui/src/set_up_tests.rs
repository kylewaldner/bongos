use bongos_forge::{CallOptions, FakeForge, FileContent, ForgeError, RepoInfo, RepoRef};
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{Outcome, Proposal, Refusal, Report, SetUpInput, Step, propose};
use bongos_hosted::setup_listing::listing;
use bongos_hosted_model::generate::{GenerateOptions, HASH_MARKER, content_hash};
use bongos_hosted_model::plan::fixtures::private_with_host;

use crate::set_up::{confirmation_detail_with, refusal_text, report_text};

/// A proposal for a separate workflow host: files for the host and for the project repository.
pub(crate) fn proposal() -> Proposal {
    propose(&SetUpInput {
        local_authority: false,
        plan: private_with_host().build(),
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

/// A forge in one fixed state: the files of `proposal`, in order, are as generated, missing,
/// stale and edited by hand, over again.
pub(crate) fn forge_in_state(proposal: &Proposal) -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(RepoInfo {
        default_branch: "main".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }));
    for (index, generated) in proposal.files.iter().enumerate() {
        let text = |text: String| {
            Ok(FileContent {
                text,
                sha: "s".into(),
            })
        };
        forge.push_file_view(match index % 4 {
            0 => text(generated.content.clone()),
            1 => Err(ForgeError::NotFound),
            2 => text(stale_of(&generated.content)),
            _ => text(format!("{}# by hand\n", generated.content)),
        });
    }
    forge
}

#[test]
fn the_confirmation_detail_is_the_listing_of_one_state() {
    let proposal = proposal();
    let call = CallOptions::default();
    let detail = confirmation_detail_with(&proposal, &*forge_in_state(&proposal), &call);
    let lines = listing(&proposal, &*forge_in_state(&proposal), &call).lines();
    assert_eq!(detail, lines.join("\n"));
    assert!(lines.len() >= 4, "{lines:?}");
    for word in ["(new)", "(changed)", "(unchanged)", "(edited by hand)"] {
        assert!(detail.contains(word), "{word} in {detail}");
    }
}

#[test]
fn the_confirmation_detail_of_an_unreadable_file_says_so() {
    let proposal = proposal();
    let forge = FakeForge::new();
    forge.default_repo_view(Err(ForgeError::Offline));
    let detail = confirmation_detail_with(&proposal, &*forge, &CallOptions::default());
    assert!(detail.contains("read failed"), "{detail}");
    assert!(!detail.contains("unchanged"), "{detail}");
}

#[test]
fn the_report_buffer_has_one_line_per_step_and_the_secret_names() {
    let report = Report {
        steps: vec![Step {
            name: "timer environment".into(),
            outcome: Outcome::Failed("access denied".into()),
        }],
        pull_request: None,
        missing_secrets: vec!["WAKE_TOKEN".into()],
    };
    assert_eq!(
        report_text(&report, &Scrub::default()),
        "timer environment: FAILED, access denied\nsecrets to add (names only): WAKE_TOKEN\n"
    );
}

#[test]
fn the_report_buffer_is_scrubbed_but_keeps_the_secret_names() {
    let plan = private_with_host().build().unwrap();
    let project = RepoRef::parse("owner/project").unwrap();
    let scrub = for_plan(&plan, Some(&project), |name| {
        (name == "APP_TOKEN").then(|| "ghp_app123".to_string())
    });
    let report = Report {
        steps: vec![Step {
            name: "push owner/app".into(),
            outcome: Outcome::Failed("denied ghp_app123 on owner/project".into()),
        }],
        pull_request: None,
        missing_secrets: vec!["APP_TOKEN".into()],
    };
    assert_eq!(
        report_text(&report, &scrub),
        "push <repository 2>: FAILED, denied <secret> on <repository 1>\n\
         secrets to add (names only): APP_TOKEN\n"
    );
}

#[test]
fn a_refusal_shows_its_reason() {
    assert!(refusal_text(&Refusal::MissingReleaseSource).contains("release_source"));
}
