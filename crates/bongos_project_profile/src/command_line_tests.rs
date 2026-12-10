//! The command line: `bongos profile install`, `uninstall` and `verify` over the machine of the
//! verify tests, and the profile written from the parity fixture.

use bongos_work_model::PersonAtKeyboard;
use futures::FutureExt as _;

use super::*;
use crate::command_line::{
    Answer, EXIT_FAILED, EXIT_USAGE, Invocation, Verb, parse, read_verb, run,
};
use crate::definition_files::DefinitionFiles;
use crate::report::{VERIFY_SCHEMA, VerifyDocument};

fn words(text: &str) -> Vec<String> {
    text.split_whitespace().map(str::to_string).collect()
}

fn invoke(m: &Machine, verb: Verb, cx: &mut TestAppContext) -> Answer {
    let invocation = Invocation {
        source: m.harness.source.clone(),
        project: PROJECT.to_string(),
        project_name: "Project".to_string(),
        repository: None,
        location: None,
    };
    let task = cx.update(|cx| run(invocation, verb, cx));
    cx.run_until_parked();
    task.now_or_never()
        .expect("the command finished once parked")
}

fn verify_json(m: &Machine, deep: bool, cx: &mut TestAppContext) -> (Answer, VerifyDocument) {
    let answer = invoke(m, Verb::Verify { deep, json: true }, cx);
    let document: VerifyDocument = serde_json::from_str(&answer.stdout)
        .unwrap_or_else(|error| panic!("{error}: {}", answer.stdout));
    assert_eq!(document.schema, VERIFY_SCHEMA);
    assert_eq!(document.schema, "project-profile-verify 1");
    assert_eq!(document.project, PROJECT);
    (answer, document)
}

const DRIVE: &str = r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"
"#;

#[gpui::test]
fn verify_exits_0_when_every_required_requirement_is_ok(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(DRIVE);
    m.mount("fast", 2);
    let (answer, document) = verify_json(&m, true, cx);
    assert_eq!(answer.code, 0, "{answer:?}");
    assert!(answer.stderr.is_empty());
    assert!(document.passed);
    assert_eq!(document.scope, "deep");
    assert_eq!(document.profile.as_deref(), Some("desk"));
    assert!(!document.results.is_empty());
    assert!(
        document.results.iter().all(|result| result.status == "ok"),
        "{document:?}"
    );
    assert_eq!(document.counts.failed, 0);
    assert_eq!(document.counts.ok, document.results.len());

    let text = invoke(
        &m,
        Verb::Verify {
            deep: false,
            json: false,
        },
        cx,
    );
    assert_eq!(text.code, 0);
    assert!(text.stdout.contains("passed:"), "{}", text.stdout);
}

#[gpui::test]
fn verify_exits_1_when_a_required_requirement_failed(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(DRIVE);
    // The drive is not mounted.
    let (answer, document) = verify_json(&m, true, cx);
    assert_eq!(answer.code, EXIT_FAILED, "{answer:?}");
    assert!(answer.stderr.contains("required"), "{}", answer.stderr);
    assert!(!document.passed);
    assert!(document.counts.failed >= 1);
    assert!(
        document
            .results
            .iter()
            .any(|result| result.status == "failed" && !result.advisory),
        "{document:?}"
    );
    let failed = document
        .results
        .iter()
        .find(|result| result.status == "failed")
        .unwrap();
    assert!(failed.message.is_some());
}

#[gpui::test]
fn an_advisory_failure_alone_still_exits_0(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(
        r#"schema = 1
name = "Desk"

[[variable]]
scope = "all"
name = "NICE_TO_HAVE"
secret = "OPTIONAL_TOKEN"

[secrets.OPTIONAL_TOKEN]
from = ["env"]
"#,
    );
    let (answer, document) = verify_json(&m, false, cx);
    assert_eq!(answer.code, 0, "{answer:?}");
    assert!(document.passed);
    assert!(document.counts.failed >= 1, "{document:?}");
    assert!(
        document
            .results
            .iter()
            .filter(|result| result.status == "failed")
            .all(|result| result.advisory),
        "{document:?}"
    );
}

#[gpui::test]
fn verify_with_no_active_profile_passes_and_says_so(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let (answer, document) = verify_json(&m, false, cx);
    assert_eq!(answer.code, 0);
    assert_eq!(document.profile, None);
    assert_eq!(document.note.as_deref(), Some(crate::verify::NO_PROFILE));
    assert!(document.results.is_empty());
}

