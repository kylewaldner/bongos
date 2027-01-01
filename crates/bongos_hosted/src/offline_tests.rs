use bongos_forge::{CallOptions, RepoRef};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::generate::GenerateOptions;
use bongos_hosted_model::plan::PlanError;
use bongos_hosted_model::plan::fixtures::{Fixture, host_is_project, private_with_host};

use crate::offline::{OfflineInput, Origin, RULES, refusals};
use crate::set_up::{Refusal, SetUpInput, propose};

const PROJECT: &str = "owner/project";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

fn input(fixture: &Fixture) -> SetUpInput {
    SetUpInput {
        local_authority: false,
        plan: fixture.build(),
        options: GenerateOptions {
            definitions_commit: COMMIT.into(),
        },
        call: CallOptions::default(),
        project_repository: RepoRef::parse(PROJECT),
    }
}

fn no_release_source(mut fixture: Fixture) -> Fixture {
    fixture.hosted.release_source = None;
    fixture
}

#[test]
fn release_address_a_pin_that_the_release_source_cannot_address_is_refused() {
    let mut fixture = host_is_project();
    assert!(refusals(&input(&fixture).offline()).is_empty());
    fixture.hosted.release_source = Some("https://example.com/files/bongos".into());
    let found = refusals(&input(&fixture).offline());
    assert_eq!(found.len(), 1, "{found:?}");
    let Refusal::UnaddressableReleasePin(reason) = &found[0] else {
        panic!("{found:?}");
    };
    assert!(
        reason.starts_with("release pin 0.4.7 cannot be downloaded from release_source"),
        "{reason}"
    );
    assert_eq!(propose(&input(&fixture)), Err(found[0].clone()));
    // Without a pin a directory is fine.
    let mut unpinned = private_with_host();
    unpinned.hosted.release_source = Some("https://example.com/files/bongos".into());
    assert!(refusals(&input(&unpinned).offline()).is_empty());
}

/// The problems of two plans that cannot be built, together.
fn two_plan_errors() -> Vec<PlanError> {
    let mut errors = Vec::new();
    for token in ["APP_TOKEN", "HOST_TOKEN"] {
        let mut fixture = private_with_host();
        fixture.hosted.tokens.project = Some(token.into());
        errors.extend(fixture.build().unwrap_err());
    }
    errors
}

fn host_refusal() -> Refusal {
    Refusal::UnknownRepository("the repository that holds the workflows".into())
}

fn project_refusal() -> Refusal {
    Refusal::UnknownRepository("the project repository".into())
}

/// Every refusal fixture of set up, alone and together with the ones that come after it, with
/// the refusal `propose` gives (as it gave before the rule list).
fn refusal_cases() -> Vec<(&'static str, SetUpInput, Refusal)> {
    let mut cases = Vec::new();
    for (name, fixture) in [
        ("separate", private_with_host()),
        ("in project", host_is_project()),
    ] {
        let mut local = input(&fixture);
        local.local_authority = true;
        cases.push((name, local, Refusal::LocalAuthority));

        // Local authority comes before every other refusal.
        let mut all = input(&no_release_source(fixture.clone()));
        all.local_authority = true;
        all.options.definitions_commit = "abc123".into();
        all.project_repository = None;
        cases.push((name, all, Refusal::LocalAuthority));

        let missing = input(&no_release_source(fixture.clone()));
        cases.push((name, missing, Refusal::MissingReleaseSource));

        let mut missing_and_more = input(&no_release_source(fixture.clone()));
        missing_and_more.options.definitions_commit = "abc123".into();
        missing_and_more.project_repository = None;
        cases.push((name, missing_and_more, Refusal::MissingReleaseSource));

        let mut generate = input(&fixture);
        generate.options.definitions_commit = "abc123".into();
        let error = bongos_hosted_model::generate::generate_checked(
            generate.plan.as_ref().unwrap(),
            &generate.options,
        )
        .unwrap_err();
        let mut generate_and_more = input(&fixture);
        generate_and_more.options.definitions_commit = "abc123".into();
        generate_and_more.project_repository = None;
        cases.push((name, generate, Refusal::Generate(error.clone())));
        cases.push((name, generate_and_more, Refusal::Generate(error)));

        let mut unknown = input(&fixture);
        unknown.project_repository = None;
        let expected = if name == "separate" {
            project_refusal()
        } else {
            host_refusal()
        };
        cases.push((name, unknown, expected));
    }

    let mut shared = private_with_host();
    shared.hosted.tokens.project = Some("APP_TOKEN".into());
    let errors = shared.build().unwrap_err();
    cases.push(("shared token", input(&shared), Refusal::Plan(errors)));

    let mut two = input(&private_with_host());
    two.plan = Err(two_plan_errors());
    cases.push(("two plan errors", two, Refusal::Plan(two_plan_errors())));

    let mut none_named = input(&private_with_host());
    none_named.plan = Err(Vec::new());
    cases.push(("no plan error named", none_named, Refusal::Plan(Vec::new())));
    cases
}

