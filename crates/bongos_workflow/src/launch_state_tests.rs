use std::sync::Arc;
use std::sync::mpsc::channel;
use std::time::Duration;

use bongos_workflow_model::definition::Node;
use bongos_workflow_model::{Diagnostic, SpreadLimit};

use crate::extensions::EngineWiring;
use crate::launch_extras::{NodeLaunchExtras, NodeLaunchExtrasOutput, NodeLaunchInfo};

/// A seam that answers every launch with `config`.
struct Seam(&'static str);

impl NodeLaunchExtras for Seam {
    fn prepare(&self, _node: &NodeLaunchInfo) -> Result<NodeLaunchExtrasOutput, String> {
        Ok(NodeLaunchExtrasOutput {
            config: self.0.to_string(),
            ..NodeLaunchExtrasOutput::default()
        })
    }
}

fn no_diagnostics(_node: &Node) -> Vec<Diagnostic> {
    Vec::new()
}

fn limit(max_branches: u32) -> SpreadLimit {
    SpreadLimit {
        max_branches,
        setting: "fan.max_branches".to_string(),
        work_minutes: None,
    }
}

/// What the seam of `wiring` answers for the launch of a node, `None` with no seam.
fn seam_config(wiring: &EngineWiring) -> Option<String> {
    let seam = wiring.node_launch_extras()?;
    let info = NodeLaunchInfo {
        run: "run".to_string(),
        node: bongos_workflow_model::NodeKey::new("work", 1),
        workflow: "workflow".to_string(),
        task: "task".to_string(),
        project: None,
        mcp_scope: std::path::PathBuf::new(),
        scope: bongos_workflow_model::McpScope::default(),
        own_subtree_edits: false,
        try_dir: std::path::PathBuf::new(),
    };
    Some(seam.prepare(&info).expect("the seam answers").config)
}

#[test]
fn a_node_started_on_a_background_thread_sees_the_launch_extras_and_secrets() {
    let wiring = Arc::new(EngineWiring::new());
    assert!(wiring.node_launch_extras().is_none(), "no seam is none");
    assert!(!wiring.is_engine_only_secret("MY_PAT"));
    wiring.set_node_launch_extras(Seam("first"));
    wiring.set_engine_only_secrets(["MY_PAT".to_string(), String::new()]);
    wiring.set_needs_validator(no_diagnostics);
    wiring.set_spread_limit(Some(limit(4)));

    let (sender, receiver) = channel();
    let runner = wiring.clone();
    let thread = std::thread::spawn(move || {
        sender
            .send((
                seam_config(&runner),
                runner.is_engine_only_secret("MY_PAT"),
                runner.is_engine_only_secret("PROJECT_TOKEN"),
                runner.is_engine_only_secret(""),
                runner.needs_validator().is_some(),
                runner.spread_limit().map(|limit| limit.max_branches),
            ))
            .unwrap();
    });
    let seen = receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("the runner thread reports what it read");
    thread.join().unwrap();
    assert_eq!(
        seen,
        (Some("first".to_string()), true, true, false, true, Some(4))
    );

    // A set during the run is seen by the next start.
    wiring.set_node_launch_extras(Seam("second"));
    wiring.set_engine_only_secrets(Vec::new());
    assert_eq!(seam_config(&wiring), Some("second".to_string()));
    assert!(!wiring.is_engine_only_secret("MY_PAT"));
    wiring.clear_node_launch_extras();
    assert_eq!(seam_config(&wiring), None);
}

#[test]
fn two_wirings_keep_their_launch_values_apart() {
    let one = Arc::new(EngineWiring::new());
    let other = Arc::new(EngineWiring::new());
    one.set_node_launch_extras(Seam("one"));
    one.set_engine_only_secrets(["MY_PAT".to_string()]);
    one.set_needs_validator(no_diagnostics);
    one.set_spread_limit(Some(limit(2)));

    assert_eq!(seam_config(&one), Some("one".to_string()));
    assert_eq!(seam_config(&other), None);
    assert!(one.is_engine_only_secret("MY_PAT"));
    assert!(!other.is_engine_only_secret("MY_PAT"));
    assert!(one.needs_validator().is_some());
    assert!(other.needs_validator().is_none());
    assert_eq!(one.spread_limit().map(|limit| limit.max_branches), Some(2));
    assert_eq!(other.spread_limit(), None);

    other.set_node_launch_extras(Seam("other"));
    one.clear_node_launch_extras();
    assert_eq!(seam_config(&one), None);
    assert_eq!(seam_config(&other), Some("other".to_string()));
}
