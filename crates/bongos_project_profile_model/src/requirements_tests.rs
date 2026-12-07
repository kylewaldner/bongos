use std::collections::BTreeMap;

use bongos_lanes_model::LaneId;

use crate::parse_profile;
use crate::requirements::{Applied, Kind, SecretSource, graph, live_secret_names};
use crate::tokens::TokenScope;

const PROFILE: &str = r#"schema = 1
name = "Desk"

[drives.bulk]
mount = "{home}/bulk"
role = "builds"
label = "BULK"
floor_gb = 25

[locations]
repository = { path = "{home}/src/project" }
"repo.app" = { path = "{home}/src/app" }
ws = { path = "{home}/ws", max_bytes = 80 }
worktrees = { path = "{drive.bulk}/trees/{repo}", drive = "bulk" }
separate = [["ws", "worktrees"]]

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "bulk"
dirs = { target = { path = "{drive.bulk}/lanes/{lane}/target" } }
floors_gb = { target = 30 }

[timers.nightly]
at = ["04:30"]
logged_out = true

[[variable]]
scope = "lane:build-2"
name = "TOKEN"
secret = "TOKEN"

[[variable]]
scope = "timer:nightly"
name = "NIGHT"
secret = "NIGHT"

[secrets.TOKEN]
from = ["env", "file:{home}/token"]
required = true

[tools.git]
version = ["git", "--version"]

[[requirement]]
probe = "scripts/deep.sh"
deep = true
advisory = true
"#;

fn scope() -> TokenScope {
    TokenScope {
        home: "/home/u".to_string(),
        project: "abc".to_string(),
        profile: "desk".to_string(),
        host: "desk-1".to_string(),
        drives: [("bulk".to_string(), "/home/u/bulk".to_string())].into(),
        ..TokenScope::default()
    }
}

fn applied() -> Applied {
    let lane = |index: u32| {
        (
            LaneId::new("build", index),
            BTreeMap::from([(
                "target".to_string(),
                format!("/home/u/bulk/lanes/build-{index}/target"),
            )]),
        )
    };
    Applied {
        lanes: [lane(1), lane(2)].into(),
    }
}

#[test]
fn the_graph_names_every_requirement_with_its_dependencies() {
    let profile = parse_profile("profile.toml", PROFILE).unwrap();
    let requirements = graph(&profile, &applied(), &scope());
    let by_id = |id: &str| {
        requirements
            .iter()
            .find(|requirement| requirement.id == id)
            .unwrap_or_else(|| panic!("no {id}"))
    };
    let ids: Vec<&str> = requirements.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "machine",
            "drive:bulk",
            "drive-label:bulk",
            "free:bulk",
            "repo:app",
            "repository",
            "on-drive:worktrees",
            "length:ws",
            "exists:ws",
            "writable:ws",
            "on-drive:build-1:target",
            "exists:build-1:target",
            "writable:build-1:target",
            "free:build-1:target",
            "on-drive:build-2:target",
            "exists:build-2:target",
            "writable:build-2:target",
            "free:build-2:target",
            "separate:1",
            "tool:git",
            "tool-version:git",
            "secret:NIGHT",
            "secret:TOKEN",
            "probe:1",
        ]
    );
    let build = |index| LaneId::new("build", index);
    assert_eq!(by_id("drive:bulk").lanes, [build(1), build(2)]);
    assert_eq!(by_id("free:bulk").depends_on, ["drive:bulk"]);
    assert_eq!(by_id("exists:build-2:target").depends_on, ["drive:bulk"]);
    assert_eq!(
        by_id("writable:build-2:target").depends_on,
        ["exists:build-2:target"]
    );
    assert_eq!(
        by_id("free:build-2:target").kind,
        Kind::FreeLocation {
            location: "build-2:target".to_string(),
            path: "/home/u/bulk/lanes/build-2/target".to_string(),
            floor_bytes: 30_000_000_000,
        }
    );
    assert_eq!(by_id("tool-version:git").depends_on, ["tool:git"]);
    // A template is checked on its drive by the folder before its first token.
    assert_eq!(
        by_id("on-drive:worktrees").kind,
        Kind::OnDrive {
            location: "worktrees".to_string(),
            path: "/home/u/bulk/trees".to_string(),
            drive: "bulk".to_string(),
            mount: "/home/u/bulk".to_string(),
        }
    );
    let token = by_id("secret:TOKEN");
    assert!(!token.advisory);
    assert_eq!(token.lanes, [build(2)]);
    assert_eq!(
        token.kind,
        Kind::Secret {
            name: "TOKEN".to_string(),
            sources: vec![
                SecretSource::Env,
                SecretSource::File("/home/u/token".to_string())
            ],
            logged_out: false,
        }
    );
    let night = by_id("secret:NIGHT");
    assert!(night.advisory);
    assert!(matches!(
        night.kind,
        Kind::Secret {
            logged_out: true,
            ..
        }
    ));
    let probe = by_id("probe:1");
    assert!(probe.deep && probe.advisory);
    assert_eq!(
        live_secret_names(&profile).into_iter().collect::<Vec<_>>(),
        ["TOKEN"]
    );
}