#[test]
fn a_usage_error_exits_2() {
    for bad in [
        "",
        "frobnicate",
        "verify --bogus",
        "verify --deep extra",
        "install --profile",
        "install --other desk",
        "uninstall --confirm",
        "uninstall extra",
    ] {
        let exit = read_verb(&words(bad)).expect_err(bad);
        assert_eq!(exit.code, EXIT_USAGE, "{bad}");
        assert!(exit.stdout.is_empty());
        assert!(exit.stderr.contains("usage:"), "{bad}: {}", exit.stderr);
    }
}

#[test]
fn the_words_name_their_verbs() {
    assert_eq!(
        parse(&words("verify --deep --json")),
        Ok(Verb::Verify {
            deep: true,
            json: true
        })
    );
    assert_eq!(
        parse(&words("verify")),
        Ok(Verb::Verify {
            deep: false,
            json: false
        })
    );
    assert_eq!(
        parse(&words("install --profile laptop")),
        Ok(Verb::Install {
            profile: Some("laptop".to_string())
        })
    );
    assert_eq!(
        parse(&words("install")),
        Ok(Verb::Install { profile: None })
    );
    assert_eq!(
        parse(&words("uninstall --confirm 3f9a2c")),
        Ok(Verb::Uninstall {
            confirm: Some("3f9a2c".to_string())
        })
    );
}

const PROFILE: &str = r#"schema = 1
name = "Desk"

[[install]]
id = "dirs"
make_directory = ["@/ws"]

[[install]]
id = "conf"
write_file = { template = "templates/tool.conf", path = "@/tool.conf" }
"#;

fn desk_files(m: &Machine, template: &str) -> DefinitionFiles {
    DefinitionFiles::new([
        (
            "profiles/desk/profile.toml".to_string(),
            PROFILE.replace('@', &m.root.to_string_lossy()),
        ),
        (
            "profiles/desk/templates/tool.conf".to_string(),
            template.replace('@', &m.root.to_string_lossy()),
        ),
    ])
}

/// What a person confirmed in a window earlier.
fn confirm(m: &Machine, commit: &str, files: &DefinitionFiles) {
    m.harness
        .profiles
        .store()
        .write_confirmation(
            PROJECT,
            "desk",
            commit,
            chrono::DateTime::<chrono::Utc>::UNIX_EPOCH,
            "earlier",
            &files.profile_folder("desk"),
            PersonAtKeyboard::for_test(),
        )
        .unwrap();
}

fn master(m: &Machine, commit: &str, files: DefinitionFiles) {
    m.harness.repos.commit(commit, files);
    m.harness.repos.verify(commit);
}

#[gpui::test]
fn install_refuses_a_profile_that_differs_from_the_confirmed_one(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let confirmed = desk_files(&m, "home = @\n");
    confirm(&m, "c1", &confirmed);
    master(&m, "c2", desk_files(&m, "home = @\nextra = 1\n"));

    let answer = invoke(&m, Verb::Install { profile: None }, cx);
    assert_eq!(answer.code, EXIT_FAILED, "{answer:?}");
    assert!(
        answer.stderr.contains(
            "project profile 'desk' differs from what you confirmed on this machine; run project \
             profile: install in a window to review it"
        ),
        "{}",
        answer.stderr
    );
    assert!(!m.path("ws").exists() && !m.path("tool.conf").exists());
    assert!(
        m.harness
            .profiles
            .store()
            .read_manifest(PROJECT, "desk")
            .unwrap()
            .is_none()
    );
}

#[gpui::test]
fn install_refuses_a_profile_never_confirmed_here(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    master(&m, "c1", desk_files(&m, "home = @\n"));
    let answer = invoke(
        &m,
        Verb::Install {
            profile: Some("desk".to_string()),
        },
        cx,
    );
    assert_eq!(answer.code, EXIT_FAILED, "{answer:?}");
    assert!(
        answer.stderr.contains("has not been confirmed"),
        "{}",
        answer.stderr
    );
    assert!(!m.path("ws").exists());

    let answer = invoke(
        &m,
        Verb::Install {
            profile: Some("laptop".to_string()),
        },
        cx,
    );
    assert_eq!(answer.code, EXIT_FAILED);
    assert!(answer.stderr.contains("'laptop' is not on master"));
}

