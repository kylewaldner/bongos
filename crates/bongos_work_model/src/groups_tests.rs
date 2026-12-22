//! Branch-owning task groups: the `[group_branch]` table, the shape and state they derive, and
//! the lookup of the group above a leaf.

use crate::derive::{self, State};
use crate::fixtures::*;
use crate::groups::{branch_group_of, is_branch_group};
use crate::*;

fn declare(mut task: store::Task) -> store::Task {
    file_mut(&mut task).group_branch = Some(Box::new(GroupBranch {
        name: "topic/x".to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }));
    task
}

fn merged_result(task: &mut store::Task) {
    file_mut(task).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: None,
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Extra::new(),
    });
}

fn landed() -> Landed {
    Landed {
        into: "topic/x".to_string(),
        commit: "abc123".to_string(),
        at: at("2026-11-08T10:00:00Z"),
    }
}

fn state_of(tree: &store::WorkTree, slug: &str) -> State {
    derive::state(find(tree, slug), tree)
}

#[test]
fn the_group_branch_table_round_trips_and_an_absent_one_writes_nothing() {
    let mut file = TaskFile::new("g", Kind::Other);
    assert!(!serialize_task(&file).unwrap().contains("group_branch"));
    file.group_branch = Some(Box::new(GroupBranch {
        name: "topic/x".to_string(),
        repository: Some("bongos".to_string()),
        landing: Some(LandingMode::PullRequest),
        landing_retries: Some(2),
        update_when_behind: Some(true),
        design_workflow: Some("design".to_string()),
        finish_workflow: Some("finish".to_string()),
        extra: Extra::new(),
    }));
    let text = serialize_task(&file).unwrap();
    assert!(text.contains("[group_branch]"), "{text}");
    assert!(text.contains("landing = \"pull-request\""), "{text}");
    assert_eq!(parse_task(&text).unwrap(), file);
    let direct = toml::to_string(&LandingMode::Direct);
    assert!(direct.is_err() || direct.unwrap().contains("direct"));
}

#[test]
fn a_childless_declared_task_is_a_group() {
    let t = tree(vec![
        declare(leaf("g", Status::Open)),
        leaf("plain", Status::Open),
    ]);
    assert_eq!(derive::shape(find(&t, "g"), &t), derive::Shape::Group);
    assert_eq!(derive::shape(find(&t, "plain"), &t), derive::Shape::Leaf);
}

#[test]
fn landed_round_trips_through_the_result_extra() {
    let mut task = leaf("a", Status::Open);
    merged_result(&mut task);
    let result = file_mut(&mut task).result.as_mut().unwrap();
    assert_eq!(result.landed(), None);
    result.set_landed(Some(landed()));
    assert_eq!(result.landed(), Some(landed()));
    let text = serialize_task(task.file.as_ref().unwrap()).unwrap();
    let parsed = parse_task(&text).unwrap();
    assert_eq!(parsed.result.unwrap().landed(), Some(landed()), "{text}");
    let result = file_mut(&mut task).result.as_mut().unwrap();
    result.set_landed(None);
    assert_eq!(result.landed(), None);
}

#[test]
fn a_landed_leaf_reaches_merged() {
    let mut a = pr_ship("a");
    file_mut(&mut a).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: None,
        state: None,
        urls: Vec::new(),
        extra: Extra::new(),
    });
    assert!(!derive::reached(&a, UnblockPoint::Merged));
    file_mut(&mut a)
        .result
        .as_mut()
        .unwrap()
        .set_landed(Some(landed()));
    assert!(derive::reached(&a, UnblockPoint::Merged));
}

#[test]
fn a_branch_group_with_done_children_and_no_merged_result_is_in_progress() {
    let g = declare(group(
        "g",
        vec![leaf("a", Status::Done), leaf("b", Status::Done)],
    ));
    let t = tree(vec![g]);
    assert_eq!(state_of(&t, "g"), State::InProgress);
    assert!(!derive::reached(find(&t, "g"), UnblockPoint::Merged));
}

#[test]
fn a_branch_group_with_a_merged_result_is_done_and_reached() {
    let mut g = declare(group("g", vec![leaf("a", Status::Done)]));
    merged_result(&mut g);
    let t = tree(vec![g]);
    assert_eq!(state_of(&t, "g"), State::Done);
    assert!(derive::reached(find(&t, "g"), UnblockPoint::Merged));
}

#[test]
fn a_childless_branch_group_marked_done_is_done() {
    let t = tree(vec![declare(leaf("g", Status::Done))]);
    assert_eq!(state_of(&t, "g"), State::Done);
    assert!(derive::reached(find(&t, "g"), UnblockPoint::Merged));
}

