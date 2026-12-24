use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::FutureExt as _;
use gpui::TestAppContext;
use serde_json::{Value, json};
use settings::SettingsContent;
use settings_content::ShellEnvironmentSettingsContent;

use crate::{
    EnvChange, EnvMap, EnvStatus, PER_SHELL, ShellEnvSettings, ShellEnvState, ShellEnvironment,
    StartEnv, diff, merge,
};

fn env(vars: &[(&str, &str)]) -> EnvMap {
    vars.iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn paths(folders: &[&str]) -> Vec<PathBuf> {
    folders.iter().map(PathBuf::from).collect()
}

fn path_of(merged: &EnvMap) -> &str {
    merged.get("PATH").expect("PATH is set")
}

fn all_exist(_: &Path) -> bool {
    true
}

fn content(value: Value) -> ShellEnvironmentSettingsContent {
    serde_json::from_value(value).unwrap()
}

fn state(generation: u64, status: EnvStatus) -> ShellEnvState {
    ShellEnvState {
        generation,
        status,
        shell: None,
        path: Vec::new(),
        vars: Arc::new(EnvMap::default()),
    }
}

#[test]
fn settings_parse_defaults_and_tilde() {
    let home = Path::new("/home/test");

    let defaults: SettingsContent =
        settings::parse_json_with_comments(&settings::default_settings()).unwrap();
    let parsed = ShellEnvSettings::from_content(defaults.shell_environment.as_ref().unwrap(), home);
    assert_eq!(
        parsed,
        ShellEnvSettings {
            inherit: true,
            extra_paths: Vec::new(),
        }
    );

    let parsed = ShellEnvSettings::from_content(
        &content(json!({
            "inherit": false,
            "extra_paths": ["~/bin", "", "  ", "~", "/opt/tools", "~other"],
        })),
        home,
    );
    assert!(!parsed.inherit);
    assert_eq!(
        parsed.extra_paths,
        paths(&["/home/test/bin", "/home/test", "/opt/tools", "~other"])
    );
}

#[test]
fn schema_extra_paths_item_is_folder() {
    let schema =
        serde_json::to_value(schemars::schema_for!(ShellEnvironmentSettingsContent)).unwrap();
    let extra_paths = &schema["properties"]["extra_paths"];
    assert_eq!(extra_paths["items"]["x-kind"], "folder");
    assert!(extra_paths.get("x-kind").is_none());
    assert!(schema["properties"]["inherit"].get("x-kind").is_none());
}

#[test]
fn merge_drops_per_shell_variables() {
    let start = StartEnv::from_map(env(&[
        ("PATH", "/usr/bin"),
        ("PWD", "/start"),
        ("SHLVL", "1"),
    ]));
    let captured = env(&[
        ("PATH", "/bin"),
        ("PWD", "/home/u"),
        ("SHLVL", "2"),
        ("_", "/usr/bin/env"),
        ("OLDPWD", "/old"),
        ("EDITOR", "vim"),
    ]);
    let merged = merge(&start, Some(&captured), &[], &all_exist);
    assert_eq!(merged.get("PWD").map(String::as_str), Some("/start"));
    assert_eq!(merged.get("SHLVL").map(String::as_str), Some("1"));
    assert_eq!(merged.get("EDITOR").map(String::as_str), Some("vim"));
    for key in PER_SHELL {
        assert_ne!(
            merged.get(key).map(String::as_str),
            captured.get(key).map(String::as_str)
        );
    }
    assert!(!merged.contains_key("_"));
    assert!(!merged.contains_key("OLDPWD"));
}

#[test]
fn merge_extras_first_in_order_missing_skipped() {
    let start = StartEnv::from_map(env(&[("PATH", "/usr/bin")]));
    let captured = env(&[("PATH", "/bin")]);
    let extra = paths(&["/a", "/missing", "/b"]);
    let merged = merge(&start, Some(&captured), &extra, &|folder| {
        folder != Path::new("/missing")
    });
    assert_eq!(path_of(&merged), "/a:/b:/bin:/usr/bin");
}

#[test]
fn merge_keeps_start_path_after_captured() {
    let start = StartEnv::from_map(env(&[("PATH", "/s1:/shared:/s2")]));
    let captured = env(&[("PATH", "/c1:/shared")]);
    let merged = merge(&start, Some(&captured), &[], &all_exist);
    assert_eq!(path_of(&merged), "/c1:/shared:/s1:/s2");
}

#[test]
fn merge_off_gives_start_plus_extras() {
    let start = StartEnv::from_map(env(&[("PATH", "/usr/bin:/bin"), ("FOO", "1")]));
    let merged = merge(&start, None, &paths(&["/x"]), &all_exist);
    assert_eq!(path_of(&merged), "/x:/usr/bin:/bin");
    assert_eq!(merged.get("FOO").map(String::as_str), Some("1"));
    assert_eq!(merged.len(), 2);

    let merged = merge(&start, None, &[], &all_exist);
    assert_eq!(merged, start.0);
}

#[test]
fn merge_removes_duplicates_keeping_first() {
    let start = StartEnv::from_map(env(&[("PATH", "/c:/d")]));
    let captured = env(&[("PATH", "/b:/c:/a")]);
    let extra = paths(&["/a", "/a", "/b"]);
    let merged = merge(&start, Some(&captured), &extra, &all_exist);
    assert_eq!(path_of(&merged), "/a:/b:/c:/d");
}

#[test]
fn diff_never_removes_start_variable() {
    let start = StartEnv::from_map(env(&[("A", "1"), ("PATH", "/p")]));
    let current = env(&[("A", "1"), ("B", "2"), ("C", "3"), ("PATH", "/p")]);
    let target = env(&[("B", "2"), ("D", "4"), ("PATH", "/q")]);
    assert_eq!(
        diff(&current, &target, &start),
        vec![
            EnvChange::Remove { key: "C".into() },
            EnvChange::Set {
                key: "D".into(),
                value: "4".into()
            },
            EnvChange::Set {
                key: "PATH".into(),
                value: "/q".into()
            },
        ]
    );
    assert_eq!(diff(&target, &target, &start), Vec::new());
}

#[gpui::test]
fn settled_resolves_when_the_wait_ends(cx: &mut TestAppContext) {
    let environment = cx.update(|cx| ShellEnvironment::for_test(state(1, EnvStatus::Waiting), cx));
    let settled = environment.read_with(cx, |environment, _| environment.settled());
    cx.run_until_parked();
    assert!(settled.clone().now_or_never().is_none());

    environment.update(cx, |environment, cx| {
        environment.set_state(state(1, EnvStatus::Ready), cx)
    });
    cx.run_until_parked();
    assert!(settled.now_or_never().is_some());
    environment.read_with(cx, |environment, _| {
        assert_eq!(environment.state().status, EnvStatus::Ready);
        assert!(environment.settled().now_or_never().is_some());
    });
    assert_eq!(
        cx.read(|cx| ShellEnvironment::global(cx)),
        Some(environment)
    );
}
