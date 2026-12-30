use crate::declared::{DeclaredRepository, RepositoryToken, TokenGrant};
use crate::token_grants::{Choice, Refusal, StaleGrant, TokenFacts, choose, held};

const WORKFLOW: &str = "test PR";
const LAYER: &str = "project";
const HASH: &str = "9f2c";

fn token(name: &str, merges: bool, default: bool) -> RepositoryToken {
    RepositoryToken {
        name: name.to_string(),
        secret: format!("APP_{}", name.to_uppercase()),
        purpose: format!("{name} things"),
        merges,
        default,
    }
}

/// A repository with a `tokens` table: `read` (the default), `ship` (merges) and `label`.
fn with_tokens() -> DeclaredRepository {
    DeclaredRepository {
        name: "app".to_string(),
        url: "https://github.com/owner/app.git".to_string(),
        default_branch: None,
        setup_command: None,
        merge_method: "squash".to_string(),
        merge_is_ship: false,
        deployments: false,
        branch_template: None,
        token: Some("APP_READ".to_string()),
        read_token: None,
        named_tokens: vec![
            token("label", false, false),
            token("read", false, true),
            token("ship", true, false),
        ],
    }
}

/// A repository that declares only `token`.
fn single_token() -> DeclaredRepository {
    DeclaredRepository {
        token: Some("APP_TOKEN".to_string()),
        named_tokens: Vec::new(),
        ..with_tokens()
    }
}

fn no_token() -> DeclaredRepository {
    DeclaredRepository {
        token: None,
        named_tokens: Vec::new(),
        ..with_tokens()
    }
}

fn grant(token: &str, workflow: &str, layer: &str, hash: &str) -> TokenGrant {
    TokenGrant {
        repository: "app".to_string(),
        token: token.to_string(),
        workflow: workflow.to_string(),
        layer: layer.to_string(),
        hash: hash.to_string(),
    }
}

fn facts() -> TokenFacts {
    TokenFacts {
        workflow: WORKFLOW.to_string(),
        layer: LAYER.to_string(),
        definition_hash: HASH.to_string(),
    }
}

fn not_held(token: &str, stale: Option<StaleGrant>) -> Refusal {
    Refusal::NotHeld {
        token: token.to_string(),
        repository: "app".to_string(),
        workflow: WORKFLOW.to_string(),
        layer: LAYER.to_string(),
        stale: stale.map(Box::new),
    }
}

fn stale_ship(granted: &str) -> StaleGrant {
    StaleGrant {
        token: "ship".to_string(),
        workflow: WORKFLOW.to_string(),
        layer: LAYER.to_string(),
        granted_hash: granted.to_string(),
        current_hash: HASH.to_string(),
    }
}

