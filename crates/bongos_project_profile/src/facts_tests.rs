use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use bongos_project_profile_model::requirements::{Kind, Requirement};
use chrono::{DateTime, Utc};
use gpui::{BorrowAppContext as _, TestAppContext};

use super::{Machine, captured_logs, failed, files_holding, is_ok};
use crate::actions::{dump_path, write_dump};
use crate::facts::{ProfileDrive, ProfileFloor, dump_text};
use crate::lane_source_tests::{PROJECT, lane};
use crate::lane_values::GB;
use crate::profiles::ProfileEvent;
use crate::report::{from_toml, report_text, to_toml};
use crate::secrets::keychain_url;
use crate::store::{LAST_VERIFY_FILE, POINTER_FILE};
use crate::verify::{NOT_REVIEWED, Status, VerifyReport, VerifyScope, probe_timeout, select};
use crate::{ProjectProfileSettings, project_profile};

/// A time `seconds` after the epoch: reports carry it in place of the machine's clock.
fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::seconds(seconds)
}

fn set_clock(m: &Machine, seconds: i64) {
    m.harness.profiles.set_clock(Arc::new(move || at(seconds)));
}

fn ids(report: &VerifyReport) -> Vec<&str> {
    report
        .results
        .iter()
        .map(|result| result.id.as_str())
        .collect()
}

fn last_verify_file(m: &Machine) -> PathBuf {
    m.harness
        .profiles
        .store()
        .last_verify_path(PROJECT)
        .unwrap()
}

/// Drives with and without floor, label, role and hint; a location given twice at one path;
/// a plain location; build lanes on the fast drive with a floor of their own.
const FACTS: &str = r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"
label = "FAST"
role = "builds"
floor_gb = 10
hint = "plug in the fast drive"

[drives.bulk]
mount = "@/bulk"

[locations]
cache = { path = "@/fast/cache", drive = "fast" }
again = { path = "@/fast/cache", drive = "fast" }
plain = { path = "@/plain" }

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "fast"
dirs = { target = { path = "@/fast/lanes/{lane}/target" } }
floors_gb = { target = 20 }
"#;

/// The environment facts list every drive with its floor and hint, every floored place with
/// where its floor comes from, and each sampling place once by its expanded path.
#[gpui::test]
async fn the_environment_facts_list_drives_floors_and_sampling_places_once(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    let profiles = m.harness.profiles.clone();
    assert!(profiles.expected_drives(PROJECT).is_empty());
    m.activate(FACTS);
    // Master is read by the first verify; the facts answer from what is read.
    m.verify(VerifyScope::Fast, cx);
    let at = |relative: &str| m.path(relative);

    assert_eq!(
        profiles.expected_drives(PROJECT),
        [
            ProfileDrive {
                name: "bulk".to_string(),
                mount: at("bulk"),
                label: None,
                role: String::new(),
                floor_bytes: None,
                hint: None,
            },
            ProfileDrive {
                name: "fast".to_string(),
                mount: at("fast"),
                label: Some("FAST".to_string()),
                role: "builds".to_string(),
                floor_bytes: Some(10 * GB),
                hint: Some("plug in the fast drive".to_string()),
            },
        ]
    );

    let floors = profiles.location_floors(PROJECT);
    let expected_floors = [
        ProfileFloor {
            name: "fast".to_string(),
            path: at("fast"),
            floor_bytes: 10 * GB,
            from: "project profile Desk: drive fast".to_string(),
        },
        ProfileFloor {
            name: "build-1:target".to_string(),
            path: at("fast/lanes/build-1/target"),
            floor_bytes: 20 * GB,
            from: "project profile Desk: lane build-1 target".to_string(),
        },
        ProfileFloor {
            name: "build-2:target".to_string(),
            path: at("fast/lanes/build-2/target"),
            floor_bytes: 20 * GB,
            from: "project profile Desk: lane build-2 target".to_string(),
        },
    ];
    for floor in &expected_floors {
        assert!(floors.contains(floor), "{floor:?} in {floors:#?}");
    }
    assert!(
        floors.iter().all(|floor| floor.floor_bytes > 0),
        "{floors:#?}"
    );

    let samples = profiles.sample_locations(PROJECT);
    let paths: Vec<&PathBuf> = samples.iter().map(|(_, path)| path).collect();
    let unique: std::collections::BTreeSet<&PathBuf> = paths.iter().copied().collect();
    assert_eq!(unique.len(), paths.len(), "each path once: {samples:#?}");
    // Every drive mount first, then the places on a drive or with a floor.
    assert_eq!(
        samples[..2],
        [
            ("bulk".to_string(), at("bulk")),
            ("fast".to_string(), at("fast")),
        ]
    );
    for path in [
        at("fast/cache"),
        at("fast/lanes/build-1/target"),
        at("fast/lanes/build-2/target"),
    ] {
        assert!(paths.contains(&&path), "{path:?} in {samples:#?}");
    }
    // The location given twice at one path is sampled once; one with no drive nor floor is not.
    assert_eq!(
        samples
            .iter()
            .filter(|(_, path)| *path == at("fast/cache"))
            .count(),
        1
    );
    assert!(!paths.contains(&&at("plain")), "{samples:#?}");
    for floor in &floors {
        assert!(paths.contains(&&floor.path), "{floor:?} sampled");
    }

    // Reading the facts touched nothing on the machine.
    assert!(!at("fast").exists());
    assert!(!at("bulk").exists());
}

