use crate::catalog::{Machine, suggest};
use crate::format::{Expects, ProfileProblem, parse_profile};
use crate::layers::{Layer, Sources, effective, merge_named, merge_tables};
use crate::tokens::{TokenError, TokenScope, expand};
use crate::validate::{Rules, ignored_files, validate};

const FILE: &str = "profiles/desk/profile.toml";

const EXAMPLE: &str = r#"
schema = 1
name = "Example desktop"
description = "two data drives, three build lanes"

[expects]
host = "example-host*"
os = "linux"
drive_labels = ["FAST", "BULK"]
scheduler = "systemd-user"

[drives.bulk]
mount = "/mnt/bulk"
label = "BULK"

[drives.fast]
mount = "/mnt/fast"
role = "builds"
label = "FAST"
floor_gb = 25
hint = "unlock and mount the drive, then retry"

[links.workspace]
path = "{home}/workspace"
target = "{drive.fast}/workspace"

[locations]
repository = { path = "{loc.ws}/myproject" }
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
scope = "all"
name = "SERVICE_LOGIN"
secret = "API_TOKEN"

[secrets.API_TOKEN]
from = ["env", "keychain", "file:{home}/.config/example/token"]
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
after_job = "scripts/after-job.sh"

[settings]
"repository.snapshot_interval_minutes" = 30

[[requirement]]
probe = "scripts/check-login.sh"
advisory = false
deep = false
timeout_seconds = 5

[[install]]
id = "lane-dirs"
make_directory = ["{loc.lanes.build.*.target}"]
[[install]]
id = "workspace-link"
make_link = "workspace"
[[install]]
id = "nightly-env"
set_variable = "timer:nightly-check"
[[install]]
id = "nightly"
install_timer = "nightly-check"
[[install]]
id = "prepare-cache"
run_command = { script = "scripts/prepare-cache.sh", args = ["{loc.repo.app}"], cwd = "{loc.ws}", skip_if = "scripts/cache-is-current.sh", undo = "scripts/drop-cache.sh", continue_on_failure = false }
[[install]]
id = "tool-config"
write_file = { template = "templates/tool.conf", path = "{home}/.config/example/tool.conf" }
"#;

fn rules() -> Rules {
    Rules::with_defaults(vec!["repository.snapshot_interval_minutes".to_string()])
}

fn parsed(text: &str) -> crate::Profile {
    parse_profile(FILE, text).unwrap_or_else(|problem| panic!("{problem}"))
}

fn problems(text: &str) -> Vec<ProfileProblem> {
    validate(FILE, &parsed(text), &rules())
}

/// The text of `EXAMPLE` with `extra` appended.
fn with(extra: &str) -> String {
    format!("{EXAMPLE}\n{extra}\n")
}

fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .unwrap_or_else(|| panic!("{needle} not in text"))
        + 1
}

fn assert_one_error(found: &[ProfileProblem], line: usize, part: &str) {
    let errors: Vec<_> = found.iter().filter(|p| !p.warning).collect();
    assert_eq!(errors.len(), 1, "{found:?}");
    assert_eq!(errors[0].file, FILE);
    assert_eq!(errors[0].line, line, "{}", errors[0]);
    assert!(errors[0].reason.contains(part), "{}", errors[0]);
    assert!(errors[0].to_string().starts_with(FILE));
}

