use std::collections::{BTreeMap, BTreeSet};

use crate::confirmation::{Files, sha256_hex};
use crate::format::parse_profile;
use crate::manifest::{
    ActionKind, CommandRecord, Entry, EntryState, EnvRecord, INTERRUPTED, LinkRecord, Manifest,
    PathState, env_file_names, settle,
};
use crate::plan::{LineState, PlanMachine, Planned, Undo, build, paths_needed};
use crate::requirements::{Kind, Recorded, installed};
use crate::tokens::TokenScope;

const PROFILE: &str = r#"schema = 1
name = "Desk"

[drives.fast]
mount = "/mnt/fast"
role = "builds"
hint = "mount it"

[links.workspace]
path = "{home}/workspace"
target = "{drive.fast}/workspace"

[locations]
ws = { path = "{drive.fast}/ws", drive = "fast" }

[values]
jobs = 4

[[variable]]
scope = "timer:nightly"
name = "FLAG"
value = "it's {value.jobs}"

[[variable]]
scope = "timer:nightly"
name = "TOKEN"
secret = "API_TOKEN"

[[variable]]
scope = "timer:nightly"
name = "PATH"
path_add = ["{home}/bin"]

[[install]]
id = "dirs"
make_directory = ["ws", "{loc.lanes.build.*.target}"]

[[install]]
id = "link"
make_link = "workspace"

[[install]]
id = "conf"
write_file = { template = "templates/tool.conf", path = "{home}/.config/tool.conf" }

[[install]]
id = "env"
set_variable = "timer:nightly"

[[install]]
id = "prepare"
run_command = { script = "scripts/prepare.sh", args = ["{loc.ws}", "a b"], undo = "scripts/undo.sh" }
"#;

fn files() -> Files {
    BTreeMap::from([
        ("profile.toml".to_string(), PROFILE.as_bytes().to_vec()),
        (
            "templates/tool.conf".to_string(),
            b"home = {home}\n".to_vec(),
        ),
        ("scripts/prepare.sh".to_string(), b"#!/bin/sh\n".to_vec()),
        ("scripts/undo.sh".to_string(), b"#!/bin/sh\n".to_vec()),
    ])
}

fn machine() -> PlanMachine {
    PlanMachine {
        scope: TokenScope {
            home: "/home/u".to_string(),
            project: "abc".to_string(),
            profile: "desk".to_string(),
            host: "desk-1".to_string(),
            drives: BTreeMap::from([("fast".to_string(), "/mnt/fast".to_string())]),
            locations: BTreeMap::from([("ws".to_string(), "{drive.fast}/ws".to_string())]),
            values: BTreeMap::from([("jobs".to_string(), "4".to_string())]),
            ..TokenScope::default()
        },
        os: "linux".to_string(),
        lane_dirs: BTreeMap::from([(
            "lanes.build.*.target".to_string(),
            vec![
                "/mnt/fast/lanes/build-1/target".to_string(),
                "/mnt/fast/lanes/build-2/target".to_string(),
            ],
        )]),
        env_dir: "/state/p/desk/env".to_string(),
        paths: BTreeMap::new(),
        engine_only: Default::default(),
    }
}

fn dir() -> PathState {
    PathState::Directory { empty: false }
}

#[test]
fn a_fresh_machine_plans_every_line_will_with_exact_text_and_no_value() {
    let profile = parse_profile("profile.toml", PROFILE).unwrap();
    let plan = build(&profile, &files(), None, &machine());
    let states: Vec<&LineState> = plan.lines.iter().map(|line| &line.state).collect();
    assert!(
        states.iter().all(|state| **state == LineState::Will),
        "{plan:#?}"
    );
    assert!(
        plan.lines.iter().all(|line| line.problem.is_none()),
        "{plan:#?}"
    );
    let texts: Vec<&str> = plan.lines.iter().map(|line| line.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "make directory /mnt/fast/ws, /mnt/fast/lanes/build-1/target, \
             /mnt/fast/lanes/build-2/target",
            "make link /home/u/workspace -> /mnt/fast/workspace",
            "write file /home/u/.config/tool.conf from templates/tool.conf",
            "set variables of scope timer:nightly in /state/p/desk/env/timer:nightly.env: \
             FLAG, TOKEN (from secret API_TOKEN), PATH (added to)",
            "run scripts/prepare.sh /mnt/fast/ws 'a b' (undo: scripts/undo.sh)",
        ]
    );
    let env = &plan.lines[3];
    assert_eq!(env.secret_names, ["API_TOKEN"]);
    assert_eq!(env.variable_names, ["FLAG", "TOKEN", "PATH"]);
    let Planned::SetVariable { text, .. } = &env.action else {
        panic!("{env:?}");
    };
    assert_eq!(
        text,
        "# Environment of scope timer:nightly, written by bongos for project profile desk.\n\
         FLAG='it'\\''s 4'\n# TOKEN from secret API_TOKEN\n# PATH += /home/u/bin\n"
    );
    assert_eq!(
        env_file_names(text),
        BTreeSet::from(["FLAG".to_string(), "TOKEN".to_string(), "PATH".to_string()])
    );
    let Planned::MakeDirectory { dirs } = &plan.lines[0].action else {
        panic!();
    };
    assert!(
        dirs.iter()
            .all(|dir| dir.drive.as_ref().is_some_and(|drive| drive.name == "fast"))
    );
    assert_eq!(plan.lines[4].undo, Undo::Declared);
}