#[test]
fn choose_follows_grants_and_statements() {
    let ship_grant = || vec![grant("ship", WORKFLOW, LAYER, HASH)];
    let read = Ok(Choice {
        token: Some(token("read", false, true)),
    });
    let ship = Ok(Choice {
        token: Some(token("ship", true, false)),
    });
    let refused = Err(not_held("ship", None));
    let refused_stale = Err(not_held("ship", Some(stale_ship("1a2b"))));
    let implicit = Ok(Choice {
        token: Some(RepositoryToken {
            name: "default".to_string(),
            secret: "APP_TOKEN".to_string(),
            purpose: "everything this repository needs".to_string(),
            merges: false,
            default: true,
        }),
    });

    // Each scenario asks for ship by a node statement, then by a workflow statement, then not at
    // all.
    let asks = [(None, Some("ship")), (Some("ship"), None), (None, None)];
    #[allow(clippy::type_complexity)]
    let scenarios: Vec<(
        &str,
        DeclaredRepository,
        Vec<TokenGrant>,
        [Result<Choice, Refusal>; 3],
    )> = vec![
        (
            "default only",
            with_tokens(),
            vec![],
            [refused.clone(), refused.clone(), read.clone()],
        ),
        (
            "granted",
            with_tokens(),
            ship_grant(),
            [ship.clone(), ship.clone(), read.clone()],
        ),
        (
            "stale hash",
            with_tokens(),
            vec![grant("ship", WORKFLOW, LAYER, "1a2b")],
            [refused_stale.clone(), refused_stale, read.clone()],
        ),
        (
            "other layer",
            with_tokens(),
            vec![grant("ship", WORKFLOW, "profile", HASH)],
            [refused.clone(), refused.clone(), read.clone()],
        ),
        (
            "other workflow",
            with_tokens(),
            vec![grant("ship", "ship PR", LAYER, HASH)],
            [refused.clone(), refused.clone(), read.clone()],
        ),
        (
            "workflow differs only in case",
            with_tokens(),
            vec![grant("ship", "Test PR", LAYER, HASH)],
            [refused.clone(), refused.clone(), read.clone()],
        ),
        (
            "merging grant with an empty hash",
            with_tokens(),
            vec![grant("ship", WORKFLOW, LAYER, "")],
            [refused.clone(), refused.clone(), read.clone()],
        ),
        (
            "stale duplicate beside a matching grant",
            with_tokens(),
            vec![
                grant("ship", WORKFLOW, LAYER, "1a2b"),
                grant("ship", WORKFLOW, LAYER, HASH),
            ],
            [ship.clone(), ship, read.clone()],
        ),
        (
            "no tokens table",
            single_token(),
            ship_grant(),
            [implicit.clone(), implicit.clone(), implicit],
        ),
        (
            "no token at all",
            no_token(),
            ship_grant(),
            [
                Ok(Choice { token: None }),
                Ok(Choice { token: None }),
                Ok(Choice { token: None }),
            ],
        ),
    ];
    for (label, repository, grants, expected) in scenarios {
        let held = held(&repository, &grants, &facts());
        for ((workflow, node), expected) in asks.into_iter().zip(expected) {
            let actual = choose(&repository, &held, &facts(), workflow, node);
            assert_eq!(
                actual, expected,
                "{label}, workflow {workflow:?}, node {node:?}"
            );
        }
    }

    // The node statement wins over the workflow statement, and a name nobody declares is refused.
    let label_grant = grant("label", WORKFLOW, LAYER, "");
    let both = vec![grant("ship", WORKFLOW, LAYER, HASH), label_grant.clone()];
    let undeclared = Err(Refusal::Undeclared {
        token: "deploy".to_string(),
        repository: "app".to_string(),
        workflow: WORKFLOW.to_string(),
    });
    #[allow(clippy::type_complexity)]
    let cases: Vec<(
        Vec<TokenGrant>,
        Option<&str>,
        Option<&str>,
        Result<Choice, Refusal>,
    )> = vec![
        (
            both.clone(),
            Some("ship"),
            Some("label"),
            Ok(Choice {
                token: Some(token("label", false, false)),
            }),
        ),
        (both.clone(), Some("label"), Some("read"), read),
        (vec![label_grant], Some("label"), Some("ship"), refused),
        (both.clone(), None, Some("deploy"), undeclared.clone()),
        (both, Some("deploy"), None, undeclared),
    ];
    for (grants, workflow, node, expected) in cases {
        let held = held(&with_tokens(), &grants, &facts());
        let actual = choose(&with_tokens(), &held, &facts(), workflow, node);
        assert_eq!(actual, expected, "workflow {workflow:?}, node {node:?}");
    }

    // Held lists the default first, then granted tokens in grant order, without duplicates.
    let grants = vec![
        grant("ship", WORKFLOW, LAYER, HASH),
        grant("read", WORKFLOW, LAYER, HASH),
        grant("label", WORKFLOW, LAYER, ""),
        grant("ship", WORKFLOW, LAYER, HASH),
        grant("ship", WORKFLOW, LAYER, "1a2b"),
    ];
    let names: Vec<String> = held(&with_tokens(), &grants, &facts())
        .tokens
        .into_iter()
        .map(|token| token.name)
        .collect();
    assert_eq!(names, ["read", "ship", "label"]);
    assert!(held(&with_tokens(), &grants, &facts()).stale.is_empty());
    assert!(held(&no_token(), &grants, &facts()).tokens.is_empty());
}

#[test]
fn refusals_name_token_repository_and_workflow() {
    let refusals = [
        not_held("ship", None),
        not_held("ship", Some(stale_ship("1a2b"))),
        Refusal::Undeclared {
            token: "deploy".to_string(),
            repository: "app".to_string(),
            workflow: WORKFLOW.to_string(),
        },
    ];
    for refusal in &refusals {
        let message = refusal.to_string();
        let token = match refusal {
            Refusal::NotHeld { token, .. } | Refusal::Undeclared { token, .. } => token,
        };
        assert!(message.contains(&format!("token {token}")), "{message}");
        assert!(message.contains("app"), "{message}");
        assert!(
            message.contains(&format!("workflow {WORKFLOW}")),
            "{message}"
        );
    }
    assert_eq!(
        refusals[0].to_string(),
        "token ship of app is not held by workflow test PR (project layer)"
    );
    assert_eq!(
        refusals[1].to_string(),
        "token ship of app is not held by workflow test PR (project layer), its grant is for another definition: current hash 9f2c, granted 1a2b"
    );
    assert_eq!(
        refusals[2].to_string(),
        "token deploy is not declared by repository app (asked for by workflow test PR)"
    );
}
