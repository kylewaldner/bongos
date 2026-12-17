use bongos_hosted_model::Tokens;

use crate::engine_only::EngineOnlySecrets;

fn tokens() -> Tokens {
    Tokens {
        project: Some("PROJECT_TOKEN".into()),
        project_repository: Some("REPO_TOKEN".into()),
        actions: Some("ACTIONS_TOKEN".into()),
        wake: Some("WAKE_TOKEN".into()),
        agent: Some("AGENT_KEY".into()),
    }
}

#[test]
fn engine_only_holds_project_wake_and_actions() {
    let registry = EngineOnlySecrets::from_tokens(&tokens());
    for name in ["PROJECT_TOKEN", "WAKE_TOKEN", "ACTIONS_TOKEN"] {
        assert!(registry.contains(name), "{name}");
    }
    for name in ["REPO_TOKEN", "AGENT_KEY", "OTHER"] {
        assert!(!registry.contains(name), "{name}");
    }
}

#[test]
fn the_job_token_names_no_secret() {
    let mut declared = tokens();
    declared.actions = Some(bongos_hosted_model::JOB_TOKEN.into());
    let registry = EngineOnlySecrets::from_tokens(&declared);
    assert!(!registry.contains(bongos_hosted_model::JOB_TOKEN));
    assert!(registry.contains("PROJECT_TOKEN"));
}

#[test]
fn no_hosted_declaration_is_an_empty_registry() {
    let registry = EngineOnlySecrets::from_hosted(None);
    assert!(registry.is_empty());
    assert!(!registry.contains("PROJECT_TOKEN"));
    assert!(EngineOnlySecrets::default().is_empty());
    assert!(EngineOnlySecrets::from_tokens(&Tokens::default()).is_empty());
}

#[test]
fn plain_names_make_a_registry() {
    let registry = EngineOnlySecrets::new(["A".to_string(), String::new()]);
    assert!(registry.contains("A"));
    assert!(!registry.contains(""));
    assert_eq!(registry.names().collect::<Vec<_>>(), ["A"]);
}
