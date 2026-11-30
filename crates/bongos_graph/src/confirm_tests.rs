//! Confirming a definition's graph edits: which projects need a person's confirmation and the
//! summary line of each, and the row Enter writes only for a person at the keyboard.

use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context as WorkContext;
use bongos_workflow_model::{Layer, parse};
use tempfile::TempDir;

use crate::confirm::{Target, confirm_targets, targets};
use crate::edits::{GRAPH_NAMESPACE, OpenProject};
use crate::scope_hook::confirmed_key;
use crate::test_support::*;

fn open(repos: &[(&bongos_project_repo::ProjectRepo, &str)]) -> Vec<OpenProject> {
    repos
        .iter()
        .map(|(repo, title)| OpenProject {
            repo: (*repo).clone(),
            title: title.to_string(),
        })
        .collect()
}

fn lines(targets: &[Target]) -> Vec<String> {
    targets.iter().map(Target::line).collect()
}

// Under `projects` every declared project other than the run's needs a confirmation, shown as
// "another project"; a profile definition needs one for the run's own project too, and a landed
// or shipped one never does.
#[test]
fn the_summary_lists_the_projects_a_definition_can_edit() {
    let root = TempDir::new().unwrap();
    let own = project(&root);
    let website = project_in(&root, "website", "project-2", "Website", &[]);
    let projects = open(&[(&own, PROJECT_TITLE), (&website, "Website")]);
    let declared = parse(&planner_text(
        "projects",
        "projects = [\"Website\", \"Invoicing\", \"Billing\"]",
    ))
    .unwrap();

    let landed = targets(&declared, Layer::Project, PROJECT_ID, &projects);
    assert_eq!(
        lines(&landed),
        [
            "can edit the task graph of: Website (another project)",
            "can edit the task graph of: Billing (another project, not open)",
        ]
    );
    assert_eq!(landed[0].id.as_deref(), Some("project-2"));
    assert_eq!(landed[1].id, None);

    let from_profile = targets(&declared, Layer::Profile, PROJECT_ID, &projects);
    assert_eq!(
        lines(&from_profile),
        [
            "can edit the task graph of: Website (another project)",
            "can edit the task graph of: Invoicing (its own project, by a profile definition)",
            "can edit the task graph of: Billing (another project, not open)",
        ]
    );

    let subtree = definition("own-subtree");
    assert!(targets(&subtree, Layer::Project, PROJECT_ID, &projects).is_empty());
    assert!(targets(&subtree, Layer::Shipped, PROJECT_ID, &projects).is_empty());
    assert_eq!(
        lines(&targets(&subtree, Layer::Profile, PROJECT_ID, &projects)),
        ["can edit the task graph of: Invoicing (its own project, by a profile definition)"]
    );
}

fn confirmed(
    repo: &bongos_project_repo::ProjectRepo,
    hash: &str,
    target: &str,
) -> Option<toml::Value> {
    repo.state()
        .unwrap()
        .read(|read| read.kv(GRAPH_NAMESPACE).get(&confirmed_key(hash, target)))
        .unwrap()
}

// Enter writes `{ by, at }` for each open target, only from a context holding a person's
// attestation; a clone of that context, or one built without a window, writes nothing.
#[test]
fn only_a_person_at_the_keyboard_writes_the_confirmation() {
    let root = TempDir::new().unwrap();
    let own = project(&root);
    let website = project_in(&root, "website", "project-2", "Website", &[]);
    let projects = open(&[(&own, PROJECT_TITLE), (&website, "Website")]);
    let declared = parse(&planner_text(
        "projects",
        "projects = [\"Website\", \"Billing\"]",
    ))
    .unwrap();
    let wanted = targets(&declared, Layer::Project, PROJECT_ID, &projects);

    let person = WorkContext::at_keyboard(PersonAtKeyboard::for_test());
    for ctx in [
        person.clone(),
        WorkContext::new("lanes", bongos_work_model::now()),
    ] {
        assert!(confirm_targets(&own, HASH, &wanted, &ctx).is_err());
    }
    assert_eq!(confirmed(&own, HASH, "project-2"), None);

    assert_eq!(confirm_targets(&own, HASH, &wanted, &person).unwrap(), 1);
    let row = confirmed(&own, HASH, "project-2").expect("the row");
    assert_eq!(
        row.get("by").and_then(toml::Value::as_str),
        Some(person.author.name.as_str())
    );
    assert!(row.get("at").is_some_and(toml::Value::is_datetime));
    // Only for that hash, in the run's project.
    assert_eq!(confirmed(&own, "hash-2", "project-2"), None);
    assert_eq!(confirmed(&website, HASH, "project-2"), None);
}