/// With no active profile, or with the feature off, the lists are empty, verify passes and
/// stores nothing, and there is no last verify.
#[gpui::test]
async fn with_no_active_profile_the_facts_are_empty_and_nothing_is_stored(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let profiles = m.harness.profiles.clone();
    let report = m.verify(VerifyScope::Deep, cx);
    assert!(report.passed());
    assert!(profiles.expected_drives(PROJECT).is_empty());
    assert!(profiles.location_floors(PROJECT).is_empty());
    assert!(profiles.sample_locations(PROJECT).is_empty());
    assert_eq!(profiles.last_verify(PROJECT), None);
    assert!(!last_verify_file(&m).exists());

    // Active and verified once: the facts and the last verify answer; with the feature off,
    // none does.
    m.activate(FACTS);
    m.verify(VerifyScope::Fast, cx);
    assert!(!profiles.expected_drives(PROJECT).is_empty());
    assert!(profiles.last_verify(PROJECT).is_some());
    profiles.set_enabled(false);
    assert!(profiles.expected_drives(PROJECT).is_empty());
    assert!(profiles.location_floors(PROJECT).is_empty());
    assert!(profiles.sample_locations(PROJECT).is_empty());
    assert_eq!(profiles.last_verify(PROJECT), None);
}

/// A finished verify is stored whole in `last-verify.toml` (time, scope, results), read back
/// as the same report, and announced; the next verify replaces it whole.
#[gpui::test]
async fn each_verify_replaces_the_stored_report_whole_and_is_announced(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let profiles = m.harness.profiles.clone();
    m.activate(FACTS);
    let mut events = profiles.events();

    set_clock(&m, 3_600);
    let fast = m.verify(VerifyScope::Fast, cx);
    assert_eq!(fast.at, Some(at(3_600)));
    assert_eq!(profiles.last_verify(PROJECT), Some(fast.clone()));
    assert_eq!(
        events.try_recv().unwrap(),
        ProfileEvent::VerifyFinished {
            project: PROJECT.to_string(),
            report: fast,
        }
    );
    let text = std::fs::read_to_string(last_verify_file(&m)).unwrap();
    assert!(text.contains("at = \"1970-01-01T01:00:00Z\""), "{text}");
    assert!(text.contains("scope = \"fast\""), "{text}");
    assert!(text.contains("id = \"drive:fast\""), "{text}");

    // The next verify replaces it; only the report and the pointer are in the folder, no
    // half-written file.
    set_clock(&m, 7_200);
    let deep = m.verify(VerifyScope::Deep, cx);
    assert_eq!(profiles.last_verify(PROJECT), Some(deep.clone()));
    assert_eq!(deep.scope, VerifyScope::Deep);
    let mut names: Vec<String> = std::fs::read_dir(last_verify_file(&m).parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [LAST_VERIFY_FILE, POINTER_FILE]);

    // Two verifies at once: each writes a whole report, and the stored one is one of them.
    let first = cx.update(|cx| m.harness.source.verify(PROJECT, VerifyScope::Fast, cx));
    let second = cx.update(|cx| m.harness.source.verify(PROJECT, VerifyScope::Deep, cx));
    cx.run_until_parked();
    let first = futures::executor::block_on(first);
    let second = futures::executor::block_on(second);
    let stored = profiles.last_verify(PROJECT).expect("a whole report");
    assert!(stored == first || stored == second, "{stored:#?}");
    let announced: Vec<ProfileEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
    assert_eq!(announced.len(), 3);

    // A lane's scope reads back as the lane's.
    let lane_report = m.verify(VerifyScope::Lane(lane("build", 2)), cx);
    assert_eq!(profiles.last_verify(PROJECT), Some(lane_report));
}

