use bongos_project_profile_model::Profile;

use crate::cache_facts::{CacheFact, CacheOutcome, NO_FACTS, cache_results, keyed_names};
use crate::report::{VerifyDocument, report_text, verify_document};
use crate::verify::{Status, VerifyReport, VerifyScope};

const TOKEN: &str = "s3cr3t-repository-token-value";

const PROFILE: &str = r#"
schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[[cache]]
name = "cargo"
paths = ["{home}/.cargo/registry"]
key_files_in = ["crates"]
writer = "warm"
[[cache]]
name = "plain"
paths = ["{home}/.plain"]
[[cache]]
name = "many"
paths = ["{home}/.many"]
save = ["implement", "review"]
[[cache]]
name = "one"
paths = ["{home}/.one"]
save = ["implement"]
[warm]
run = "cargo build"
repository = "app"
every_hours = 6
"#;

fn profile() -> Profile {
    bongos_project_profile_model::parse_profile("profile.toml", PROFILE).unwrap()
}

fn report(results: Vec<crate::verify::RequirementResult>) -> VerifyReport {
    VerifyReport {
        scope: VerifyScope::Fast,
        profile: Some("ci".into()),
        results,
        note: None,
        at: None,
    }
}

fn found() -> Vec<CacheFact> {
    vec![CacheFact {
        cache: "cargo".into(),
        outcome: CacheOutcome::Found {
            key: "bongos.ci.cargo.abc".into(),
            entries: 4,
        },
    }]
}

#[test]
fn keyed_names_lists_only_the_keyed_caches() {
    assert_eq!(keyed_names(&profile()), ["cargo"]);
}

#[test]
fn a_keyed_cache_row_shows_its_key_and_entry_count() {
    let results = cache_results(&profile(), Some(&found()));
    let row = results.iter().find(|row| row.id == "cache:cargo").unwrap();
    assert!(!row.advisory);
    assert_eq!(
        row.status,
        Status::Ok {
            note: Some("key `bongos.ci.cargo.abc`, `4` entries on the host".into())
        }
    );
}

#[test]
fn no_facts_skips_a_keyed_cache_row() {
    let results = cache_results(&profile(), None);
    let row = results.iter().find(|row| row.id == "cache:cargo").unwrap();
    assert_eq!(
        row.status,
        Status::Skipped {
            because: NO_FACTS.into()
        }
    );
    // The plain cache has no row; only the keyed one and the advisory one do.
    assert!(results.iter().all(|row| row.id != "cache:plain"));
}

#[test]
fn an_unreadable_host_skips_with_its_reason() {
    let facts = vec![CacheFact {
        cache: "cargo".into(),
        outcome: CacheOutcome::Unavailable(
            "repository token `APP_TOKEN` of `app` is not set".into(),
        ),
    }];
    let results = cache_results(&profile(), Some(&facts));
    let row = results.iter().find(|row| row.id == "cache:cargo").unwrap();
    assert_eq!(
        row.status,
        Status::Skipped {
            because: "repository token `APP_TOKEN` of `app` is not set".into()
        }
    );
}

#[test]
fn a_missing_key_file_fails_the_row_with_the_file_and_cache() {
    let message = bongos_hosted_model::cache_key::KeyError::MissingFile {
        cache: "cargo".into(),
        file: "crates".into(),
    }
    .to_string();
    let facts = vec![CacheFact {
        cache: "cargo".into(),
        outcome: CacheOutcome::MissingFile(message.clone()),
    }];
    let results = cache_results(&profile(), Some(&facts));
    let row = results.iter().find(|row| row.id == "cache:cargo").unwrap();
    let Status::Failed { message: shown, .. } = &row.status else {
        panic!("{row:?}");
    };
    assert_eq!(shown, &message);
    assert!(shown.contains("`crates`") && shown.contains("`cargo`"));
    assert!(!report(results).passed());
}

#[test]
fn an_unkeyed_cache_saved_by_several_kinds_gets_an_advisory_that_recommends_the_writer() {
    let results = cache_results(&profile(), Some(&found()));
    let row = results.iter().find(|row| row.id == "cache:many").unwrap();
    assert!(row.advisory);
    let Status::Failed { message, hint } = &row.status else {
        panic!("{row:?}");
    };
    assert!(message.contains("implement, review"), "{message}");
    assert!(hint.as_deref().unwrap().contains("writer = \"warm\""));
    // One kind is not advisory material, and an advisory never fails the verify.
    assert!(results.iter().all(|row| row.id != "cache:one"));
    assert!(report(results).passed());
}

#[test]
fn a_profile_without_keyed_caches_or_several_kinds_has_no_rows() {
    let plain = bongos_project_profile_model::parse_profile(
        "profile.toml",
        "schema = 1\nname = \"ci\"\n[runner]\nlabels = [\"ubuntu-24.04\"]\n[[cache]]\nname = \"p\"\npaths = [\"{home}/.p\"]\nsave = [\"implement\"]\n",
    )
    .unwrap();
    assert!(cache_results(&plain, None).is_empty());
}

#[test]
fn the_json_document_and_the_text_carry_the_rows_and_no_secret() {
    let mut facts = found();
    facts.push(CacheFact {
        cache: "other".into(),
        outcome: CacheOutcome::Unavailable("not read".into()),
    });
    let report = report(cache_results(&profile(), Some(&facts)));
    let document = verify_document("p1", &report);
    let json = serde_json::to_string_pretty(&document).unwrap();
    assert_eq!(document.schema, "project-profile-verify 1");
    let entry = document
        .results
        .iter()
        .find(|entry| entry.id == "cache:cargo")
        .unwrap();
    assert_eq!(entry.status, "ok");
    assert_eq!(
        entry.message.as_deref(),
        Some("key `bongos.ci.cargo.abc`, `4` entries on the host")
    );
    let parsed: VerifyDocument = serde_json::from_str(&json).unwrap();
    assert_eq!(parsed, document);
    let text = report_text("p1", &report);
    assert!(text.contains("cache:cargo"));
    assert!(!text.contains(TOKEN) && !json.contains(TOKEN));
}
