use crate::classify::{ChangeClass, ProfileChange, changes};
use crate::format::{Profile, parse_profile};

const BASE: &str = r#"
schema = 1
name = "Example desktop"

[expects]
host = "example-host*"
scheduler = "systemd-user"

[drives.fast]
mount = "/mnt/fast"
label = "FAST"
floor_gb = 25

[links.workspace]
path = "{home}/workspace"
target = "{drive.fast}/workspace"

[locations]
repository = { path = "{home}/ws/project" }
worktrees = { path = "{drive.fast}/trees/{repo}", drive = "fast" }

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "fast"
dirs = { target = { path = "{drive.fast}/lanes/{lane}/target" } }
trees = { app = { path = "{drive.fast}/lanes/{lane}/app" } }
floors_gb = { target = 25 }
[lanes.build.lane.env]
BUILD_PARALLELISM = "4"

[pools.compile]
size = 1

[timers.nightly]
at = ["04:30"]
logged_out = true

[[variable]]
scope = "all"
name = "PROJECT_FLAG"
value = "1"

[[variable]]
scope = "timer:nightly"
name = "NIGHTLY"
value = "1"

[secrets.API_TOKEN]
from = ["env"]

[tools.git]
version = ["git", "--version"]

[values]
jobs = 4

[hooks]
tree_created = "scripts/tree.sh"

[settings]
"repository.snapshot_interval_minutes" = 30

[[requirement]]
probe = "scripts/check.sh"

[[install]]
id = "nightly-env"
set_variable = "timer:nightly"

[[install]]
id = "dirs"
make_directory = ["{home}/ws"]
"#;

fn parsed(text: &str) -> Profile {
    parse_profile("profiles/desk/profile.toml", text).unwrap()
}

/// The changes from `BASE` to `BASE` with `from` replaced by `to`.
fn changed(from: &str, to: &str) -> Vec<ProfileChange> {
    assert!(BASE.contains(from), "{from}");
    changes(&parsed(BASE), &parsed(&BASE.replacen(from, to, 1)))
}

fn one(key: &str, class: ChangeClass) -> Vec<ProfileChange> {
    vec![ProfileChange {
        key: key.to_string(),
        class,
    }]
}

#[test]
fn an_unchanged_profile_has_no_changes() {
    assert_eq!(changes(&parsed(BASE), &parsed(BASE)), []);
    // Lines do not count: moving a table changes nothing.
    let moved = BASE.replace("[values]\njobs = 4\n", "") + "\n[values]\njobs = 4\n";
    assert_eq!(changes(&parsed(BASE), &parsed(&moved)), []);
}

#[test]
fn live_values_are_live() {
    use ChangeClass::Live;
    let cases = [
        ("count = 2", "count = 3", "lanes.build.count"),
        (
            "BUILD_PARALLELISM = \"4\"",
            "BUILD_PARALLELISM = \"8\"",
            "lanes.build.lane.build-{lane_index}.env.BUILD_PARALLELISM",
        ),
        (
            "floors_gb = { target = 25 }",
            "floors_gb = { target = 30 }",
            "lanes.build.lane.build-{lane_index}.floors_gb.target",
        ),
        ("floor_gb = 25", "floor_gb = 40", "drives.fast.floor_gb"),
        ("size = 1", "size = 2", "pools.compile.size"),
        ("at = [\"04:30\"]", "at = [\"05:30\"]", "timers.nightly.at"),
        (
            "value = \"1\"\n\n[[variable]]\nscope = \"timer",
            "value = \"2\"\n\n[[variable]]\nscope = \"timer",
            "variable.all.PROJECT_FLAG",
        ),
        ("jobs = 4", "jobs = 8", "values.jobs"),
        (
            "\"repository.snapshot_interval_minutes\" = 30",
            "\"repository.snapshot_interval_minutes\" = 60",
            "settings.repository.snapshot_interval_minutes",
        ),
        (
            "from = [\"env\"]",
            "from = [\"keychain\"]",
            "secrets.API_TOKEN",
        ),
        (
            "worktrees = { path = \"{drive.fast}/trees/{repo}\"",
            "worktrees = { path = \"{drive.fast}/other/{repo}\"",
            "locations.worktrees",
        ),
        ("name = \"Example desktop\"", "name = \"Desk\"", "name"),
    ];
    for (from, to, key) in cases {
        assert_eq!(changed(from, to), one(key, Live), "{key}");
    }
}