#[test]
fn propose_gives_the_same_refusal_in_the_same_order_on_every_refusal_fixture() {
    for (name, input, expected) in refusal_cases() {
        assert_eq!(propose(&input), Err(expected.clone()), "{name}");
        let found = refusals(&input.offline());
        let first = found.first().cloned().expect(name);
        match expected {
            // The list holds one refusal per problem of the plan.
            Refusal::Plan(errors) if errors.len() > 1 => {
                let listed: Vec<Refusal> = errors
                    .into_iter()
                    .map(|error| Refusal::Plan(vec![error]))
                    .collect();
                assert_eq!(found, listed, "{name}");
            }
            expected => assert_eq!(first, expected, "{name}"),
        }
    }
}

#[test]
fn every_refusal_is_collected_in_one_call() {
    let mut all = input(&no_release_source(private_with_host()));
    all.local_authority = true;
    all.options.definitions_commit = "abc123".into();
    all.project_repository = None;
    let found = refusals(&all.offline());
    assert_eq!(found.len(), 4, "{found:?}");
    assert_eq!(found[0], Refusal::LocalAuthority);
    assert_eq!(found[1], Refusal::MissingReleaseSource);
    assert!(matches!(found[2], Refusal::Generate(_)), "{found:?}");
    assert_eq!(found[3], project_refusal());

    let mut plan = input(&private_with_host());
    plan.local_authority = true;
    plan.plan = Err(two_plan_errors());
    let found = refusals(&plan.offline());
    let errors = two_plan_errors();
    assert!(errors.len() >= 2, "{errors:?}");
    let mut expected = vec![Refusal::LocalAuthority];
    expected.extend(errors.into_iter().map(|error| Refusal::Plan(vec![error])));
    assert_eq!(found, expected);
}

#[test]
fn the_project_repository_part_is_skipped_without_origin() {
    for fixture in [private_with_host(), host_is_project()] {
        let input = input(&fixture);
        let not_given = OfflineInput {
            origin: Origin::NotGiven,
            ..input.offline()
        };
        assert!(refusals(&not_given).is_empty());
        let unknown = OfflineInput {
            origin: Origin::Given(None),
            ..input.offline()
        };
        assert_eq!(refusals(&unknown).len(), 1);
    }

    // No hosted file and no hosted kind: no refusal.
    let empty = Fixture {
        hosted: HostedSettings::default(),
        lanes: bongos_lanes_model::parse("schema = 1\n").unwrap(),
        ..host_is_project()
    };
    let input = input(&empty);
    assert!(input.plan.as_ref().unwrap().is_empty());
    assert!(refusals(&input.offline()).is_empty());
    let not_given = OfflineInput {
        origin: Origin::NotGiven,
        ..input.offline()
    };
    assert!(refusals(&not_given).is_empty());
}

#[test]
fn the_rule_names_are_stable() {
    let names: Vec<&str> = RULES.iter().map(|rule| rule.name).collect();
    assert_eq!(
        names,
        [
            "hosted-local-authority",
            "hosted-plan",
            "hosted-release-source",
            "hosted-generate",
            "hosted-repository",
        ]
    );
}
