use std::collections::{BTreeMap, BTreeSet};

use bongos_lanes_model::LaneId;

use crate::machine::{command_env, profile_scope, runner_machine};
use crate::parse_profile;

const TEXT: &str = "schema = 1\nname = \"desk\"\n\
[drives.fast]\nmount = \"{home}/fast\"\n\
[locations]\nws = { path = \"{home}/ws\" }\nrepository = { path = \"{loc.ws}/repo\" }\n\
[values]\njobs = 4\nflavor = \"fast\"\n";

fn profile() -> crate::Profile {
    parse_profile("p.toml", TEXT).unwrap_or_else(|problem| panic!("{problem}"))
}

#[test]
fn profile_scope_carries_values_locations_drives_and_the_lane() {
    let profile = profile();
    let lane = LaneId::new("build", 2);
    let scope = profile_scope(
        &profile,
        "desk",
        "ABCDEF0123456789zz",
        "/h",
        "box",
        Some(&lane),
    );
    assert_eq!(scope.home, "/h");
    assert_eq!(scope.project, "ABCDEF012345");
    assert_eq!(scope.profile, "desk");
    assert_eq!(scope.host, "box");
    assert_eq!(scope.lane.as_deref(), Some("build-2"));
    assert_eq!(scope.lane_index, Some(lane.index));
    assert_eq!(scope.drives["fast"], "/h/fast");
    assert_eq!(scope.locations["ws"], "{home}/ws");
    assert_eq!(scope.values["jobs"], "4");
    assert_eq!(scope.values["flavor"], "fast");
}

#[test]
fn command_env_gives_the_names_and_values_commands_get() {
    let values = BTreeMap::from([
        ("jobs".to_string(), "4".to_string()),
        ("a-b.c".to_string(), "x".to_string()),
    ]);
    let env = command_env("p1", "desk", "/profiles/desk", &values);
    let expected: Vec<(String, String)> = [
        ("BONGOS_PROJECT_ID", "p1"),
        ("BONGOS_PROFILE", "desk"),
        ("BONGOS_PROFILE_DIR", "/profiles/desk"),
        ("BONGOS_VALUE_A_B_C", "x"),
        ("BONGOS_VALUE_JOBS", "4"),
    ]
    .iter()
    .map(|(n, v)| (n.to_string(), v.to_string()))
    .collect();
    assert_eq!(env, expected);
}

#[test]
fn runner_machine_expands_home_to_the_given_home() {
    let machine = runner_machine(
        &profile(),
        "desk",
        "abc",
        "/home/runner",
        "linux",
        BTreeSet::new(),
    );
    assert_eq!(machine.os, "linux");
    assert!(machine.lane_dirs.is_empty() && machine.paths.is_empty());
    assert!(machine.env_dir.starts_with("/home/runner/"));
    let expanded = crate::tokens::expand("{home}/x", &machine.scope).unwrap();
    assert_eq!(expanded, "/home/runner/x");
    assert_eq!(machine.scope.drives["fast"], "/home/runner/fast");
}