#[test]
fn the_example_parses_and_validates() {
    let profile = parsed(EXAMPLE);
    assert_eq!(profile.name, "Example desktop");
    assert_eq!(profile.install.len(), 6);
    assert_eq!(profile.lanes["build"].count, Some(2));
    assert_eq!(profile.locations.named.len(), 5);
    assert_eq!(
        profile.lines.of("drives.fast"),
        line_of(EXAMPLE, "[drives.fast]")
    );
    let found = problems(EXAMPLE);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn every_value_kind_round_trips() {
    let profile = parsed(EXAMPLE);
    let text = profile.to_toml().unwrap();
    let again = parse_profile(FILE, &text).unwrap_or_else(|p| panic!("{p}\n{text}"));
    assert_eq!(profile, again);
    assert_eq!(text, again.to_toml().unwrap());
}

#[test]
fn an_unknown_key_names_file_and_line() {
    let text = EXAMPLE.replace("role = \"builds\"", "role = \"builds\"\nspeed = 3");
    let problem = parse_profile(FILE, &text).unwrap_err();
    assert_eq!(problem.file, FILE);
    assert_eq!(problem.line, line_of(&text, "speed = 3"));
    assert!(problem.reason.contains("speed"), "{problem}");

    let text = with("[nonsense]\nx = 1");
    let problem = parse_profile(FILE, &text).unwrap_err();
    assert_eq!(problem.line, line_of(&text, "[nonsense]"), "{problem}");
}

#[test]
fn an_unsupported_schema_names_its_line() {
    let problem = parse_profile(FILE, "name = \"x\"\nschema = 2\n").unwrap_err();
    assert_eq!(problem.line, 2);
    assert!(problem.reason.contains("schema 2"));
}

#[test]
fn an_unknown_token_fails_with_its_line() {
    let text = EXAMPLE.replace(
        "{home}/workspace\"\ntarget",
        "{homedir}/workspace\"\ntarget",
    );
    let found = problems(&text);
    assert_one_error(
        &found,
        line_of(&text, "{homedir}"),
        "unknown token `{homedir}`",
    );
}

#[test]
fn a_token_out_of_scope_fails_with_its_line() {
    let text = EXAMPLE.replace(
        "target = \"{drive.fast}/workspace\"",
        "target = \"{drive.fast}/{lane}\"",
    );
    let found = problems(&text);
    assert_one_error(&found, line_of(&text, "{lane}\""), "not available here");
}

#[test]
fn a_location_cycle_fails_with_its_line() {
    let text = EXAMPLE.replace(
        "ws = { path = \"{home}/workspace\" }",
        "ws = { path = \"{loc.repository}/up\" }",
    );
    let found = problems(&text);
    let errors: Vec<_> = found.iter().filter(|p| !p.warning).collect();
    assert!(!errors.is_empty());
    assert!(
        errors.iter().all(|p| p.reason.contains("cycle")),
        "{found:?}"
    );
    assert!(errors.iter().any(|p| p.line == line_of(&text, "ws = {")));
}

#[test]
fn expansion_handles_scopes_and_leaves_repo_in_place() {
    let mut scope = TokenScope {
        home: "/home/u".into(),
        host: "box".into(),
        ..TokenScope::default()
    };
    scope.drives.insert("fast".into(), "/mnt/fast".into());
    scope.locations.insert("a".into(), "{drive.fast}/a".into());
    scope.locations.insert("b".into(), "{loc.a}/b".into());
    scope.values.insert("jobs".into(), "4".into());
    assert_eq!(
        expand("{loc.b}/{repo}/{value.jobs}/{home}", &scope).unwrap(),
        "/mnt/fast/a/b/{repo}/4//home/u"
    );
    assert_eq!(
        expand("{lane}", &scope),
        Err(TokenError::OutOfScope("lane".into()))
    );
    scope.lane = Some("build-1".into());
    assert_eq!(expand("{lane}", &scope).unwrap(), "build-1");
    assert_eq!(
        expand("{drive.slow}", &scope),
        Err(TokenError::UnknownDrive("slow".into()))
    );
    assert!(matches!(
        expand("{home", &scope),
        Err(TokenError::Unterminated(_))
    ));
    scope.locations.insert("a".into(), "{loc.b}".into());
    assert!(matches!(
        expand("{loc.a}", &scope),
        Err(TokenError::Cycle(_))
    ));
}

#[test]
fn a_seventh_install_action_kind_fails_with_its_line() {
    let text = with("[[install]]\nid = \"extra\"\ndelete_file = \"x\"");
    let problem = parse_profile(FILE, &text).unwrap_err();
    assert_eq!(problem.file, FILE);
    assert_eq!(problem.line, line_of(&text, "delete_file"));
    assert!(problem.reason.contains("delete_file"), "{problem}");
}

#[test]
fn an_install_action_has_exactly_one_kind() {
    let text = with(
        "[[install]]\nid = \"two\"\nmake_link = \"workspace\"\ninstall_timer = \"nightly-check\"",
    );
    let found = problems(&text);
    assert_one_error(
        &found,
        line_of(&text, "id = \"two\"") - 1,
        "more than one action",
    );
}

#[test]
fn a_script_path_must_stay_in_the_folder() {
    let text = EXAMPLE.replace("scripts/prepare-cache.sh", "../prepare-cache.sh");
    let found = problems(&text);
    assert_one_error(&found, line_of(&text, "id = \"prepare-cache\"") + 1, "`..`");

    let text = EXAMPLE.replace("scripts/before-job.sh", "/usr/bin/before-job.sh");
    let found = problems(&text);
    assert_one_error(&found, line_of(&text, "before_job"), "absolute");
}

#[test]
fn a_variable_with_a_literal_and_a_secret_fails() {
    let text = with(
        "[[variable]]\nscope = \"all\"\nname = \"LOGIN\"\nvalue = \"x\"\nsecret = \"API_TOKEN\"",
    );
    let found = problems(&text);
    assert_one_error(
        &found,
        line_of(&text, "name = \"LOGIN\"") - 2,
        "both a literal and a secret",
    );
}

#[test]
fn a_literal_under_a_secret_name_fails_and_monkey_passes() {
    let text = with("[[variable]]\nscope = \"all\"\nname = \"API_TOKEN\"\nvalue = \"x\"");
    let found = problems(&text);
    assert_one_error(
        &found,
        line_of(&text, "name = \"API_TOKEN\"") - 2,
        "variable API_TOKEN holds a literal",
    );

    let text = with("[[variable]]\nscope = \"all\"\nname = \"MONKEY\"\nvalue = \"x\"");
    assert!(problems(&text).is_empty());

    let text = with("[[variable]]\nscope = \"all\"\nname = \"api-key\"\nvalue = \"x\"");
    assert_eq!(problems(&text).len(), 1);
}

#[test]
fn a_literal_matching_a_secret_pattern_fails() {
    let text =
        with("[[variable]]\nscope = \"all\"\nname = \"WHERE\"\nvalue = \"AKIAABCDEFGHIJKLMNOP\"");
    let found = problems(&text);
    assert_eq!(found.len(), 1);
    assert!(found[0].reason.contains("looks like a secret"));
    assert!(!found[0].reason.contains("AKIA"));
}

#[test]
fn path_add_is_for_path_only() {
    let text = EXAMPLE.replace("name = \"PATH\"", "name = \"LD_PATH\"");
    let found = problems(&text);
    assert_one_error(&found, line_of(&text, "LD_PATH") - 2, "PATH only");
}

#[test]
fn an_override_outside_the_allowed_keys_fails() {
    let text = with("[settings.other]\nx = 1");
    let found = validate(FILE, &parsed(&text), &Rules::with_defaults(vec![]));
    assert!(
        found
            .iter()
            .any(|p| p.reason.contains("may not be overridden"))
    );
}

#[test]
fn duplicate_names_and_ids_fail() {
    let text = with("[[install]]\nid = \"nightly\"\nmake_link = \"workspace\"");
    let found = problems(&text);
    assert_one_error(&found, text.lines().count() - 2, "used twice");

    let text = with("[[variable]]\nscope = \"all\"\nname = \"PROJECT_FLAG\"\nvalue = \"2\"");
    assert!(
        problems(&text)
            .iter()
            .any(|p| p.reason.contains("declared twice"))
    );
}

#[test]
fn a_bad_timer_and_a_logged_out_timer_on_macos() {
    let text = EXAMPLE.replace("at = [\"04:30\"]", "at = [\"25:99\"]");
    assert!(
        problems(&text)
            .iter()
            .any(|p| p.reason.contains("timer nightly-check"))
    );

    let text = EXAMPLE.replace("os = \"linux\"", "os = \"macos\"");
    let found = problems(&text);
    assert_eq!(found.len(), 1);
    assert!(found[0].warning);
    assert_eq!(found[0].line, line_of(&text, "logged_out"));
}

#[test]
fn a_workflow_in_a_profile_is_reported_ignored() {
    let found = ignored_files(
        FILE,
        &[
            "profile.toml",
            "scripts/a.sh",
            "workflow.toml",
            "workflows/x/workflow.toml",
        ],
    );
    assert_eq!(found.len(), 2);
    assert!(
        found
            .iter()
            .all(|p| p.warning && p.reason.contains("ignored"))
    );
    assert!(
        found[0]
            .reason
            .contains("workflows do not belong in a project profile")
    );
    let repo = found[0].to_repo_problem();
    assert_eq!(repo.path, FILE);
    assert!(repo.reason.starts_with("line 1: "));
}

#[test]
fn layers_pick_the_top_layer_with_a_value() {
    let sources = Sources {
        profile: Some(0u32),
        project_default: Some(3),
        user_setting: Some(5),
        app_default: Some(7),
    };
    assert_eq!(
        effective(Some("Example desktop"), &sources),
        Some((
            0,
            Layer::Profile {
                name: "Example desktop".into()
            }
        ))
    );
    assert_eq!(effective(None, &sources), Some((3, Layer::ProjectDefault)));
    let sources = Sources {
        profile: None,
        project_default: None,
        user_setting: Some(5),
        app_default: Some(7),
    };
    assert_eq!(
        effective(Some("p"), &sources),
        Some((5, Layer::UserSetting))
    );
    let sources = Sources {
        app_default: Some(7),
        ..Sources::default()
    };
    assert_eq!(effective(None, &sources), Some((7, Layer::AppDefault)));
    assert_eq!(effective::<u32>(None, &Sources::default()), None);
}

#[test]
fn tables_merge_by_key_and_lists_by_name() {
    let base: toml::Table = "[build]\ncount = 4\nname = \"b\"\n[test]\ncount = 2"
        .parse()
        .unwrap();
    let top: toml::Table = "[build]\ncount = 0\n[extra]\ncount = 1".parse().unwrap();
    let merged = merge_tables(&base, &top);
    assert_eq!(merged["build"]["count"].as_integer(), Some(0));
    assert_eq!(merged["build"]["name"].as_str(), Some("b"));
    assert_eq!(merged["test"]["count"].as_integer(), Some(2));
    assert_eq!(merged["extra"]["count"].as_integer(), Some(1));

    let base = [("a", 1), ("b", 2)];
    let top = [("b", 20), ("c", 30)];
    let merged = merge_named(&base, &top, |entry| entry.0);
    assert_eq!(merged, vec![("a", 1), ("b", 20), ("c", 30)]);
}

#[test]
fn an_inherited_entry_cannot_be_deleted() {
    let base: toml::Table = "[pools.compile]\nsize = 2".parse().unwrap();
    let empty = toml::Table::new();
    assert_eq!(merge_tables(&base, &empty), base);
    let top: toml::Table = "[pools]".parse().unwrap();
    assert_eq!(merge_tables(&base, &top), base);
    let merged = merge_named(&["a", "b"], &["b"], |name| name);
    assert_eq!(merged, vec!["a", "b"]);
}

#[test]
fn suggest_puts_the_host_name_match_first() {
    let by_os = Expects {
        os: Some("linux".into()),
        drive_labels: vec!["FAST".into(), "BULK".into()],
        ..Expects::default()
    };
    let by_host = Expects {
        host: Some("Example-Host*".into()),
        os: Some("macos".into()),
        ..Expects::default()
    };
    let none = Expects::default();
    let machine = Machine {
        host: "example-host-2".into(),
        os: "linux".into(),
        drive_labels: vec!["FAST".into(), "BULK".into()],
    };
    let ranked = suggest(
        &[("a-os", &by_os), ("z-host", &by_host), ("m-none", &none)],
        &machine,
    );
    let slugs: Vec<_> = ranked.iter().map(|(slug, _)| slug.as_str()).collect();
    assert_eq!(slugs, ["z-host", "a-os", "m-none"]);
    assert!(ranked[0].1.host);
    assert_eq!(ranked[1].1.drive_labels, 2);
}

#[test]
fn a_runner_table_lists_labels_and_no_table_means_none() {
    assert!(parsed(EXAMPLE).runner.labels.is_empty());
    assert!(problems(EXAMPLE).iter().all(|p| p.warning));
    let text = with("[runner]\nlabels = [\"linux-x64\", \"ci_1.a\"]");
    assert_eq!(parsed(&text).runner.labels, ["linux-x64", "ci_1.a"]);
    assert!(problems(&text).iter().all(|p| p.warning));
}

#[test]
fn a_bad_runner_label_names_file_and_line() {
    let text = with("[runner]\nlabels = [\n  \"ok\",\n  \"has space\",\n]");
    assert_one_error(
        &problems(&text),
        line_of(&text, "\"has space\""),
        "runner label `has space`",
    );
    let text = with("[runner]\nlabels = [\"\"]");
    assert_one_error(
        &problems(&text),
        line_of(&text, "labels = [\"\"]"),
        "runner label ``",
    );
    let text = with("[runner]\nlabels = [\"a\",\n \"a\"]");
    assert_one_error(&problems(&text), line_of(&text, "\"a\"]"), "listed twice");
}

#[test]
fn runner_settings_hold_only_the_sections_a_runner_may_set() {
    let text = with("[runner.settings.lanes]\ncount = 2\n[runner.settings.pools]\nsize = 1");
    let profile = parsed(&text);
    assert_eq!(profile.runner.settings.len(), 2);
    assert!(problems(&text).iter().all(|p| p.warning));
    for section in crate::format::RUNNER_SETTABLE {
        let text = with(&format!("[runner.settings.{section}]\nx = 1"));
        assert!(problems(&text).iter().all(|p| p.warning), "{section}");
    }
    let text = with("[runner.settings.theme]\nx = 1");
    let found = problems(&text);
    assert_one_error(
        &found,
        line_of(&text, "[runner.settings.theme]"),
        "section `theme` is not allowed",
    );
}

#[test]
fn the_settings_table_of_a_profile_still_validates_against_the_overridable_keys() {
    let text = with("[runner]\nlabels = [\"mac\"]\n[runner.settings.lanes]\nx = 1");
    assert!(problems(&text).iter().all(|p| p.warning));
    let text = with("[settings.other]\nx = 1\n[runner.settings.lanes]\nx = 1");
    let found = validate(FILE, &parsed(&text), &Rules::with_defaults(vec![]));
    assert!(
        found
            .iter()
            .any(|p| p.reason.contains("may not be overridden"))
    );
    let ok = validate(
        FILE,
        &parsed(EXAMPLE),
        &Rules::with_defaults(vec!["repository.snapshot_interval_minutes".to_string()]),
    );
    assert!(ok.iter().all(|p| p.warning), "{ok:?}");
}

#[test]
fn cache_declarations_parse() {
    let text = with(
        "[[cache]]\nname = \"cargo\"\npaths = [\"{home}/.cargo/registry\", \"{drive.fast}/target\"]\n\
         key_files = [\"Cargo.lock\"]\nkey_env = [\"RUSTFLAGS\"]\nsave = [\"build\"]\n\
         [[cache]]\nname = \"npm\"\npaths = [\"{home}/.npm\"]",
    );
    let profile = parsed(&text);
    assert_eq!(profile.cache.len(), 2);
    assert_eq!(profile.cache[0].name, "cargo");
    assert_eq!(profile.cache[0].key_files, ["Cargo.lock"]);
    assert_eq!(profile.cache[0].key_env, ["RUSTFLAGS"]);
    assert_eq!(
        profile.cache[0].save,
        crate::format::CacheSave::Kinds(vec!["build".to_string()])
    );
    assert_eq!(profile.cache[1].save, crate::format::CacheSave::Never);
    assert!(problems(&text).iter().all(|p| p.warning));
    let again = parsed(&format!("schema = 1\nname = \"x\"\n{}", {
        let toml = profile.to_toml().unwrap();
        toml.split_once("[[cache]]")
            .map(|(_, rest)| format!("[[cache]]{rest}"))
            .unwrap()
    }));
    assert_eq!(again.cache, profile.cache);
    let never = parsed(&with(
        "[[cache]]\nname = \"a\"\npaths = [\"{home}/a\"]\nsave = \"never\"",
    ));
    assert_eq!(never.cache[0].save, crate::format::CacheSave::Never);
}

#[test]
fn an_old_profile_round_trips_byte_identical() {
    let text = parsed(&with(
        "[[cache]]\nname = \"cargo\"\npaths = [\"{home}/.cargo\"]\nkey_files = [\"Cargo.lock\"]",
    ))
    .to_toml()
    .unwrap();
    for key in [
        "key_files_in",
        "restore_prefixes",
        "writer",
        "keep",
        "budget",
        "warm",
        "secret_paths",
    ] {
        assert!(!text.contains(key), "{key} in\n{text}");
    }
    let again = parsed(&text);
    assert_eq!(again.cache[0].budget, None);
    assert_eq!(
        again.cache[0].effective_budget(),
        crate::format::CacheBudget::First
    );
    assert_eq!(again.to_toml().unwrap(), text);
}

#[test]
fn the_new_cache_warm_and_secret_path_fields_parse() {
    let example = EXAMPLE.replacen(
        "name = \"Example desktop\"\n",
        "name = \"Example desktop\"\nsecret_paths = [\"{home}/.ssh\"]\n",
        1,
    );
    let text = format!(
        "{}\n[[cache]]\nname = \"a\"\npaths = [\"{{home}}/a\"]\n\
         key_files_in = [\"crates\"]\nrestore_prefixes = [\"a-\", \"b-\"]\nwriter = \"build\"\n\
         keep = 3\nbudget = \"last\"\n[warm]\nrun = \"build\"\nrepository = \"owner/repo\"\n\
         every_hours = 6\nminutes = 20\n[warm.env]\nFLAVOR = \"fast\"\n",
        example
    );
    let profile = parsed(&text);
    let cache = &profile.cache[0];
    assert_eq!(cache.key_files_in, ["crates"]);
    assert_eq!(cache.restore_prefixes, ["a-", "b-"]);
    assert_eq!(cache.writer.as_deref(), Some("build"));
    assert_eq!(cache.keep, Some(3));
    assert_eq!(cache.budget, Some(crate::format::CacheBudget::Last));
    let warm = profile.warm.as_ref().unwrap();
    assert_eq!(warm.run, "build");
    assert_eq!(warm.repository, "owner/repo");
    assert_eq!(warm.every_hours, Some(6));
    assert_eq!(warm.minutes, Some(20));
    assert_eq!(warm.env["FLAVOR"], "fast");
    assert_eq!(profile.secret_paths, ["{home}/.ssh"]);
    let again = parsed(&profile.to_toml().unwrap());
    assert_eq!(again, profile);
    let first = parsed(&with(
        "[[cache]]\nname = \"a\"\npaths = [\"{home}/a\"]\nbudget = \"first\"",
    ));
    assert_eq!(
        first.cache[0].budget,
        Some(crate::format::CacheBudget::First)
    );
}

#[test]
fn a_wrong_typed_writer_or_budget_is_a_parse_error_naming_its_line() {
    for (field, value) in [("writer", "3"), ("budget", "3"), ("budget", "\"middle\"")] {
        let text = with(&format!(
            "[[cache]]\nname = \"a\"\npaths = [\"{{home}}/a\"]\n{field} = {value}"
        ));
        let error = parse_profile(FILE, &text).unwrap_err();
        assert_eq!(error.line, line_of(&text, &format!("{field} = {value}")));
        assert!(!error.warning);
    }
}

#[test]
fn each_bad_cache_form_is_refused_with_a_message_naming_it() {
    let one = |body: &str, part: &str| {
        let text = with(&format!("[[cache]]\n{body}"));
        let found = problems(&text);
        let errors: Vec<_> = found.iter().filter(|p| !p.warning).collect();
        assert_eq!(errors.len(), 1, "{body}: {found:?}");
        assert!(errors[0].reason.contains(part), "{body}: {}", errors[0]);
    };
    one("name = \"\"\npaths = [\"{home}/a\"]", "cache name is empty");
    one(
        "name = \"Bad Name\"\npaths = [\"{home}/a\"]",
        "cache name `Bad Name`",
    );
    one("name = \"a\"\npaths = []", "has no paths");
    one("name = \"a\"\npaths = [\"{nope}/a\"]", "nope");
    one("name = \"a\"\npaths = [\"\"]", "cache path is empty");
    one(
        "name = \"a\"\npaths = [\"{home}/a\"]\nkey_files = [\"/etc/passwd\"]",
        "is absolute",
    );
    one(
        "name = \"a\"\npaths = [\"{home}/a\"]\nkey_env = [\"1BAD\"]",
        "key_env `1BAD`",
    );
    one(
        "name = \"a\"\npaths = [\"{home}/a\"]\nkey_env = [\"API_TOKEN\"]",
        "looks like a secret",
    );
    one(
        "name = \"a\"\npaths = [\"{home}/a\"]\nkey_env = [\"X\", \"X\"]",
        "listed twice",
    );
    one(
        "name = \"a\"\npaths = [\"{home}/a\"]\nsave = []",
        "lists no lane kind",
    );
    one(
        "name = \"a\"\npaths = [\"{home}/a\"]\nsave = [\"b\", \"b\"]",
        "lists `b` twice",
    );
    one(
        "name = \"a\"\npaths = [\"{home}/a\"]\n[[cache]]\nname = \"a\"\npaths = [\"{home}/b\"]",
        "declared twice",
    );
    let text = with("[[cache]]\nname = \"a\"\npaths = [\"{home}/a\"]\nsave = \"always\"");
    let error = parse_profile(FILE, &text).unwrap_err();
    assert!(error.reason.contains("save `always`"), "{error}");
    assert_eq!(error.line, line_of(&text, "save = \"always\""));
    let text = with("[[cache]]\nname = \"a\"\npaths = [\"{home}/a\"]\nextra = 1");
    assert!(parse_profile(FILE, &text).is_err());
}

const KEYED: &str = "[[cache]]\nname = \"c\"\npaths = [\"{home}/c\"]\nkey_files_in = [\"crates\"]\nwriter = \"warm\"\n";
const WARM: &str = "[warm]\nrun = \"build\"\nrepository = \"o/r\"\nevery_hours = 6\n";

fn keyed_errors(name: &str, body: &str) -> (String, Vec<ProfileProblem>) {
    let text = format!("schema = 1\nname = \"{name}\"\n{body}");
    let found = problems(&text).into_iter().filter(|p| !p.warning).collect();
    (text, found)
}

#[test]
fn a_well_formed_keyed_cache_with_a_warm_table_is_valid() {
    let body = format!(
        "{KEYED}restore_prefixes = [\"{{cache}}-a.b_c\", \"x\"]\nkeep = 10\nbudget = \"last\"\n{WARM}"
    );
    let (_, found) = keyed_errors("my-profile", &body);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn a_warm_table_without_every_hours_or_repository_is_valid() {
    let warm = WARM
        .replace("every_hours = 6\n", "")
        .replace("repository = \"o/r\"\n", "");
    let (text, found) = keyed_errors("my-profile", &format!("{KEYED}{warm}"));
    assert!(found.is_empty(), "{found:?}");
    let profile = parsed(&text);
    let warm = profile.warm.as_ref().unwrap();
    assert_eq!(warm.every_hours, None);
    assert_eq!(warm.repository, "");
    assert_eq!(parsed(&profile.to_toml().unwrap()), profile);
}

#[test]
fn the_prd_example_keyed_by_root_files_is_valid() {
    let cache = KEYED.replace("[\"crates\"]", "[\"Cargo.lock\", \"rust-toolchain.toml\"]");
    let (_, found) = keyed_errors("my-profile", &format!("{cache}{WARM}"));
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn each_bad_keyed_cache_form_is_refused_with_a_message_and_line() {
    let cases: [(&str, String, &str, &str); 14] = [
        (
            "no writer",
            KEYED.replace("writer = \"warm\"\n", ""),
            "key_files_in",
            "has key_files_in but no writer; set writer = \"warm\"",
        ),
        (
            "other writer",
            KEYED.replace("warm\"", "build\""),
            "writer = \"build\"",
            "only the warm job may write a keyed cache",
        ),
        (
            "writer and save",
            format!("{KEYED}save = [\"build\"]\n"),
            "writer = \"warm\"",
            "both writer and save",
        ),
        (
            "key_files",
            format!("{KEYED}key_files = [\"a\"]\n"),
            "key_files = ",
            "key_files",
        ),
        (
            "key_env",
            format!("{KEYED}key_env = [\"X\"]\n"),
            "key_env = ",
            "cache `c` is keyed by key_files_in; key_env would give the dispatcher, lane and warm jobs different keys",
        ),
        (
            "leaving path",
            KEYED.replace("\"crates\"", "\"../x\""),
            "key_files_in",
            "has `..`",
        ),
        (
            "duplicate",
            KEYED.replace("[\"crates\"]", "[\"a\", \"a\"]"),
            "key_files_in",
            "lists `a` twice",
        ),
        (
            "bad prefix",
            format!("{KEYED}restore_prefixes = [\"a b\"]\n"),
            "restore_prefixes",
            "restore prefix `a b`",
        ),
        (
            "cache token inside",
            format!("{KEYED}restore_prefixes = [\"a{{cache}}\"]\n"),
            "restore_prefixes",
            "restore prefix",
        ),
        (
            "long prefix",
            format!("{KEYED}restore_prefixes = [\"{}\"]\n", "a".repeat(201)),
            "restore_prefixes",
            "1 to 200",
        ),
        (
            "keep zero",
            format!("{KEYED}keep = 0\n"),
            "keep = 0",
            "keep 0 is not 1 to 10",
        ),
        (
            "keep eleven",
            format!("{KEYED}keep = 11\n"),
            "keep = 11",
            "keep 11 is not 1 to 10",
        ),
        (
            "writer unkeyed",
            "[[cache]]\nname = \"c\"\npaths = [\"{home}/c\"]\nwriter = \"warm\"\n".to_string(),
            "writer",
            "cache `c` has writer but no key_files_in",
        ),
        (
            "empty key_files_in entry",
            KEYED.replace("\"crates\"", "\"\""),
            "key_files_in",
            "is empty",
        ),
    ];
    for (label, cache, line_needle, reason) in cases {
        let body = format!("{cache}{WARM}");
        let (text, found) = keyed_errors("ok", &body);
        let hit = found.iter().find(|p| p.reason.contains(reason));
        let hit = hit.unwrap_or_else(|| panic!("{label}: {found:?}"));
        assert_eq!(hit.line, line_of(&text, line_needle), "{label}: {hit}");
    }
}

#[test]
fn keyed_only_fields_on_an_unkeyed_cache_and_warm_pairing_are_refused() {
    let unkeyed = "[[cache]]\nname = \"c\"\npaths = [\"{home}/c\"]\n";
    for (field, line) in [
        ("restore_prefixes", "restore_prefixes = [\"a\"]"),
        ("keep", "keep = 3"),
        ("budget", "budget = \"last\""),
    ] {
        let (text, found) = keyed_errors("x", &format!("{unkeyed}{line}\n"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].reason.contains(&format!(
                "cache `c` sets `{field}`, which only a cache with key_files_in uses"
            )),
            "{}",
            found[0]
        );
        assert_eq!(found[0].line, line_of(&text, line));
    }
    let (_, found) = keyed_errors("x", KEYED);
    assert!(
        found.iter().any(|p| p.reason.contains("no [warm] table")),
        "{found:?}"
    );
    let (text, found) = keyed_errors("x", &format!("{unkeyed}{WARM}"));
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].reason.contains("[warm] is unused"));
    assert_eq!(found[0].line, line_of(&text, "[warm]"));
}

#[test]
fn warm_table_fields_and_keyed_profile_names_are_checked() {
    for (label, warm, reason) in [
        (
            "zero hours",
            WARM.replace("6", "0"),
            "every_hours is not 1 to 144",
        ),
        (
            "many hours",
            WARM.replace("6", "145"),
            "every_hours is not 1 to 144",
        ),
        (
            "empty run",
            WARM.replace("\"build\"", "\"\""),
            "warm run is empty",
        ),
        (
            "secret env",
            format!("{WARM}[warm.env]\nAPI_TOKEN = \"x\"\n"),
            "looks like a secret",
        ),
    ] {
        let (_, found) = keyed_errors("ok", &format!("{KEYED}{warm}"));
        assert!(
            found.iter().any(|p| p.reason.contains(reason)),
            "{label}: {found:?}"
        );
    }
    for name in ["My Profile", &"a".repeat(65)] {
        let (text, found) = keyed_errors(name, &format!("{KEYED}{WARM}"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].reason.contains("is not 1 to 64 of [a-z0-9-]"));
        assert_eq!(found[0].line, line_of(&text, "name = "));
    }
    let old = "[[cache]]\nname = \"c\"\npaths = [\"{home}/c\"]\nkey_env = [\"X\"]\nsave = [\"a\", \"b\"]\n";
    let (_, found) = keyed_errors("My Old Profile", old);
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn the_cache_cap_and_toolchain_key_fields_parse_and_default_to_absent() {
    let plain = parsed(&with("[[cache]]\nname = \"a\"\npaths = [\"{home}/a\"]"));
    assert_eq!(plain.cache[0].max_bytes, None);
    assert!(plain.cache[0].key_toolchain.is_empty());
    assert!(!plain.to_toml().unwrap().contains("key_toolchain"));
    let (text, found) = keyed_errors(
        "my-profile",
        &format!(
            "{KEYED}max_bytes = 1000000\nkey_toolchain = [\"rustc --version\", \"cc --version\"]\n{WARM}"
        ),
    );
    let profile = parsed(&text);
    assert_eq!(profile.cache[0].max_bytes, Some(1_000_000));
    assert_eq!(
        profile.cache[0].key_toolchain,
        ["rustc --version", "cc --version"]
    );
    assert!(found.is_empty(), "{found:?}");
    assert_eq!(parsed(&profile.to_toml().unwrap()), profile);
}

#[test]
fn a_glob_in_the_path_of_a_cache_with_a_cap_or_toolchain_commands_is_refused() {
    for extra in ["max_bytes = 5", "key_toolchain = [\"rustc --version\"]"] {
        let (_, found) = keyed_errors(
            "my-profile",
            &format!(
                "[[cache]]\nname = \"a\"\npaths = [\"{{home}}/a/*\"]\nkey_files_in = [\"crates\"]\nwriter = \"warm\"\n{extra}\n{WARM}"
            ),
        );
        assert!(
            found
                .iter()
                .any(|p| p.reason.contains("cache `a` path `{home}/a/*` is a glob")),
            "{extra}: {found:?}"
        );
    }
    // A plain cache and a keyed one with neither surface keep their globs.
    for extra in ["", "key_files_in = [\"a\"]\nwriter = \"warm\""] {
        let text = with(&format!(
            "[[cache]]\nname = \"a\"\npaths = [\"{{home}}/a/*\"]\n{extra}"
        ));
        assert!(
            problems(&text)
                .iter()
                .all(|p| !p.reason.contains("is a glob")),
            "{extra}"
        );
    }
}

#[test]
fn a_zero_cache_cap_and_an_empty_toolchain_command_are_refused() {
    let (zero, found) = keyed_errors("my-profile", &format!("{KEYED}max_bytes = 0\n{WARM}"));
    assert_one_error(
        &found,
        line_of(&zero, "max_bytes = 0"),
        "cache `c` max_bytes is 0",
    );
    for command in ["", "  "] {
        let (text, found) = keyed_errors(
            "my-profile",
            &format!("{KEYED}key_toolchain = [\"{command}\"]\n{WARM}"),
        );
        assert_one_error(
            &found,
            line_of(&text, "key_toolchain"),
            "cache `c` key_toolchain command is empty",
        );
    }
}

#[test]
fn a_cache_cap_or_toolchain_key_on_a_cache_that_is_not_keyed_is_refused() {
    for (extra, field) in [
        ("max_bytes = 1000", "max_bytes"),
        ("key_toolchain = [\"rustc --version\"]", "key_toolchain"),
    ] {
        let text = with(&format!(
            "[[cache]]\nname = \"a\"\npaths = [\"{{home}}/a\"]\n{extra}"
        ));
        assert_one_error(
            &problems(&text),
            line_of(&text, extra),
            &format!("cache `a` sets `{field}`, which needs a keyed cache (one with key_files_in)"),
        );
    }
    // An unkeyed cache without either field validates as it always did.
    let old = with("[[cache]]\nname = \"a\"\npaths = [\"{home}/a\"]\nkey_env = [\"X\"]");
    assert!(problems(&old).iter().all(|p| p.warning));
}

#[test]
fn d5_scopes_get_the_variable_and_set_variable_messages_as_before() {
    // (scope, valid for a variable, valid for set_variable, values read in the lane token scope)
    let rows = [
        ("lane:implement", true, true, true),
        ("lane:implement-3", true, true, true),
        ("lane:implement-0", true, true, true),
        ("lane:implement-007", true, true, true),
        ("kind:", false, true, false),
        ("lane:", false, true, true),
        ("timer:", false, true, false),
        ("timer:nightly", true, true, false),
        ("bogus", false, false, false),
        ("All", false, false, false),
        (" all", false, false, false),
        ("lane:implement-{lane_index}", true, true, true),
    ];
    for (scope, variable_ok, set_variable_ok, lane_tokens) in rows {
        let text = with(&format!(
            "[[variable]]\nscope = {scope:?}\nname = \"D5\"\nvalue = \"{{lane}}\"\n\
             [[install]]\nid = \"d5\"\nset_variable = {scope:?}"
        ));
        let reasons: Vec<String> = problems(&text)
            .into_iter()
            .filter(|problem| !problem.warning)
            .map(|problem| problem.reason)
            .collect();
        let mut expected = Vec::new();
        if !variable_ok {
            expected.push(format!(
                "scope `{scope}` is not all, kind:<kind>, lane:<lane> or timer:<name>"
            ));
        }
        if !lane_tokens {
            expected.push("token `{lane}` is not available here".to_string());
        }
        if !set_variable_ok {
            expected.push(format!("set_variable scope `{scope}` is not a scope"));
        }
        assert_eq!(reasons, expected, "{scope:?}");
    }
}

fn timeout_step(extra: &str) -> String {
    with(&format!(
        "[[install]]\nid = \"slow\"\nrun_command = {{ script = \"scripts/slow.sh\"{extra} }}"
    ))
}

#[test]
fn an_install_step_timeout_parses_and_defaults_to_ten_minutes() {
    let profile = parsed(&timeout_step(", timeout_minutes = 30"));
    let step = profile.install.last().unwrap().run_command.clone().unwrap();
    assert_eq!(step.timeout_minutes, Some(30));
    assert_eq!(step.timeout(), std::time::Duration::from_secs(30 * 60));
    let profile = parsed(&timeout_step(""));
    let step = profile.install.last().unwrap().run_command.clone().unwrap();
    assert_eq!(step.timeout_minutes, None);
    assert_eq!(step.timeout(), std::time::Duration::from_secs(10 * 60));
    assert_eq!(crate::format::DEFAULT_INSTALL_STEP_TIMEOUT_MINUTES, 10);
    assert_eq!(crate::format::MAX_INSTALL_STEP_TIMEOUT_MINUTES, 120);
}

#[test]
fn an_install_step_timeout_outside_one_to_120_minutes_is_refused() {
    for bad in [0, 121] {
        let text = timeout_step(&format!(", timeout_minutes = {bad}"));
        let found = problems(&text);
        assert_one_error(
            &found,
            line_of(&text, "timeout_minutes"),
            &format!("install slow timeout_minutes is {bad}; it must be 1 to 120"),
        );
    }
    for good in [1, 120] {
        let found = problems(&timeout_step(&format!(", timeout_minutes = {good}")));
        assert!(found.iter().all(|p| p.warning), "{found:?}");
    }
}
