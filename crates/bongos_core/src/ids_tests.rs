use crate::ids::{EMPTY_SLUG, MAX_SLUG_LEN, new_id, slugify, unique_slug};

#[test]
fn new_id_is_a_v7_uuid_and_differs_each_time() {
    let id = new_id();
    assert_eq!(id.len(), 36);
    assert_eq!(uuid::Uuid::parse_str(&id).unwrap().get_version_num(), 7);
    assert_ne!(new_id(), new_id());
}

#[test]
fn slugify_rules() {
    assert_eq!(slugify("Backfill Usage Events"), "backfill-usage-events");
    assert_eq!(slugify("  --Hello,   World!!  "), "hello-world");
    assert_eq!(slugify("a__b..c//d"), "a-b-c-d");
    assert_eq!(slugify("Fix #412: the (big) bug"), "fix-412-the-big-bug");
    assert_eq!(slugify("v2.0"), "v2-0");
    assert_eq!(slugify(""), EMPTY_SLUG);
    assert_eq!(slugify("!!! ???"), "task");
    assert_eq!(slugify("日本語"), "task");
    assert_eq!(slugify("café au lait"), "caf-au-lait");
    assert_eq!(slugify("naïve résumé"), "na-ve-r-sum");

    let long = "a".repeat(60);
    assert_eq!(slugify(&long), "a".repeat(MAX_SLUG_LEN));
    let cut = format!("{}-{}", "b".repeat(39), "c".repeat(10));
    assert_eq!(slugify(&cut), "b".repeat(39));
    let cut = format!("{} {}", "d".repeat(38), "e".repeat(10));
    assert_eq!(slugify(&cut), format!("{}-e", "d".repeat(38)));
}

#[test]
fn unique_slug_adds_numeric_suffixes() {
    let none: [&str; 0] = [];
    assert_eq!(unique_slug("fix", &none), "fix");
    assert_eq!(unique_slug("fix", &["other"]), "fix");
    assert_eq!(unique_slug("fix", &["fix"]), "fix-2");
    assert_eq!(unique_slug("fix", &["fix", "fix-2"]), "fix-3");
    assert_eq!(
        unique_slug("fix", &[String::from("fix"), String::from("fix-3")]),
        "fix-2"
    );

    let full = "f".repeat(40);
    let second = unique_slug(&full, std::slice::from_ref(&full));
    assert_eq!(second, format!("{}-2", "f".repeat(38)));
    assert_eq!(
        unique_slug(&full, &[full.clone(), second]),
        format!("{}-3", "f".repeat(38))
    );
}