/// The report reads back from its stored text exactly, every status and hint included.
#[test]
fn the_stored_report_reads_back_the_same() {
    let report = VerifyReport {
        scope: VerifyScope::Lane(lane("build", 3)),
        profile: Some("desk".to_string()),
        results: vec![
            crate::verify::RequirementResult {
                id: "drive:fast".to_string(),
                advisory: false,
                status: Status::Ok {
                    note: Some("mounted at /mnt/fast".to_string()),
                },
            },
            crate::verify::RequirementResult {
                id: "tool:git".to_string(),
                advisory: false,
                status: Status::Ok { note: None },
            },
            crate::verify::RequirementResult {
                id: "secret:TOKEN".to_string(),
                advisory: true,
                status: Status::Failed {
                    message: "secret 'TOKEN' does not resolve (looked in: environment)".to_string(),
                    hint: Some("set it".to_string()),
                },
            },
            crate::verify::RequirementResult {
                id: "free:fast".to_string(),
                advisory: false,
                status: Status::Skipped {
                    because: "drive:fast".to_string(),
                },
            },
        ],
        note: None,
        at: Some(at(86_400)),
    };
    let text = to_toml(&report).unwrap();
    assert_eq!(from_toml(&text).unwrap(), report);
    assert!(from_toml("schema = 2\nscope = \"fast\"\n").is_err());

    let shown = report_text("p1", &report);
    assert!(shown.starts_with(
        "project profile verify of lane build-3 of p1: profile desk\nat 1970-01-02T00:00:00Z\n\
         passed: 2 ok, 1 failed, 1 skipped\n"
    ));
    assert!(shown.contains("hint: set it"), "{shown}");
}

/// Deep requirements are selected only by a deep verify, and a deep probe runs under
/// `project_profile.deep_probe_timeout_seconds`.
#[gpui::test]
async fn deep_requirements_run_only_in_a_deep_verify(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(
        r#"schema = 1
name = "Desk"

[lanes.build]
count = 1
[[lanes.build.lane]]
match = "build-{lane_index}"
dirs = { target = { path = "@/lanes/{lane}/target" } }

[[requirement]]
probe = "scripts/quick.sh"

[[requirement]]
probe = "scripts/long.sh"
deep = true

[[requirement]]
probe = "scripts/timed.sh"
deep = true
timeout_seconds = 7
"#,
    );
    let fast = m.verify(VerifyScope::Fast, cx);
    assert!(ids(&fast).contains(&"probe:1"), "{fast:#?}");
    assert!(!ids(&fast).contains(&"probe:2"), "{fast:#?}");
    assert!(!ids(&fast).contains(&"probe:3"), "{fast:#?}");
    let lane_report = m.verify(VerifyScope::Lane(lane("build", 1)), cx);
    assert!(
        !ids(&lane_report).iter().any(|id| id.starts_with("probe:")),
        "{lane_report:#?}"
    );
    let deep = m.verify(VerifyScope::Deep, cx);
    for id in ["probe:1", "probe:2", "probe:3"] {
        // No confirmed copy exists yet, so no probe runs: each is "not reviewed".
        assert_eq!(failed(&deep, id), NOT_REVIEWED, "{id}");
    }

    let probe = |deep: bool, timeout_seconds: Option<u32>| Requirement {
        id: "probe:1".to_string(),
        kind: Kind::Probe {
            script: "scripts/x.sh".to_string(),
            timeout_seconds,
        },
        depends_on: Vec::new(),
        advisory: false,
        deep,
        lanes: Vec::new(),
    };
    let all = vec![probe(false, None), probe(true, None)];
    assert_eq!(
        select(all.clone(), &VerifyScope::Fast),
        [probe(false, None)]
    );
    assert_eq!(select(all.clone(), &VerifyScope::Deep), all);
    let settings = ProjectProfileSettings {
        enabled: true,
        confirm_unchanged: true,
        preflight_budget: Duration::from_millis(2_000),
        probe_timeout: Duration::from_secs(5),
        deep_probe_timeout: Duration::from_secs(300),
        command_timeout: Duration::from_secs(3_600),
        output_tail_bytes: 16 * 1024,
        secret_name_patterns: Vec::new(),
    };
    assert_eq!(
        probe_timeout(&probe(false, None), &settings),
        Some(Duration::from_secs(5))
    );
    assert_eq!(
        probe_timeout(&probe(true, None), &settings),
        Some(Duration::from_secs(300))
    );
    assert_eq!(
        probe_timeout(&probe(true, Some(7)), &settings),
        Some(Duration::from_secs(7))
    );
}