#[test]
fn locations_lanes_and_drives_are_stop_first() {
    use ChangeClass::StopFirst;
    let cases = [
        (
            "mount = \"/mnt/fast\"",
            "mount = \"/mnt/quick\"",
            "drives.fast.mount",
        ),
        ("label = \"FAST\"", "label = \"QUICK\"", "drives.fast.label"),
        (
            "repository = { path = \"{home}/ws/project\" }",
            "repository = { path = \"{home}/elsewhere\" }",
            "locations.repository",
        ),
        (
            "lanes/{lane}/target\" } }",
            "lanes/{lane}/out\" } }",
            "lanes.build.lane.build-{lane_index}.dirs.target",
        ),
        (
            "lanes/{lane}/app\" } }",
            "lanes/{lane}/code\" } }",
            "lanes.build.lane.build-{lane_index}.trees.app",
        ),
        (
            "match = \"build-{lane_index}\"\ndrive = \"fast\"",
            "match = \"build-{lane_index}\"",
            "lanes.build.lane.build-{lane_index}.drive",
        ),
    ];
    for (from, to, key) in cases {
        assert_eq!(changed(from, to), one(key, StopFirst), "{key}");
    }
}

#[test]
fn installed_things_are_installed() {
    use ChangeClass::Installed;
    let cases = [
        (
            "target = \"{drive.fast}/workspace\"",
            "target = \"{drive.fast}/ws\"",
            "links.workspace",
        ),
        (
            "make_directory = [\"{home}/ws\"]",
            "make_directory = [\"{home}/w\"]",
            "install.dirs",
        ),
        (
            "logged_out = true",
            "logged_out = false",
            "timers.nightly.logged_out",
        ),
        (
            "scheduler = \"systemd-user\"",
            "scheduler = \"cron\"",
            "expects.scheduler",
        ),
        // The scope of this variable is written to an env file by an install action.
        (
            "name = \"NIGHTLY\"\nvalue = \"1\"",
            "name = \"NIGHTLY\"\nvalue = \"2\"",
            "variable.timer:nightly.NIGHTLY",
        ),
    ];
    for (from, to, key) in cases {
        assert_eq!(changed(from, to), one(key, Installed), "{key}");
    }
}

#[test]
fn scripts_are_scripts() {
    use ChangeClass::Script;
    let cases = [
        (
            "tree_created = \"scripts/tree.sh\"",
            "tree_created = \"scripts/tree2.sh\"",
            "hooks.tree_created",
        ),
        (
            "version = [\"git\", \"--version\"]",
            "version = [\"git\", \"version\"]",
            "tools.git",
        ),
    ];
    for (from, to, key) in cases {
        assert_eq!(changed(from, to), one(key, Script), "{key}");
    }
    // A requirement is named by its probe: a new probe removes one and adds another.
    assert_eq!(
        changed(
            "probe = \"scripts/check.sh\"",
            "probe = \"scripts/login.sh\""
        ),
        vec![
            ProfileChange {
                key: "requirement.scripts/check.sh".to_string(),
                class: Script,
            },
            ProfileChange {
                key: "requirement.scripts/login.sh".to_string(),
                class: Script,
            },
        ]
    );
}

#[test]
fn added_and_removed_values_are_changes_and_keys_are_ordered() {
    let found = changed("[pools.compile]\nsize = 1\n", "");
    assert_eq!(found, one("pools.compile.size", ChangeClass::Live));
    let found = changed(
        "[values]\njobs = 4\n",
        "[values]\njobs = 4\ncap = 1\n\n[lanes.review]\ncount = 0\n",
    );
    assert_eq!(
        found,
        vec![
            ProfileChange {
                key: "lanes.review.count".to_string(),
                class: ChangeClass::Live,
            },
            ProfileChange {
                key: "values.cap".to_string(),
                class: ChangeClass::Live,
            },
        ]
    );
}
