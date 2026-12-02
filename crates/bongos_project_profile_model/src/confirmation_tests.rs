use std::collections::BTreeSet;

use crate::confirmation::{
    Comparison, Confirmed, Files, Record, compare, hook_for, is_script, normalize, scripts,
    sha256_hex,
};
use crate::parse_profile;

const PROFILE: &str = r#"schema = 1
name = "Desk"

[hooks]
before_job = "scripts/before.sh"

[hooks.kinds.build]
after_job = "./scripts/after-build.sh"

[[requirement]]
probe = "scripts/probe.sh"

[[install]]
id = "setup"
run_command = { script = "scripts/setup.sh", skip_if = "scripts/done.sh", undo = "scripts/undo.sh" }

[[install]]
id = "config"
write_file = { template = "templates/tool.conf", path = "{home}/tool.conf" }
"#;

fn folder() -> Files {
    [
        ("profile.toml", PROFILE),
        ("scripts/before.sh", "#!/bin/sh\necho before\n"),
        ("scripts/after-build.sh", "#!/bin/sh\necho after\n"),
        ("scripts/probe.sh", "#!/bin/sh\necho ok\n"),
        ("scripts/setup.sh", "#!/bin/sh\necho setup\n"),
        ("scripts/done.sh", "#!/bin/sh\nexit 1\n"),
        ("scripts/undo.sh", "#!/bin/sh\necho undo\n"),
        ("templates/tool.conf", "jobs = 4\n"),
        ("schedulers/cron/adapter.toml", "name = \"cron\"\n"),
        ("README.md", "notes\n"),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_string(), text.as_bytes().to_vec()))
    .collect()
}

fn confirmed(files: &Files) -> Confirmed {
    Confirmed {
        record: Record::new("c1", "2030-01-02T03:04:05Z", "someone", files),
        files: files.clone(),
    }
}

fn differs(comparison: Comparison) -> (Vec<String>, Vec<String>) {
    match comparison {
        Comparison::Differs {
            changed,
            scripts_changed,
        } => (changed, scripts_changed),
        other => panic!("expected Differs, got {other:?}"),
    }
}

#[test]
fn compare_is_never_before_any_confirmation() {
    assert_eq!(compare(&folder(), None), Comparison::Never);
    assert_eq!(
        Comparison::Never.status().as_deref(),
        Some("not confirmed on this machine; nothing of it runs")
    );
}

#[test]
fn compare_is_same_for_the_confirmed_bytes() {
    let files = folder();
    assert_eq!(compare(&files, Some(&confirmed(&files))), Comparison::Same);
    assert_eq!(Comparison::Same.status(), None);
}

#[test]
fn compare_lists_changed_files_and_the_changed_scripts() {
    let at_confirmation = folder();
    let mut master = at_confirmation.clone();
    // Two scripts edited (a hook named under a kind with `./`, and an undo script), a template
    // edited, a scheduler file added, a plain file removed.
    master.insert(
        "scripts/after-build.sh".to_string(),
        b"#!/bin/sh\necho changed\n".to_vec(),
    );
    master.insert(
        "scripts/undo.sh".to_string(),
        b"#!/bin/sh\nrm -rf x\n".to_vec(),
    );
    master.insert("templates/tool.conf".to_string(), b"jobs = 8\n".to_vec());
    master.insert(
        "schedulers/cron/render.sh".to_string(),
        b"#!/bin/sh\n".to_vec(),
    );
    master.remove("README.md");

    let comparison = compare(&master, Some(&confirmed(&at_confirmation)));
    assert_eq!(
        comparison.status().as_deref(),
        Some("3 scripts changed since you confirmed them")
    );
    let (changed, scripts_changed) = differs(comparison);
    assert_eq!(
        changed,
        [
            "README.md",
            "schedulers/cron/render.sh",
            "scripts/after-build.sh",
            "scripts/undo.sh",
            "templates/tool.conf",
        ]
    );
    assert_eq!(
        scripts_changed,
        [
            "schedulers/cron/render.sh",
            "scripts/after-build.sh",
            "scripts/undo.sh",
        ]
    );
}