/// On Linux a secret that a logged-out timer uses fails when it resolves only from the
/// session (the environment or the keychain); from a file it passes, and a timer that runs
/// only while logged in may use the session's.
#[gpui::test]
async fn a_logged_out_timer_secret_must_not_resolve_only_from_the_session(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;

    let m = Machine::new(cx);
    for name in ["ENV_TOKEN", "DAY_TOKEN", "BOTH_TOKEN"] {
        m.facts
            .env
            .lock()
            .unwrap()
            .insert(name.to_string(), "in-the-session".to_string());
    }
    m.keychain.entries.lock().unwrap().insert(
        keychain_url(PROJECT, "KC_TOKEN"),
        b"in-the-keychain".to_vec(),
    );
    std::fs::write(m.path("token"), "from-a-file\n").unwrap();
    std::fs::set_permissions(m.path("token"), std::fs::Permissions::from_mode(0o600)).unwrap();
    m.activate(
        r#"schema = 1
name = "Desk"

[timers.nightly]
at = ["04:30"]
logged_out = true

[timers.daily]
at = ["09:00"]

[[variable]]
scope = "timer:nightly"
name = "A"
secret = "ENV_TOKEN"

[[variable]]
scope = "timer:nightly"
name = "B"
secret = "KC_TOKEN"

[[variable]]
scope = "timer:nightly"
name = "C"
secret = "FILE_TOKEN"

[[variable]]
scope = "timer:daily"
name = "D"
secret = "DAY_TOKEN"

[[variable]]
scope = "timer:nightly"
name = "E"
secret = "BOTH_TOKEN"

[secrets.ENV_TOKEN]
from = ["env"]
required = true

[secrets.KC_TOKEN]
from = ["keychain"]
required = true

[secrets.FILE_TOKEN]
from = ["env", "file:@/token"]
required = true

[secrets.DAY_TOKEN]
from = ["env"]
required = true

[secrets.BOTH_TOKEN]
from = ["env", "keychain"]
required = true
"#,
    );
    let report = m.verify(VerifyScope::Fast, cx);
    for name in ["ENV_TOKEN", "KC_TOKEN", "BOTH_TOKEN"] {
        assert_eq!(
            failed(&report, &format!("secret:{name}")),
            format!(
                "secret '{name}' resolves only from your session; the timer cannot see it \
                 while you are logged out"
            )
        );
    }
    assert_eq!(
        report.result("secret:FILE_TOKEN"),
        Some(&Status::Ok {
            note: Some(format!("resolves from the file {}", m.text("token"))),
        })
    );
    assert!(is_ok(&report, "secret:DAY_TOKEN"), "{report:#?}");
    assert!(!report.passed());
}