#[test]
fn cancellation_of_a_branch_group_follows_its_children() {
    let all_cancelled = declare(group("c", vec![leaf("x", Status::Cancelled)]));
    let childless = declare(leaf("e", Status::Open));
    let t = tree(vec![all_cancelled, childless]);
    assert_eq!(state_of(&t, "c"), State::Cancelled);
    assert_ne!(state_of(&t, "e"), State::Cancelled);
}

#[test]
fn an_ordinary_group_with_done_children_is_still_done() {
    let t = tree(vec![group("g", vec![leaf("a", Status::Done)])]);
    assert_eq!(state_of(&t, "g"), State::Done);
}

#[test]
fn a_cancelled_child_is_still_reached() {
    let t = tree(vec![leaf("a", Status::Cancelled)]);
    assert!(derive::reached(find(&t, "a"), UnblockPoint::Merged));
}

#[test]
fn branch_group_of_finds_the_nearest_declaring_ancestor() {
    let inner = declare(group("inner", vec![leaf("deep", Status::Open)]));
    let outer = declare(group("outer", vec![inner, leaf("shallow", Status::Open)]));
    let t = tree(vec![
        outer,
        group("plain", vec![leaf("orphan", Status::Open)]),
    ]);
    let slug = |name: &str| branch_group_of(find(&t, name), &t).map(|g| g.slug.clone());
    assert_eq!(slug("deep").as_deref(), Some("inner"));
    assert_eq!(slug("shallow").as_deref(), Some("outer"));
    assert_eq!(slug("inner").as_deref(), Some("outer"));
    assert_eq!(slug("outer"), None);
    assert_eq!(slug("orphan"), None);
    assert!(is_branch_group(find(&t, "inner")));
    assert!(!is_branch_group(find(&t, "plain")));
}

mod policy_tests {
    use crate::groups::{
        GroupPolicy, ProjectGroupDefaults, UserGroupDefaults, policy, project_defaults,
    };
    use crate::*;

    fn user() -> UserGroupDefaults {
        UserGroupDefaults {
            landing: LandingMode::Direct,
            retries: 3,
            behind: 50,
        }
    }

    fn group() -> GroupBranch {
        GroupBranch {
            name: "topic/x".to_string(),
            repository: None,
            landing: None,
            landing_retries: None,
            update_when_behind: None,
            design_workflow: None,
            finish_workflow: None,
            extra: Extra::new(),
        }
    }

    fn project_with(table: &str) -> ProjectFile {
        let mut project = ProjectFile::new("p");
        project.extra = toml::from_str(table).unwrap();
        project
    }

    #[test]
    fn no_table_gives_empty_defaults() {
        let defaults = project_defaults(&ProjectFile::new("p")).unwrap();
        assert_eq!(defaults, ProjectGroupDefaults::default());
    }

    #[test]
    fn user_values_apply_without_project_or_group_values() {
        let resolved = policy(&group(), &ProjectGroupDefaults::default(), &user());
        assert_eq!(
            resolved,
            GroupPolicy {
                landing: LandingMode::Direct,
                retries: 3,
                behind: 50
            }
        );
    }

    #[test]
    fn project_overrides_user_per_field() {
        let project = project_defaults(&project_with(
            "[task_groups]\nlanding = \"pull-request\"\nlanding_retries = 7",
        ))
        .unwrap();
        let resolved = policy(&group(), &project, &user());
        assert_eq!(resolved.landing, LandingMode::PullRequest);
        assert_eq!(resolved.retries, 7);
        assert_eq!(resolved.behind, 50);
    }

    #[test]
    fn group_overrides_project_and_user() {
        let project = project_defaults(&project_with(
            "[task_groups]\nlanding = \"pull-request\"\nlanding_retries = 7\nupdate_when_behind = 9",
        ))
        .unwrap();
        let mut own = group();
        own.landing = Some(LandingMode::Direct);
        own.landing_retries = Some(1);
        assert_eq!(
            policy(&own, &project, &user()),
            GroupPolicy {
                landing: LandingMode::Direct,
                retries: 1,
                behind: 9
            }
        );
        own.update_when_behind = Some(false);
        assert_eq!(policy(&own, &project, &user()).behind, 0);
    }

    #[test]
    fn invalid_landing_is_an_error() {
        let error =
            project_defaults(&project_with("[task_groups]\nlanding = \"sideways\"")).unwrap_err();
        assert!(error.to_string().contains("task_groups.landing"));
        assert!(project_defaults(&project_with("[task_groups]\nlanding = 3")).is_err());
    }

    #[test]
    fn wrong_typed_counts_are_errors() {
        assert!(
            project_defaults(&project_with("[task_groups]\nlanding_retries = \"many\"")).is_err()
        );
        assert!(project_defaults(&project_with("[task_groups]\nupdate_when_behind = -1")).is_err());
        assert!(project_defaults(&project_with("task_groups = 5")).is_err());
    }
}
