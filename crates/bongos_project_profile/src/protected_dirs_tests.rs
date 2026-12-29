use bongos_confine::protected::{ProtectedKind, ProtectedLocation};
use bongos_project_profile_model::requirements::{Kind, Requirement};
use tempfile::TempDir;

use crate::definition_files::DefinitionFiles;
use crate::landing::{outcome, protected_refusals, refusal_text};
use crate::protected_dirs::{REQUIREMENT, requirement_problems};

const PROFILE: &str = "profiles/desk/profile.toml";

/// A run-state directory under a fresh temporary root, and the protected location of it.
fn run_state(root: &TempDir) -> (String, Vec<ProtectedLocation>) {
    let state = root.path().join("state");
    std::fs::create_dir_all(&state).unwrap();
    let path = state.to_string_lossy().into_owned();
    (
        path,
        vec![ProtectedLocation {
            path: state,
            kind: ProtectedKind::RunState,
        }],
    )
}

fn profile_with_dir(target: &str) -> String {
    format!(
        r#"schema = 1
name = "Desk"

[lanes.build]
count = 1
[[lanes.build.lane]]
match = "build-{{lane_index}}"
dirs = {{ target = {{ path = "{target}" }} }}
"#
    )
}

fn files(profile: &str) -> DefinitionFiles {
    DefinitionFiles::new([(PROFILE.to_string(), profile.to_string())])
}

#[test]
fn a_lane_dir_inside_the_run_state_is_refused_naming_the_profile_and_location() {
    let root = TempDir::new().unwrap();
    let (state, locations) = run_state(&root);
    let inside = format!("{state}/target");
    let text = profile_with_dir(&inside);

    let refused = protected_refusals(&files(&text), &[PROFILE.to_string()], &locations);

    assert_eq!(refused.len(), 1, "{refused:?}");
    let words = refusal_text(&refused[0]);
    assert!(words.contains("profile 'desk'"), "{words}");
    assert!(words.contains("lanes.build.lane.0.dirs.target"), "{words}");
    assert!(
        words.contains(&format!("overlaps the run-state database {state}")),
        "{words}"
    );
    assert!(words.starts_with(PROFILE), "{words}");
}

#[test]
fn a_named_location_around_a_protected_one_is_refused_but_the_repository_is_not() {
    let root = TempDir::new().unwrap();
    let (state, locations) = run_state(&root);
    let around = root.path().to_string_lossy().into_owned();
    let text = format!(
        r#"schema = 1
name = "Desk"

[locations]
scratch = {{ path = "{around}" }}
repository = {{ path = "{state}" }}
"#
    );

    let refused = protected_refusals(&files(&text), &[PROFILE.to_string()], &locations);

    assert_eq!(refused.len(), 1, "{refused:?}");
    assert!(
        refusal_text(&refused[0]).contains("locations.scratch"),
        "{refused:?}"
    );
}

#[test]
fn a_harmless_or_templated_or_untouched_profile_passes() {
    let root = TempDir::new().unwrap();
    let (state, locations) = run_state(&root);
    let elsewhere = root.path().join("lanes").to_string_lossy().into_owned();

    let touched = [PROFILE.to_string()];

    let harmless = profile_with_dir(&elsewhere);
    assert!(protected_refusals(&files(&harmless), &touched, &locations).is_empty());

    // A path with a token is checked once expanded, by the preflight.
    let templated = profile_with_dir(&format!("{state}/{{lane}}"));
    assert!(protected_refusals(&files(&templated), &touched, &locations).is_empty());

    // A change that does not touch the profile is not refused for it here.
    let inside = profile_with_dir(&format!("{state}/target"));
    let other = ["lanes/lanes.toml".to_string()];
    assert!(protected_refusals(&files(&inside), &other, &locations).is_empty());
}

#[test]
fn the_landing_outcome_fails_for_a_protected_dir() {
    let root = TempDir::new().unwrap();
    let (state, locations) = run_state(&root);
    let text = profile_with_dir(&format!("{state}/target"));
    let before = DefinitionFiles::new(Vec::<(String, String)>::new());

    let result = outcome(
        &before,
        &files(&text),
        &[PROFILE.to_string()],
        &crate::folder::default_rules(),
        &locations,
    );

    let words = format!("{result:?}");
    assert!(words.contains("overlaps the run-state database"), "{words}");
}

fn writable(location: &str, path: &str) -> Requirement {
    Requirement {
        id: format!("writable:{location}"),
        kind: Kind::Writable {
            location: location.to_string(),
            path: path.to_string(),
        },
        depends_on: Vec::new(),
        advisory: false,
        deep: false,
        lanes: Vec::new(),
    }
}

#[test]
fn the_preflight_refuses_an_expanded_dir_at_a_protected_location() {
    let root = TempDir::new().unwrap();
    let (state, locations) = run_state(&root);
    let elsewhere = root.path().join("lanes").to_string_lossy().into_owned();
    let requirements = [
        writable("build-1:target", &state),
        writable("ws", &elsewhere),
        writable("repository", &state),
    ];

    let problems = requirement_problems("desk", &requirements, &locations);

    assert_eq!(problems.len(), 1, "{problems:?}");
    assert_eq!(problems[0].requirement, REQUIREMENT);
    assert_eq!(
        problems[0].message,
        format!(
            "profile 'desk' declares build-1:target at {state}, which overlaps the run-state \
             database {state}; no job may write there"
        )
    );
    assert!(requirement_problems("desk", &requirements, &[]).is_empty());
}

/// The text the protected refusals have always printed, one per line, ordered as the profile's
/// keys are.
#[test]
fn the_protected_refusals_print_the_text_they_always_did() {
    let locations = vec![ProtectedLocation {
        path: "/protected/state".into(),
        kind: ProtectedKind::RunState,
    }];
    let text = format!(
        "{}\n[locations]\nscratch = {{ path = \"/protected\" }}\n",
        profile_with_dir("/protected/state/target")
    );
    let refused = protected_refusals(&files(&text), &[PROFILE.to_string()], &locations);
    assert!(refused.iter().all(|found| found.span.is_some()));
    let printed: Vec<String> = refused.iter().map(refusal_text).collect();
    assert_eq!(
        printed,
        [
            "profiles/desk/profile.toml line 11: profile 'desk' declares locations.scratch at \
             /protected, which overlaps the run-state database /protected/state; no job may \
             write there",
            "profiles/desk/profile.toml line 8: profile 'desk' declares \
             lanes.build.lane.0.dirs.target at /protected/state/target, which overlaps the \
             run-state database /protected/state; no job may write there",
        ]
    );
    let outcome = outcome(
        &files(&text),
        &files(&text),
        &[PROFILE.to_string()],
        &crate::folder::default_rules(),
        &locations,
    );
    assert_eq!(
        outcome,
        bongos_project_repo_model::checks::CheckOutcome::fail(printed.join("\n"))
    );
}
