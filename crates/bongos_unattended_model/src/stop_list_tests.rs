use crate::stop_list::{
    DELETIONS, FIX_ROUNDS, MERGE_UNRESOLVED, PERMISSION_NO_ROUTE, SECRET, StopList,
};

#[test]
fn the_shipped_list_has_the_baked_in_and_the_editable_items() {
    let list = StopList::shipped();
    let ids: Vec<&str> = list.items().iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            SECRET,
            FIX_ROUNDS,
            DELETIONS,
            MERGE_UNRESOLVED,
            PERMISSION_NO_ROUTE
        ]
    );
    assert!(list.get(SECRET).unwrap().baked);
    assert!(!list.get(PERMISSION_NO_ROUTE).unwrap().baked);
}

#[test]
fn a_project_adds_items_and_drops_only_editable_ones() {
    let list = StopList::for_project(
        [
            ("deploy".to_string(), "a deploy to production".to_string()),
            (SECRET.to_string(), "renamed".to_string()),
        ],
        &[PERMISSION_NO_ROUTE.to_string(), DELETIONS.to_string()],
    );
    assert!(list.contains("deploy"));
    assert!(!list.contains(PERMISSION_NO_ROUTE));
    assert!(list.contains(DELETIONS), "a baked-in item is never dropped");
    assert_eq!(list.get(SECRET).unwrap().text, "a secret or a purchase");
    let stop = list.stop("deploy", "deploy.sh prod");
    assert_eq!(stop.text, "a deploy to production");
    assert_eq!(stop.label(), "deploy: deploy.sh prod");
}
