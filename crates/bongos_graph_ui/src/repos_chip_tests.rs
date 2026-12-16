//! The `repos` chip: "partly landed: app merged, docs failed" for a run whose last merge key
//! merged `app` and stopped at `docs`, and nothing for a run that merged both or none.

use bongos_workflow::merge_repos::partly_landed;
use bongos_workflow_model::record::{EndState, RepoMerge};
use bongos_workflow_model::{NodeKey, RunState, parse};

use crate::repos_chip::chip_text;

fn definition() -> bongos_workflow_model::Definition {
    parse(
        r#"
schema = 1
name = "ship"
start = "merge"

[nodes.merge]
kind = "program"
use = "merge"
with = {}
output = { result = { type = "choice", values = ["merged"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#,
    )
    .unwrap()
}

fn merged(repo: &str) -> RepoMerge {
    RepoMerge {
        repo: repo.to_string(),
        head: "abc".to_string(),
    }
}

#[test]
fn the_chip_shows_partly_landed_for_app_merged_and_docs_failed() {
    let task = ["app".to_string(), "docs".to_string()];
    let mut state = RunState::default();
    assert_eq!(partly_landed(&state, &definition(), &task), None);

    state
        .repos_merged
        .insert(NodeKey::new("merge", 1), vec![merged("app")]);
    state.ended = Some((EndState::Failed, None));
    let landed = partly_landed(&state, &definition(), &task).unwrap();
    assert_eq!(chip_text(&landed), "partly landed: app merged, docs failed");

    state
        .repos_merged
        .get_mut(&NodeKey::new("merge", 1))
        .unwrap()
        .push(merged("docs"));
    assert_eq!(partly_landed(&state, &definition(), &task), None);
}