fn code_of(answer: &Answer) -> String {
    let (_, rest) = answer
        .stdout
        .split_once("run again with --confirm ")
        .unwrap_or_else(|| panic!("no confirm code: {}", answer.stdout));
    let code = rest.split_whitespace().next().unwrap().to_string();
    assert_eq!(code.len(), 6);
    assert!(code.chars().all(|c| c.is_ascii_hexdigit()), "{code}");
    code
}

#[gpui::test]
fn install_installs_a_confirmed_profile_and_uninstall_needs_the_right_code(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    let files = desk_files(&m, "home = @\n");
    confirm(&m, "c1", &files);
    master(&m, "c1", files);

    let answer = invoke(&m, Verb::Install { profile: None }, cx);
    assert_eq!(answer.code, 0, "{answer:?}");
    assert!(
        answer.stdout.starts_with("Installed 2 of 2."),
        "{}",
        answer.stdout
    );
    assert!(m.path("ws").is_dir());
    assert!(m.path("tool.conf").is_file());

    // A second install changes nothing.
    let before = std::fs::read_to_string(m.path("tool.conf")).unwrap();
    let again = invoke(&m, Verb::Install { profile: None }, cx);
    assert_eq!(again.code, 0, "{again:?}");
    assert_eq!(
        std::fs::read_to_string(m.path("tool.conf")).unwrap(),
        before
    );

    // Uninstall shows the list and the code, and removes nothing.
    let shown = invoke(&m, Verb::Uninstall { confirm: None }, cx);
    assert_eq!(shown.code, 0, "{shown:?}");
    assert!(shown.stdout.contains("Removed 2, kept 0, not reversed 0"));
    let code = code_of(&shown);
    assert!(m.path("ws").is_dir() && m.path("tool.conf").is_file());

    // A wrong code removes nothing and prints the list again.
    let wrong = if code == "000000" { "111111" } else { "000000" };
    let refused = invoke(
        &m,
        Verb::Uninstall {
            confirm: Some(wrong.to_string()),
        },
        cx,
    );
    assert_eq!(refused.code, EXIT_FAILED, "{refused:?}");
    assert!(refused.stdout.contains("nothing was removed"));
    assert_eq!(code_of(&refused), code);
    assert!(m.path("ws").is_dir() && m.path("tool.conf").is_file());
    assert!(
        m.harness
            .profiles
            .store()
            .read_manifest(PROJECT, "desk")
            .unwrap()
            .is_some()
    );

    // The right code removes what the list said.
    let removed = invoke(
        &m,
        Verb::Uninstall {
            confirm: Some(code),
        },
        cx,
    );
    assert_eq!(removed.code, 0, "{removed:?}");
    assert!(removed.stdout.contains("Removed 2, kept 0, not reversed 0"));
    assert!(!m.path("ws").exists() && !m.path("tool.conf").exists());

    // With no install record there is nothing to remove.
    let none = invoke(&m, Verb::Uninstall { confirm: None }, cx);
    assert_eq!(none.code, EXIT_FAILED);
    assert!(none.stderr.contains("No install record"), "{}", none.stderr);
}

/// The profile of the parity fixture: every line of the requirement mapping's parity row
/// written in D3's kinds, over a temporary folder (`@`): lanes with their re-read values, drives
/// and the link that joins them, the separate and length rules, a slot pool with a guard, a mutex
/// pool for the index and one for merges, a timer that runs logged out, the environment of a
/// release check with an unset, a seed command and per-tree hooks, probes, tools with hints,
/// floors and caps.
const PARITY: &str = r#"schema = 1
name = "Parity desktop"
description = "every parity line of the design, in the profile's own kinds"

[expects]
host = "parity-host*"
os = "linux"
drive_labels = ["FAST", "BULK"]
scheduler = "systemd-user"

[drives.bulk]
mount = "@/bulk"
label = "BULK"

[drives.fast]
mount = "@/fast"
role = "builds"
label = "FAST"
floor_gb = 25
hint = "unlock and mount the drive, then retry"

[links.workspace]
path = "{home}/workspace"
target = "{drive.fast}/workspace"