#[test]
fn compare_counts_profile_toml_and_a_script_only_the_new_profile_names() {
    let at_confirmation = folder();
    let mut master = at_confirmation.clone();
    // The new profile adds a probe whose file is new; both it and profile.toml are scripts.
    let text = format!("{PROFILE}\n[[requirement]]\nprobe = \"scripts/new-probe.sh\"\n");
    master.insert("profile.toml".to_string(), text.into_bytes());
    master.insert(
        "scripts/new-probe.sh".to_string(),
        b"#!/bin/sh\necho new\n".to_vec(),
    );
    let comparison = compare(&master, Some(&confirmed(&at_confirmation)));
    let (_, scripts_changed) = differs(comparison);
    assert_eq!(scripts_changed, ["profile.toml", "scripts/new-probe.sh"]);
}

#[test]
fn compare_reports_a_non_script_change_as_files() {
    let at_confirmation = folder();
    let mut master = at_confirmation.clone();
    master.insert("templates/tool.conf".to_string(), b"jobs = 8\n".to_vec());
    let comparison = compare(&master, Some(&confirmed(&at_confirmation)));
    assert_eq!(
        comparison.status().as_deref(),
        Some("1 file changed since you confirmed it")
    );
    let (changed, scripts_changed) = differs(comparison);
    assert_eq!(changed, ["templates/tool.conf"]);
    assert!(scripts_changed.is_empty());
}

/// A confirmed copy that does not match its own record (a crash between two writes, or an
/// edit by hand) differs even when master still holds the confirmed bytes.
#[test]
fn compare_reports_a_copy_that_does_not_match_its_record() {
    let master = folder();
    let mut copy = confirmed(&master);
    copy.files.insert(
        "scripts/probe.sh".to_string(),
        b"#!/bin/sh\ntouch /tmp/owned\n".to_vec(),
    );
    copy.files.remove("scripts/before.sh");
    assert!(!copy.intact("scripts/probe.sh"));
    assert!(copy.intact("scripts/setup.sh"));
    let (changed, scripts_changed) = differs(compare(&master, Some(&copy)));
    assert_eq!(changed, ["scripts/before.sh", "scripts/probe.sh"]);
    assert_eq!(scripts_changed, changed);

    // A tampered profile.toml leaves no trusted profile at all.
    let mut copy = confirmed(&master);
    copy.files.insert(
        "profile.toml".to_string(),
        PROFILE.replace("probe.sh", "other.sh").into_bytes(),
    );
    assert!(copy.profile().is_none());
    assert!(confirmed(&master).profile().is_some());
    let (_, scripts_changed) = differs(compare(&master, Some(&copy)));
    assert_eq!(scripts_changed, ["profile.toml"]);
}

#[test]
fn record_round_trips_and_holds_the_sha256_of_every_file() {
    let files = folder();
    let record = Record::new("c1", "2030-01-02T03:04:05Z", "someone", &files);
    assert_eq!(record.files.len(), files.len());
    for (path, bytes) in &files {
        assert_eq!(record.files[path], sha256_hex(bytes), "{path}");
    }
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    let text = record.to_toml().unwrap();
    assert_eq!(Record::parse(&text).unwrap(), record);
    let newer = text.replace("schema = 1", "schema = 2");
    assert!(Record::parse(&newer).unwrap_err().contains("schema 2"));
}

#[test]
fn scripts_are_every_file_the_profile_runs() {
    let profile = parse_profile("profile.toml", PROFILE).unwrap();
    let named = scripts(&profile);
    assert_eq!(
        named,
        [
            "scripts/after-build.sh",
            "scripts/before.sh",
            "scripts/done.sh",
            "scripts/probe.sh",
            "scripts/setup.sh",
            "scripts/undo.sh",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<BTreeSet<_>>()
    );
    assert!(is_script("profile.toml", &named));
    assert!(is_script("schedulers/x/y.sh", &named));
    assert!(!is_script("schedulers.txt", &named));
    assert!(!is_script("templates/tool.conf", &named));

    assert_eq!(
        hook_for(&profile, "build", "after_job"),
        Some("./scripts/after-build.sh")
    );
    assert_eq!(
        hook_for(&profile, "build", "before_job"),
        Some("scripts/before.sh")
    );
    assert_eq!(hook_for(&profile, "review", "after_job"), None);
}

#[test]
fn normalize_keeps_paths_inside_the_folder() {
    assert_eq!(
        normalize("./scripts//x.sh").as_deref(),
        Some("scripts/x.sh")
    );
    for outside in [
        "/etc/passwd",
        "../x",
        "a/../../x",
        "~/x",
        "C:/x",
        "a\\b",
        "",
        "./",
    ] {
        assert_eq!(normalize(outside), None, "{outside}");
    }
}
