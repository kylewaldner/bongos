use std::collections::BTreeMap;
use std::path::Path;

use bongos_lanes::put_lane;
use bongos_lanes_model::{LaneId, LaneRecord, LaneState};
use bongos_project_profile_model::manifest::{MANIFEST_SCHEMA, Manifest};
use gpui::TestAppContext;

use super::*;
use crate::lane_source_tests::{Harness, PROJECT};

/// Every file under `root` with what it holds.
fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let key = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                out.insert(key, std::fs::read(&path).unwrap());
            }
        }
    }
    out
}

struct Setup {
    harness: Harness,
    state: Arc<StateWriter>,
    _dir: tempfile::TempDir,
}

impl Setup {
    fn new(cx: &mut TestAppContext) -> Self {
        let harness = Harness::new(cx);
        let dir = tempfile::tempdir().unwrap();
        let state = crate::install_tests::writer(dir.path());
        *harness.repos.writer.lock().unwrap() = Some(state.clone());
        Self {
            harness,
            state,
            _dir: dir,
        }
    }

    fn store(&self) -> &Store {
        self.harness.profiles.store()
    }

    fn switch(&self, slug: &str, cx: &mut TestAppContext) -> Result<String, String> {
        let task = cx.update(|cx| switch_in(&self.harness.source, PROJECT, slug.to_string(), cx));
        cx.run_until_parked();
        futures::FutureExt::now_or_never(task).expect("the switch finished once parked")
    }

    fn active(&self) -> Option<String> {
        self.store()
            .read_pointer(PROJECT)
            .unwrap()
            .map(|pointer| pointer.active)
    }

    fn exported_active(&self) -> Option<String> {
        self.state
            .read(|read| read.kv(KV_NAMESPACE).get(ACTIVE_KEY))
            .unwrap()
            .and_then(|value| value.as_str().map(str::to_string))
    }

    fn lanes(&self, states: &[LaneState]) {
        self.state
            .transact(|tx| {
                for (index, state) in states.iter().enumerate() {
                    let lane = LaneId::parse(&format!("build-{}", index + 1)).unwrap();
                    put_lane(tx, &LaneRecord::new(&lane, *state))?;
                }
                Ok(())
            })
            .unwrap();
    }
}

#[gpui::test]
fn switch_to_a_slug_with_no_manifest_sets_only_the_pointer_and_says_not_installed_here(
    cx: &mut TestAppContext,
) {
    let setup = Setup::new(cx);
    assert_eq!(
        setup.switch("lab", cx),
        Ok(format!("Project profile lab is active; {NOT_INSTALLED}"))
    );
    assert_eq!(setup.active().as_deref(), Some("lab"));
    assert_eq!(setup.exported_active().as_deref(), Some("lab"));
    // Nothing but the pointer is written: nothing is installed.
    let files: Vec<String> = tree(setup.store().root()).into_keys().collect();
    assert_eq!(files, [format!("{PROJECT}/pointer.toml")]);
}

#[gpui::test]
fn switch_to_an_installed_slug_changes_only_the_pointer(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.harness.point_at("desk");
    let manifest = Manifest {
        schema: MANIFEST_SCHEMA,
        project_id: PROJECT.to_string(),
        profile: "lab".to_string(),
        ..Manifest::default()
    };
    setup
        .store()
        .write_manifest(PROJECT, "lab", &manifest)
        .unwrap();
    let mut before = tree(setup.store().root());
    assert_eq!(
        setup.switch("lab", cx),
        Ok("Project profile lab is active".to_string())
    );
    let mut after = tree(setup.store().root());
    let pointer = format!("{PROJECT}/pointer.toml");
    assert_ne!(before.remove(&pointer), after.remove(&pointer));
    assert_eq!(before, after, "only the pointer changed");
    assert_eq!(setup.active().as_deref(), Some("lab"));
}

#[gpui::test]
fn switch_is_refused_while_a_lane_of_the_project_runs(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    setup.harness.point_at("desk");
    setup.lanes(&[LaneState::Running, LaneState::Waiting, LaneState::Running]);
    assert_eq!(
        setup.switch("lab", cx),
        Err("3 lanes are running; stop them first (lanes: stop)".to_string())
    );
    assert_eq!(setup.active().as_deref(), Some("desk"));
    assert_eq!(setup.exported_active(), None);

    setup.lanes(&[LaneState::Stopped, LaneState::Stopped, LaneState::Running]);
    assert_eq!(
        setup.switch("lab", cx),
        Err("1 lane is running; stop it first (lanes: stop)".to_string())
    );

    setup.lanes(&[LaneState::Stopped, LaneState::Stopped, LaneState::Stopped]);
    assert!(setup.switch("lab", cx).is_ok());
    assert_eq!(setup.active().as_deref(), Some("lab"));
}

#[gpui::test]
fn switch_refuses_a_name_that_is_not_a_slug(cx: &mut TestAppContext) {
    let setup = Setup::new(cx);
    for name in ["../desk", "desk/../../x", "", "Desk"] {
        assert!(setup.switch(name, cx).is_err(), "{name:?}");
    }
    assert!(tree(setup.store().root()).is_empty());
}