[locations]
repository = { path = "{loc.ws}/project" }
ws = { path = "{home}/workspace" }
"repo.app" = { path = "{loc.ws}/app" }
worktrees = { path = "{drive.fast}/trees/{repo}", drive = "fast" }
"worktrees.app" = { path = "{drive.bulk}/trees/{repo}", drive = "bulk" }
separate = [["worktrees", "worktrees.app", "repository", "repo.app"]]

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "bulk"
dirs = { target = { path = "{drive.bulk}/lanes/{lane}/target", drive = "bulk" }, scratch = { path = "{drive.fast}/t/{lane_index}", drive = "fast", max_bytes = 80 } }
trees = { app = { path = "{drive.bulk}/lanes/{lane}/app" } }
floors_gb = { target = 25 }
[lanes.build.lane.env]
BUILD_PARALLELISM = "{value.jobs}"

[pools.compile]
size = 1
guard = { free_memory_gb = 3 }

[pools.index]
size = 1

[pools.merge]
size = 1

[timers.nightly-check]
at = ["04:30"]
catch_up = false
logged_out = true

[[variable]]
scope = "all"
name = "PROJECT_FLAG"
value = "1"

[[variable]]
scope = "all"
name = "PATH"
path_add = ["{home}/bin"]

[[variable]]
scope = "kind:build"
name = "OLD_FLAG"
unset = true

[[variable]]
scope = "timer:nightly-check"
name = "RELEASE_FLAG"
value = "1"

[[variable]]
scope = "all"
name = "SERVICE_LOGIN"
secret = "API_TOKEN"

[secrets.API_TOKEN]
from = ["env", "file:{home}/.config/parity/token"]
required = false

[tools.git]
version = ["git", "--version"]
pattern = "^git version 2\\."
hint = "install git with the system package manager"

[values]
jobs = 4
cap_target_gb = 100

[hooks]
tree_created = "scripts/tree-setup.sh"
[hooks.kinds.build]
before_job = "scripts/before-job.sh"
after_job = "scripts/sweep.sh"

[settings]
"repository.snapshot_interval_minutes" = 30

[[requirement]]
probe = "scripts/check-login.sh"
advisory = false
deep = false
timeout_seconds = 5

[[requirement]]
probe = "scripts/check-strays.sh"
advisory = true
deep = true
timeout_seconds = 30

[[install]]
id = "lane-dirs"
make_directory = ["{loc.lanes.build.*.target}"]
[[install]]
id = "workspace-link"
make_link = "workspace"
[[install]]
id = "release-env"
set_variable = "timer:nightly-check"
[[install]]
id = "nightly"
install_timer = "nightly-check"
[[install]]
id = "seed-index"
run_command = { script = "scripts/seed-index.sh", args = ["{loc.repo.app}"], cwd = "{loc.ws}", skip_if = "scripts/index-is-current.sh", undo = "scripts/drop-index.sh", continue_on_failure = false }
[[install]]
id = "tool-config"
write_file = { template = "templates/tool.conf", path = "{home}/.config/parity/tool.conf" }
"#;

#[test]
fn a_profile_written_from_the_parity_fixture_validates() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let folder = root.join("profiles/desk");
    std::fs::create_dir_all(&folder).unwrap();
    let text = PARITY.replace('@', &root.to_string_lossy());
    std::fs::write(folder.join("profile.toml"), &text).unwrap();
    let written = std::fs::read_to_string(folder.join("profile.toml")).unwrap();

    // The first layer, as the landing check and the folder see it.
    let problems =
        crate::folder::validate_profiles_folder(Path::new("profiles/desk/profile.toml"), &written);
    assert!(problems.is_empty(), "{problems:?}");

    // The model's own rules, warnings included.
    let profile =
        bongos_project_profile_model::parse_profile("profiles/desk/profile.toml", &written)
            .unwrap_or_else(|problem| panic!("{problem}"));
    let found = bongos_project_profile_model::validate::validate(
        "profiles/desk/profile.toml",
        &profile,
        &crate::folder::default_rules(),
    );
    assert!(found.is_empty(), "{found:?}");
    assert_eq!(profile.install.len(), 6);
    assert_eq!(profile.pools.len(), 3);

    // And master reads it as a profile of the project.
    let files = DefinitionFiles::new([
        ("profiles/desk/profile.toml".to_string(), written),
        (
            "lanes/lanes.toml".to_string(),
            crate::lane_source_tests::LANES.to_string(),
        ),
    ]);
    let at = crate::commits::CommitProfiles::from_files(&files);
    assert!(at.profiles.contains_key("desk"));
}