#[test]
fn with_no_manifest_what_exists_is_planned_exists_and_a_different_thing_replaces() {
    let profile = parse_profile("profile.toml", PROFILE).unwrap();
    let mut machine = machine();
    for path in paths_needed(&profile, &files(), &machine) {
        if path.starts_with("/mnt/fast") {
            machine.paths.insert(path, dir());
        }
    }
    machine.paths.insert(
        "/home/u/workspace".to_string(),
        PathState::Link {
            target: "/elsewhere".to_string(),
            to_directory: true,
        },
    );
    machine.paths.insert(
        "/home/u/.config/tool.conf".to_string(),
        PathState::File {
            sha256: sha256_hex(b"home = /home/u\n"),
        },
    );
    let plan = build(&profile, &files(), None, &machine);
    assert!(matches!(plan.lines[0].state, LineState::Exists { .. }));
    assert_eq!(
        plan.lines[1].state,
        LineState::Replaces {
            path: "/home/u/workspace".to_string()
        }
    );
    assert_eq!(
        plan.lines[2].state,
        LineState::Exists {
            path: "/home/u/.config/tool.conf".to_string()
        }
    );
}

#[test]
fn recorded_done_entries_plan_already_satisfied() {
    let profile = parse_profile("profile.toml", PROFILE).unwrap();
    let mut machine = machine();
    for path in paths_needed(&profile, &files(), &machine) {
        machine.paths.insert(path, dir());
    }
    let mut manifest = Manifest::default();
    let mut entry = Entry::new("dirs", ActionKind::MakeDirectory, EntryState::Adopted, "t");
    entry.ended = Some("t".to_string());
    manifest.put(entry);
    let mut command = Entry::new("prepare", ActionKind::RunCommand, EntryState::Done, "t");
    command.command = Some(CommandRecord {
        text: "scripts/prepare.sh /mnt/fast/ws 'a b'".to_string(),
        sha256: sha256_hex(b"#!/bin/sh\n"),
        ..CommandRecord::default()
    });
    manifest.put(command);
    let plan = build(&profile, &files(), Some(&manifest), &machine);
    assert_eq!(plan.lines[0].state, LineState::AlreadySatisfied);
    assert_eq!(plan.lines[4].state, LineState::AlreadySatisfied);
}

#[test]
fn a_script_outside_the_profile_folder_is_a_problem_of_its_line() {
    let text = PROFILE.replace("scripts/prepare.sh", "../escape.sh");
    let profile = parse_profile("profile.toml", &text).unwrap();
    let plan = build(&profile, &files(), None, &machine());
    let problem = plan.lines[4].problem.clone().unwrap();
    assert!(problem.contains("outside the profile folder"), "{problem}");
}

#[test]
fn set_variable_without_an_absolute_env_folder_is_a_problem_of_its_line() {
    let profile = parse_profile("profile.toml", PROFILE).unwrap();
    let mut machine = machine();
    machine.env_dir = String::new();
    let plan = build(&profile, &files(), None, &machine);
    let problem = plan.lines[3].problem.clone().unwrap();
    assert!(problem.contains("is not an absolute path"), "{problem}");
}

#[test]
fn a_variable_bound_to_an_engine_only_secret_is_a_problem_of_its_line() {
    let profile = parse_profile("profile.toml", PROFILE).unwrap();
    let mut machine = machine();
    machine.engine_only = BTreeSet::from(["API_TOKEN".to_string()]);
    let plan = build(&profile, &files(), None, &machine);
    let problem = plan.lines[3].problem.clone().unwrap();
    assert!(
        problem.contains("engine-only secret API_TOKEN"),
        "{problem}"
    );
    // A registry that names other secrets, or none, refuses nothing.
    for engine_only in [BTreeSet::from(["OTHER".to_string()]), BTreeSet::new()] {
        machine.engine_only = engine_only;
        let plan = build(&profile, &files(), None, &machine);
        assert!(plan.lines[3].problem.is_none());
    }
}

#[test]
fn an_action_id_that_is_not_a_file_name_is_a_problem_of_its_line() {
    let text = PROFILE.replace("id = \"link\"", "id = \"../link\"");
    let profile = parse_profile("profile.toml", &text).unwrap();
    let plan = build(&profile, &files(), None, &machine());
    assert_eq!(
        plan.lines[1].problem.as_deref(),
        Some("install id `../link` is not [a-z0-9-]+")
    );
    assert!(plan.lines[0].problem.is_none());
}