/// A planted secret value is in no report, buffer text, log line, `last-verify.toml` or
/// dump, though the secret resolves.
#[gpui::test]
async fn a_planted_secret_is_in_no_report_log_stored_report_or_dump(cx: &mut TestAppContext) {
    const PLANTED: &str = "planted-9d41c3-value";
    let logs = captured_logs();
    let m = Machine::new(cx);
    m.facts
        .env
        .lock()
        .unwrap()
        .insert("API_TOKEN".to_string(), PLANTED.to_string());
    std::fs::write(m.path("token"), PLANTED).unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(m.path("token"), std::fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut profile = FACTS.to_string();
    profile.push_str(
        r#"
[timers.nightly]
at = ["04:30"]
logged_out = true

[[variable]]
scope = "all"
name = "API_TOKEN"
secret = "API_TOKEN"

[[variable]]
scope = "timer:nightly"
name = "FILE_TOKEN"
secret = "FILE_TOKEN"

[secrets.API_TOKEN]
from = ["env"]
required = true

[secrets.FILE_TOKEN]
from = ["file:@/token"]
required = true
"#,
    );
    m.activate(&profile);
    let profiles = m.harness.profiles.clone();

    let fast = m.verify(VerifyScope::Fast, cx);
    let deep = m.verify(VerifyScope::Deep, cx);
    for report in [&fast, &deep] {
        assert!(is_ok(report, "secret:API_TOKEN"), "{report:#?}");
        assert!(is_ok(report, "secret:FILE_TOKEN"), "{report:#?}");
        assert!(!format!("{report:?}").contains(PLANTED));
        assert!(!report_text(PROJECT, report).contains(PLANTED));
    }
    let stored = std::fs::read_to_string(last_verify_file(&m)).unwrap();
    assert!(stored.contains("secret:API_TOKEN"), "{stored}");
    assert!(!stored.contains(PLANTED));

    let dump = dump_text(&profiles, PROJECT, &["API_TOKEN".to_string()]);
    assert!(dump.contains("active: desk (Desk)"), "{dump}");
    assert!(dump.contains("fast at "), "{dump}");
    assert!(dump.contains("secret:API_TOKEN"), "{dump}");
    assert!(!dump.contains(PLANTED));
    let logs_dir = tempfile::tempdir().unwrap();
    let dump_file = dump_path(logs_dir.path());
    write_dump(&dump_file, &dump).unwrap();
    assert_eq!(std::fs::read_to_string(&dump_file).unwrap(), dump);

    let lines = logs.0.lock().unwrap().clone();
    assert!(
        lines.iter().any(|line| line.contains("deep verify of p1")),
        "{lines:#?}"
    );
    assert!(
        !lines.iter().any(|line| line.contains(PLANTED)),
        "{lines:#?}"
    );
    // Only the file the secret was planted in holds it.
    for root in [m.harness._home.path(), logs_dir.path()] {
        assert_eq!(
            files_holding(root, PLANTED.as_bytes()),
            Vec::<PathBuf>::new()
        );
    }
    assert_eq!(
        files_holding(&m.root, PLANTED.as_bytes()),
        [m.path("token")]
    );
}

/// The actions are in the palette only while `project_profile.enabled` is true, which it is by
/// default.
#[gpui::test]
fn the_actions_are_hidden_from_the_palette_only_while_the_feature_is_off(cx: &mut TestAppContext) {
    use command_palette_hooks::CommandPaletteFilter;
    use settings::{Settings as _, SettingsStore};

    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        ProjectProfileSettings::register(cx);
        crate::init_palette(cx);
    });
    let hidden = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).expect("the palette filter");
            [
                filter.is_hidden(&project_profile::Verify),
                filter.is_hidden(&project_profile::DeepVerify),
                filter.is_hidden(&project_profile::Dump),
            ]
        })
    };
    assert_eq!(hidden(cx), [false; 3], "on by default");
    let set_enabled = |enabled: bool, cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.project_profile.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
    };
    set_enabled(false, cx);
    assert_eq!(hidden(cx), [true; 3]);
    set_enabled(true, cx);
    assert_eq!(hidden(cx), [false; 3]);
}
