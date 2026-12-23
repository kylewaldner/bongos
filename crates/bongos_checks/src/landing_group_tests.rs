//! Tests of choosing a group landing's checks: which `[[landing.checks]]` entries count, and that
//! a project with checks gets the engine's runner while one with none passes through.

use std::path::Path;
use std::sync::{Arc, Mutex};

use bongos_project_repo::CheckOutcome;
use futures::executor::block_on;

use crate::landing::{CHECKS_OFF, LandingJob};
use crate::landing_group::{checks_through, landing_check_decls};

const PROJECT: &str = r#"
id = "project"

[[landing.checks]]
name = "lint"
run = { check = { name = "lint", run = "lint.sh" } }

[[landing.checks]]
name = "off"
enabled = false
run = { check = { name = "off", run = "off.sh" } }

[[landing.checks]]
name = "script"
run = { script = "other.sh" }

[[landing.checks]]
name = "schema"
enabled = false
"#;

#[test]
fn only_enabled_check_entries_are_declarations() {
    let decls = landing_check_decls(PROJECT).unwrap();
    let names: Vec<&str> = decls.iter().map(|decl| decl.name.as_str()).collect();
    assert_eq!(names, vec!["lint"]);
}

#[test]
fn a_project_with_no_landing_checks_declares_none() {
    assert!(
        landing_check_decls("id = \"project\"\n")
            .unwrap()
            .is_empty()
    );
    assert!(landing_check_decls("").unwrap().is_empty());
    assert!(landing_check_decls("[landing\n").is_err());
}

/// An engine that answers every job `Pass` and records what it was asked.
fn engine() -> (
    smol::channel::Sender<LandingJob>,
    Arc<Mutex<Vec<(String, String, String, String)>>>,
) {
    let (sender, receiver) = smol::channel::unbounded::<LandingJob>();
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = asked.clone();
    std::thread::spawn(move || {
        while let Ok(job) = block_on(receiver.recv()) {
            seen.lock().unwrap().push((
                job.decl.name.clone(),
                job.master.clone(),
                job.project_id.clone(),
                job.tree.clone(),
            ));
            job.reply.send(CheckOutcome::Pass).ok();
        }
    });
    (sender, asked)
}

#[test]
fn a_project_with_checks_runs_them_through_the_engine() {
    let (jobs, asked) = engine();
    let checks = checks_through(
        Some(jobs),
        landing_check_decls(PROJECT).unwrap(),
        "abc123".to_string(),
        "project".to_string(),
        Arc::new(|_| Ok("tree-id".to_string())),
    );

    assert_eq!(block_on(checks.run(Path::new("/merged"))), Ok(()));
    assert_eq!(
        *asked.lock().unwrap(),
        vec![(
            "lint".to_string(),
            "abc123".to_string(),
            "project".to_string(),
            "tree-id".to_string()
        )]
    );
}

#[test]
fn a_project_with_checks_and_no_engine_stops_the_landing() {
    let checks = checks_through(
        None,
        landing_check_decls(PROJECT).unwrap(),
        "abc123".to_string(),
        "project".to_string(),
        Arc::new(|_| Ok("tree-id".to_string())),
    );

    assert_eq!(
        block_on(checks.run(Path::new("/merged"))),
        Err(CHECKS_OFF.to_string())
    );
}

#[test]
fn a_project_with_no_checks_passes_through() {
    let checks = checks_through(
        None,
        Vec::new(),
        "abc123".to_string(),
        "project".to_string(),
        Arc::new(|_| Err("the tree is never read".to_string())),
    );

    assert_eq!(block_on(checks.run(Path::new("/merged"))), Ok(()));
}