#[test]
fn settling_a_started_entry_counts_an_empty_pending_directory_as_created() {
    let mut manifest = Manifest::default();
    let mut entry = Entry::new("dirs", ActionKind::MakeDirectory, EntryState::Started, "t0");
    entry.created = vec!["/a".to_string()];
    entry.pending = vec!["/a/b".to_string()];
    manifest.put(entry);
    let mut env = Entry::new("env", ActionKind::SetVariable, EntryState::Started, "t0");
    env.env = Some(EnvRecord {
        scope: "all".to_string(),
        path: "/e/all.env".to_string(),
        names: vec!["FLAG".to_string()],
    });
    manifest.put(env);
    let look = |path: &str| match path {
        "/a/b" => PathState::Directory { empty: true },
        _ => PathState::Missing,
    };
    let names = |_: &str| Some(BTreeSet::from(["FLAG".to_string()]));
    assert!(settle(&mut manifest, &look, &names, "t1"));
    let dirs = &manifest.entries[0];
    assert_eq!(dirs.state, EntryState::Failed);
    assert_eq!(dirs.message.as_deref(), Some(INTERRUPTED));
    assert_eq!(dirs.created, ["/a", "/a/b"]);
    assert!(dirs.pending.is_empty());
    assert_eq!(manifest.entries[1].state, EntryState::Done);
    assert!(!settle(&mut manifest, &look, &names, "t2"));
}

#[test]
fn settling_an_interrupted_link_keeps_a_record_that_holds_an_original() {
    let mut manifest = Manifest::default();
    let mut kept = Entry::new("kept", ActionKind::MakeLink, EntryState::Started, "t0");
    kept.link = Some(LinkRecord {
        path: "/home/u/x".to_string(),
        target: "/t".to_string(),
        original: Some("/state/originals/kept/x".to_string()),
    });
    manifest.put(kept);
    let mut plain = Entry::new("plain", ActionKind::MakeLink, EntryState::Started, "t0");
    plain.link = Some(LinkRecord {
        path: "/home/u/y".to_string(),
        target: "/t".to_string(),
        original: None,
    });
    manifest.put(plain);
    let look = |_: &str| PathState::Missing;
    let names = |_: &str| None;
    assert!(settle(&mut manifest, &look, &names, "t1"));
    let kept = &manifest.entries[0];
    assert_eq!(kept.state, EntryState::Failed);
    assert_eq!(
        kept.link.as_ref().and_then(|link| link.original.as_deref()),
        Some("/state/originals/kept/x")
    );
    assert_eq!(manifest.entries[1].link, None);
}

#[test]
fn installed_requirements_name_the_action_and_the_variable() {
    let mut manifest = Manifest::default();
    let mut entry = Entry::new("dirs", ActionKind::MakeDirectory, EntryState::Done, "t");
    entry.created = vec!["/a".to_string()];
    manifest.put(entry);
    manifest.put(Entry::new(
        "adopted",
        ActionKind::MakeDirectory,
        EntryState::Adopted,
        "t",
    ));
    let mut env = Entry::new("env", ActionKind::SetVariable, EntryState::Done, "t");
    env.env = Some(EnvRecord {
        scope: "timer:nightly".to_string(),
        path: "/e/timer:nightly.env".to_string(),
        names: vec!["FLAG".to_string()],
    });
    manifest.put(env);
    let requirements = installed(&manifest);
    let ids: Vec<&str> = requirements.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(ids, ["manifest:dirs", "variable:timer:nightly:FLAG"]);
    assert_eq!(
        requirements[0].kind,
        Kind::Manifest {
            action_id: "dirs".to_string(),
            recorded: vec![Recorded::Directory {
                path: "/a".to_string()
            }],
        }
    );
}

#[test]
fn the_manifest_reads_back_what_it_wrote() {
    let mut manifest = Manifest {
        schema: 1,
        project_id: "p".to_string(),
        project_name: "P".to_string(),
        profile: "desk".to_string(),
        commit: "c".to_string(),
        installed_at: "2030-01-01T00:00:00Z".to_string(),
        ..Manifest::default()
    };
    let mut entry = Entry::new("dirs", ActionKind::MakeDirectory, EntryState::Failed, "t");
    entry.message = Some("no".to_string());
    entry.created = vec!["/a".to_string()];
    manifest.put(entry);
    manifest.put(Entry::new(
        "adopted",
        ActionKind::MakeLink,
        EntryState::Adopted,
        "t",
    ));
    let text = manifest.to_toml().unwrap();
    assert_eq!(Manifest::parse(&text).unwrap(), manifest);
    assert!(text.contains("created = []"), "{text}");
}
