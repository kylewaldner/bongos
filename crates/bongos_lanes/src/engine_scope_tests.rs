//! Tests of the `runs_on` label a lane records.

use bongos_lanes_model::parse;

use crate::runs_on_label;

#[test]
fn a_hosted_lane_runs_on_its_runner_label_and_a_pc_lane_on_the_engine_id() {
    let table = parse(
        "schema = 1\n[[kind]]\nname = \"build\"\n[[kind]]\nname = \"ci\"\nrunner = \"gh-1\"\n",
    )
    .unwrap();
    assert_eq!(runs_on_label(&table, "ci", "engine-a"), "gh-1");
    assert_eq!(runs_on_label(&table, "build", "engine-a"), "engine-a");
    assert_eq!(runs_on_label(&table, "unknown", "engine-a"), "engine-a");
}
