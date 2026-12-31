use std::time::Duration;

use super::*;

fn repo() -> RepoRef {
    RepoRef::parse("acme/widgets").unwrap()
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn script_forge(dir: &tempfile::TempDir, body: &str, timeout: Duration) -> GhForge {
    let path = dir.path().join("fake_gh.sh");
    std::fs::write(&path, body).unwrap();
    GhForge::with_program("/bin/sh")
        .with_program_args(vec![path.into_os_string()])
        .with_timeout(timeout)
}

fn pr(number: u64) -> PrInfo {
    PrInfo {
        number,
        url: format!("https://github.com/acme/widgets/pull/{number}"),
        state: PrState::Open,
        head_branch: "topic".into(),
        base_branch: String::new(),
        merge_commit: None,
    }
}

#[test]
fn repo_ref_parse() {
    assert!(RepoRef::parse("acme/widgets").is_some());
    for bad in ["acme", "/x", "x/", "a/b/c", "a b/c", "-a/b"] {
        assert!(RepoRef::parse(bad).is_none(), "{bad}");
    }
}

#[test]
fn pr_open_args_exact() {
    let request = PrRequest {
        title: "Add x".into(),
        body: "body".into(),
        head: "topic".into(),
        base: "main".into(),
        draft: true,
    };
    assert_eq!(
        pr_open_args(&repo(), &request),
        strs(&[
            "pr",
            "create",
            "--repo",
            "acme/widgets",
            "--head",
            "topic",
            "--base",
            "main",
            "--title",
            "Add x",
            "--body",
            "body",
            "--draft"
        ])
    );
}

#[test]
fn pr_find_args_exact() {
    assert_eq!(
        pr_find_args(&repo(), "topic"),
        strs(&[
            "pr",
            "list",
            "--repo",
            "acme/widgets",
            "--head",
            "topic",
            "--state",
            "all",
            "--limit",
            "1",
            "--json",
            "number,url,state,headRefName,baseRefName,mergeCommit"
        ])
    );
}

#[test]
fn pr_set_base_args_exact() {
    assert_eq!(
        pr_set_base_args(&repo(), 7, "main"),
        strs(&[
            "pr",
            "edit",
            "7",
            "--repo",
            "acme/widgets",
            "--base",
            "main"
        ])
    );
}

#[test]
fn fake_forge_records_the_new_base() {
    let fake = FakeForge::default();
    assert_eq!(fake.pr_base(7), None);
    fake.pr_set_base(&CallOptions::default(), &repo(), 7, "main")
        .unwrap();
    assert_eq!(fake.pr_base(7).as_deref(), Some("main"));
}

#[test]
fn pr_view_args_exact() {
    assert_eq!(
        pr_view_args(&repo(), 7),
        strs(&[
            "pr",
            "view",
            "7",
            "--repo",
            "acme/widgets",
            "--json",
            "number,url,state,headRefName,baseRefName,mergeCommit"
        ])
    );
}

#[test]
fn workflow_dispatch_args_exact() {
    let inputs = vec![("lane".to_string(), "a".to_string())];
    assert_eq!(
        workflow_dispatch_args(&repo(), "lane.yml", "main", &inputs),
        strs(&[
            "workflow",
            "run",
            "lane.yml",
            "--repo",
            "acme/widgets",
            "--ref",
            "main",
            "-f",
            "lane=a"
        ])
    );
}

#[test]
fn workflow_enable_disable_view_args_exact() {
    assert_eq!(
        workflow_enable_args(&repo(), "lane.yml"),
        strs(&["workflow", "enable", "lane.yml", "--repo", "acme/widgets"])
    );
    assert_eq!(
        workflow_disable_args(&repo(), "lane.yml"),
        strs(&["workflow", "disable", "lane.yml", "--repo", "acme/widgets"])
    );
    assert_eq!(
        workflow_view_args(&repo(), "lane.yml"),
        strs(&["api", "repos/acme/widgets/actions/workflows/lane.yml"])
    );
}

#[test]
fn runs_args_exact() {
    assert_eq!(
        runs_list_args(&repo(), "lane.yml", 5),
        strs(&[
            "run",
            "list",
            "--repo",
            "acme/widgets",
            "--workflow",
            "lane.yml",
            "--limit",
            "5",
            "--json",
            "databaseId,status,conclusion,attempt,url,createdAt,displayTitle"
        ])
    );
    assert_eq!(
        run_view_args(&repo(), 9),
        strs(&["api", "repos/acme/widgets/actions/runs/9"])
    );
    assert_eq!(
        run_cancel_args(&repo(), 9),
        strs(&["run", "cancel", "9", "--repo", "acme/widgets"])
    );
    assert_eq!(
        run_jobs_args(&repo(), 9),
        strs(&[
            "run",
            "view",
            "9",
            "--repo",
            "acme/widgets",
            "--json",
            "jobs"
        ])
    );
}

#[test]
fn run_jobs_parse_keeps_name_status_conclusion_url_and_start() {
    let out = r#"{"jobs":[
        {"name":"branch 0","status":"completed","conclusion":"timed_out",
         "url":"https://example.invalid/job/1","startedAt":"2026-12-17T10:00:00Z",
         "databaseId":1,"steps":[]},
        {"name":"branch 1","status":"queued","conclusion":"",
         "url":"https://example.invalid/job/2","startedAt":"0001-01-01T00:00:00Z"},
        {"name":"branch 2","status":"in_progress","url":"u3"}
    ]}"#;
    assert_eq!(
        crate::gh::jobs_from_json(out).unwrap(),
        vec![
            JobInfo {
                name: "branch 0".into(),
                status: "completed".into(),
                conclusion: Some("timed_out".into()),
                url: "https://example.invalid/job/1".into(),
                started_at: Some("2026-12-17T10:00:00Z".into()),
            },
            JobInfo {
                name: "branch 1".into(),
                status: "queued".into(),
                conclusion: None,
                url: "https://example.invalid/job/2".into(),
                started_at: None,
            },
            JobInfo {
                name: "branch 2".into(),
                status: "in_progress".into(),
                conclusion: None,
                url: "u3".into(),
                started_at: None,
            },
        ]
    );
    assert_eq!(crate::gh::jobs_from_json("{}").unwrap(), Vec::new());
    assert!(matches!(
        crate::gh::jobs_from_json("not json"),
        Err(ForgeError::Other(_))
    ));
}

#[test]
fn fake_run_jobs_answers_per_run_then_from_the_script() {
    let fake = FakeForge::new();
    let job = JobInfo {
        name: "branch 0".into(),
        status: "in_progress".into(),
        conclusion: None,
        url: "u".into(),
        started_at: None,
    };
    fake.set_run_jobs(7, Ok(vec![job.clone()]));
    fake.default_run_jobs(Err(ForgeError::Offline));
    let opts = CallOptions::default();
    assert_eq!(fake.run_jobs(&opts, &repo(), 7).unwrap(), vec![job.clone()]);
    assert_eq!(fake.run_jobs(&opts, &repo(), 7).unwrap(), vec![job]);
    assert_eq!(fake.run_jobs(&opts, &repo(), 8), Err(ForgeError::Offline));
    assert_eq!(fake.calls()[2].args, strs(&["acme/widgets", "8"]));
}

#[test]
fn secret_names_args_exact() {
    assert_eq!(
        secret_names_args(&repo(), &SecretScope::Repository),
        strs(&["secret", "list", "--repo", "acme/widgets", "--json", "name"])
    );
    assert_eq!(
        secret_names_args(&repo(), &SecretScope::Environment("lanes".into())),
        strs(&[
            "secret",
            "list",
            "--repo",
            "acme/widgets",
            "--env",
            "lanes",
            "--json",
            "name"
        ])
    );
}

#[test]
fn environment_put_args_exact_and_value_free() {
    assert_eq!(
        environment_create_args(&repo(), "lanes"),
        strs(&["api", "-X", "PUT", "repos/acme/widgets/environments/lanes"])
    );
    assert_eq!(
        secret_set_args(&repo(), "lanes", "KEY"),
        strs(&[
            "secret",
            "set",
            "KEY",
            "--repo",
            "acme/widgets",
            "--env",
            "lanes"
        ])
    );
}

#[test]
fn repo_and_file_args_exact() {
    assert_eq!(
        repo_view_args(&repo()),
        strs(&["api", "repos/acme/widgets"])
    );
    assert_eq!(
        file_view_args(&repo(), "a b/c.txt", "feat/x"),
        strs(&["api", "repos/acme/widgets/contents/a%20b/c.txt?ref=feat/x"])
    );
}

#[test]
fn classify_rate_limit_with_reset_time() {
    let stderr = "gh: API rate limit exceeded for user (HTTP 403)\nx-ratelimit-reset: 1766000000\n";
    assert_eq!(
        classify(Some(1), stderr),
        ForgeError::RateLimited {
            resets_at: Some(1766000000)
        }
    );
    assert_eq!(
        classify(Some(1), "You have exceeded a secondary rate limit"),
        ForgeError::RateLimited { resets_at: None }
    );
}

#[test]
fn classify_auth_not_found_other_offline() {
    assert_eq!(
        classify(Some(4), "HTTP 401: Bad credentials"),
        ForgeError::Denied
    );
    assert_eq!(
        classify(Some(1), "Resource not accessible by integration (HTTP 403)"),
        ForgeError::Forbidden
    );
    assert_eq!(
        classify(Some(1), "gh: Not Found (HTTP 404)"),
        ForgeError::NotFound
    );
    assert_eq!(
        classify(Some(1), "error connecting to api.github.com"),
        ForgeError::Offline
    );
    assert_eq!(classify(None, ""), ForgeError::Offline);
    assert_eq!(
        classify(Some(1), "  something odd \n"),
        ForgeError::Other("something odd".into())
    );
}

#[test]
fn classify_a_transient_5xx_as_offline() {
    for text in [
        "HTTP 500: Internal Server Error",
        "HTTP 502: Bad Gateway",
        "HTTP 503: Service Unavailable",
        "HTTP 504: 504 Gateway Time-out",
        "gh: bad gateway",
        "service unavailable",
    ] {
        assert_eq!(classify(Some(1), text), ForgeError::Offline, "{text}");
    }
    assert_eq!(
        classify(Some(1), "gh: Not Found (HTTP 404)"),
        ForgeError::NotFound
    );
}

#[test]
fn classify_a_refused_assignee_apart_from_a_missing_label() {
    assert_eq!(
        classify(Some(1), "could not assign user: 'ghost' not found\n"),
        ForgeError::Other("could not assign user: 'ghost' not found".into())
    );
    assert_eq!(
        classify(Some(1), "could not add label: 'alert' not found"),
        ForgeError::NotFound
    );
}

#[test]
fn classify_table_maps_every_phrase() {
    let rate = ForgeError::RateLimited { resets_at: None };
    let mut rows: Vec<(&str, ForgeError)> = Vec::new();
    for phrase in [
        "api rate limit exceeded",
        "secondary rate limit",
        "rate limit exceeded",
        "http 429",
        "abuse detection",
    ] {
        rows.push((phrase, rate.clone()));
    }
    for phrase in [
        "http 401",
        "bad credentials",
        "authentication required",
        "gh auth login",
        "not logged in",
    ] {
        rows.push((phrase, ForgeError::Denied));
    }
    for phrase in ["http 403", "resource not accessible by integration"] {
        rows.push((phrase, ForgeError::Forbidden));
    }
    rows.push((
        "could not assign user",
        ForgeError::Other("could not assign user".into()),
    ));
    for phrase in ["http 404", "not found", "could not resolve to a"] {
        rows.push((phrase, ForgeError::NotFound));
    }
    for phrase in [
        "error connecting to",
        "dial tcp",
        "no such host",
        "i/o timeout",
        "timeout",
        "timed out",
        "could not resolve host",
        "connection refused",
        "network is unreachable",
        "no route to host",
        "tls handshake",
        "connection reset",
        "temporary failure in name resolution",
    ] {
        rows.push((phrase, ForgeError::Offline));
    }
    rows.push(("not logged in, http 404", ForgeError::Denied));
    rows.push(("something odd", ForgeError::Other("something odd".into())));
    for (text, expected) in rows {
        assert_eq!(classify(Some(1), text), expected, "{text}");
        assert_eq!(
            classify(Some(1), &text.to_uppercase()),
            if matches!(expected, ForgeError::Other(_)) {
                ForgeError::Other(text.to_uppercase())
            } else {
                expected
            },
            "{text}"
        );
    }
}

#[test]
fn timeout_through_gh_forge_is_offline() {
    // A zero timeout expires at once; the child holds its pipes open until it is killed, so the
    // outcome never depends on how long anything takes.
    let dir = tempfile::tempdir().unwrap();
    let forge = script_forge(&dir, "exec sleep 30\n", Duration::ZERO);
    let result = forge.repo_view(&CallOptions::default(), &repo());
    assert_eq!(result.unwrap_err(), ForgeError::Offline);
}

#[test]
fn token_is_per_call_only() {
    let dir = tempfile::tempdir().unwrap();
    let forge = script_forge(
        &dir,
        "printf '[%s][%s]' \"${GH_TOKEN#tok-}\" \"$GITHUB_TOKEN\"\n",
        Duration::from_secs(20),
    );
    let with = CallOptions::with_token(Token::new("tok-123"));
    let args = strs(&["x"]);
    assert_eq!(forge.run(&with, &args, None).unwrap(), "[123][]");
    assert_eq!(
        forge.run(&CallOptions::default(), &args, None).unwrap(),
        "[][]"
    );
}

#[test]
fn token_is_scrubbed_from_errors_and_stdin_reaches_child() {
    let dir = tempfile::tempdir().unwrap();
    let forge = script_forge(
        &dir,
        "echo \"boom $GH_TOKEN\" >&2\nexit 1\n",
        Duration::from_secs(20),
    );
    let with = CallOptions::with_token(Token::new("tok-abc"));
    let error = forge.run(&with, &strs(&["x"]), None).unwrap_err();
    assert_eq!(error, ForgeError::Other("boom <redacted>".into()));

    let echo = script_forge(&dir, "cat\n", Duration::from_secs(20));
    let out = echo
        .run(&CallOptions::default(), &strs(&["x"]), Some("value"))
        .unwrap();
    assert_eq!(out, "value");
}

#[test]
fn gh_forge_parses_json_answers() {
    let dir = tempfile::tempdir().unwrap();
    let forge = script_forge(
        &dir,
        "echo '[{\"number\":3,\"url\":\"u\",\"state\":\"MERGED\",\"headRefName\":\"topic\"}]'\n",
        Duration::from_secs(20),
    );
    let found = forge
        .pr_find(&CallOptions::default(), &repo(), "topic")
        .unwrap()
        .unwrap();
    assert_eq!(found.state, PrState::Merged);
    assert_eq!(found.number, 3);
    assert_eq!(found.merge_commit, None);
}

#[test]
fn gh_forge_reads_the_merge_commit() {
    let dir = tempfile::tempdir().unwrap();
    for (merge, expected) in [
        ("\"mergeCommit\":{\"oid\":\"abc123\"},", Some("abc123")),
        ("\"mergeCommit\":null,", None),
        ("", None),
    ] {
        let forge = script_forge(
            &dir,
            &format!(
                "echo '{{\"number\":3,\"url\":\"u\",\"state\":\"MERGED\",{merge}\"headRefName\":\"topic\"}}'\n"
            ),
            Duration::from_secs(20),
        );
        let info = forge.pr_view(&CallOptions::default(), &repo(), 3).unwrap();
        assert_eq!(info.merge_commit.as_deref(), expected, "{merge}");
    }
}

#[test]
fn fake_forge_replays_in_order_and_records() {
    let fake = FakeForge::new();
    fake.push_pr_view(Ok(pr(1)));
    fake.push_pr_view(Err(ForgeError::NotFound));
    fake.default_pr_view(Ok(pr(9)));
    let forge: std::sync::Arc<dyn Forge> = fake.clone();
    let opts = CallOptions::with_token(Token::new("secret-token"));
    assert_eq!(forge.pr_view(&opts, &repo(), 1).unwrap().number, 1);
    assert_eq!(
        forge.pr_view(&CallOptions::default(), &repo(), 2),
        Err(ForgeError::NotFound)
    );
    assert_eq!(forge.pr_view(&opts, &repo(), 3).unwrap().number, 9);
    assert_eq!(
        forge.run_cancel(&opts, &repo(), 4),
        Err(ForgeError::Other("unscripted run_cancel".into()))
    );
    let calls = fake.calls();
    assert_eq!(
        calls.iter().map(|c| c.method).collect::<Vec<_>>(),
        ["pr_view", "pr_view", "pr_view", "run_cancel"]
    );
    assert_eq!(
        calls.iter().map(|c| c.had_token).collect::<Vec<_>>(),
        [true, false, true, true]
    );
    assert_eq!(calls[0].args, strs(&["acme/widgets", "1"]));
}

#[test]
fn token_debug_is_redacted() {
    let token = Token::new("hunter2");
    assert_eq!(format!("{token:?}"), "<redacted>");
    let opts = CallOptions::with_token(token);
    assert!(!format!("{opts:?}").contains("hunter2"));
}

#[test]
fn secrets_values_never_appear() {
    let fake = FakeForge::new();
    fake.default_environment_put(Ok(()));
    fake.push_secret_names(Ok(vec!["KEY".into()]));
    let opts = CallOptions::with_token(Token::new("tok-zzz"));
    fake.environment_put(&opts, &repo(), "lanes", "KEY", "s3cr3t-value")
        .unwrap();
    let names: Vec<String> = fake
        .secret_names(&opts, &repo(), &SecretScope::Repository)
        .unwrap();
    assert_eq!(names, ["KEY"]);
    let dump = format!("{:?}", fake.calls());
    assert!(!dump.contains("s3cr3t-value"));
    assert!(!dump.contains("tok-zzz"));
    assert!(dump.contains("<redacted>"));
}

#[test]
fn owner_view_args_exact() {
    assert_eq!(owner_view_args("acme"), strs(&["api", "users/acme"]));
    assert_eq!(owner_view_args("a b"), strs(&["api", "users/a%20b"]));
}

#[test]
fn fake_owner_is_user_replays_and_records() {
    let forge = FakeForge::new();
    forge.push_owner_is_user(Ok(true));
    let opts = CallOptions::default();
    assert_eq!(forge.owner_is_user(&opts, "someone"), Ok(true));
    assert!(matches!(
        forge.owner_is_user(&opts, "acme"),
        Err(ForgeError::Other(_))
    ));
    assert_eq!(forge.calls()[0].method, "owner_is_user");
    assert_eq!(forge.calls()[1].args, strs(&["acme"]));
}

#[test]
fn read_args_exact() {
    assert_eq!(
        environment_view_args(&repo(), "prod env"),
        strs(&["api", "repos/acme/widgets/environments/prod%20env"])
    );
    assert_eq!(
        environment_secret_names_args(&repo(), "prod"),
        strs(&[
            "secret",
            "list",
            "--repo",
            "acme/widgets",
            "--env",
            "prod",
            "--json",
            "name"
        ])
    );
    assert_eq!(
        repo_organization_secret_names_args(&repo()),
        strs(&["api", "repos/acme/widgets/actions/organization-secrets"])
    );
    assert_eq!(
        branch_required_checks_args(&repo(), "topic/x y"),
        strs(&["api", "repos/acme/widgets/branches/topic/x%20y/protection"])
    );
    assert_eq!(
        branch_rules_args(&repo(), "main"),
        strs(&["api", "repos/acme/widgets/rules/branches/main"])
    );
    assert_eq!(
        actions_permissions_args(&repo()),
        strs(&["api", "repos/acme/widgets/actions/permissions"])
    );
    assert_eq!(
        selected_actions_args(&repo()),
        strs(&[
            "api",
            "repos/acme/widgets/actions/permissions/selected-actions"
        ])
    );
}

#[test]
fn gh_forge_parses_the_read_answers() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CallOptions::default();
    let answer = |json: &str| {
        script_forge(
            &dir,
            &format!("cat <<'EOF'\n{json}\nEOF\n"),
            Duration::from_secs(20),
        )
    };
    let env = answer(r#"{"name":"prod","protection_rules":[{"type":"required_reviewers"},{"type":"wait_timer","wait_timer":15}]}"#)
        .environment_view(&opts, &repo(), "prod")
        .unwrap();
    assert_eq!(
        env,
        EnvironmentInfo {
            exists: true,
            wait_timer: Some(15)
        }
    );
    assert_eq!(
        answer(r#"[{"name":"A"},{"name":"B"}]"#)
            .environment_secret_names(&opts, &repo(), "prod")
            .unwrap(),
        ["A", "B"]
    );
    assert_eq!(
        answer(r#"{"total_count":1,"secrets":[{"name":"ORG_KEY"}]}"#)
            .repo_organization_secret_names(&opts, &repo())
            .unwrap(),
        ["ORG_KEY"]
    );
    assert_eq!(
        answer(r#"{"required_status_checks":{"contexts":["a","b"],"checks":[{"context":"b","app_id":1},{"context":"c"}]}}"#)
            .branch_required_checks(&opts, &repo(), "main")
            .unwrap(),
        ["a", "b", "c"]
    );
    assert_eq!(
        answer(r#"{"required_pull_request_reviews":{}}"#)
            .branch_required_checks(&opts, &repo(), "main")
            .unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        answer(r#"[{"type":"pull_request","ruleset_id":7},{"type":"deletion"}]"#)
            .branch_rules(&opts, &repo(), "main")
            .unwrap(),
        [
            BranchRule {
                kind: "pull_request".into(),
                ruleset_id: Some(7)
            },
            BranchRule {
                kind: "deletion".into(),
                ruleset_id: None
            }
        ]
    );
    assert_eq!(
        answer(r#"{"enabled":true,"allowed_actions":"selected"}"#)
            .actions_permissions(&opts, &repo())
            .unwrap(),
        ActionsPermissions {
            enabled: true,
            allowed_actions: Some("selected".into())
        }
    );
    assert_eq!(
        answer(
            r#"{"github_owned_allowed":true,"verified_allowed":false,"patterns_allowed":["x/*"]}"#
        )
        .selected_actions(&opts, &repo())
        .unwrap(),
        SelectedActions {
            github_owned_allowed: true,
            verified_allowed: false,
            patterns_allowed: vec!["x/*".into()]
        }
    );
}

#[test]
fn a_404_means_no_protection_and_no_environment() {
    let dir = tempfile::tempdir().unwrap();
    let forge = script_forge(
        &dir,
        "echo 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
        Duration::from_secs(20),
    );
    let opts = CallOptions::default();
    assert_eq!(
        forge.branch_required_checks(&opts, &repo(), "main"),
        Ok(Vec::new())
    );
    assert_eq!(
        forge.environment_view(&opts, &repo(), "prod"),
        Ok(EnvironmentInfo {
            exists: false,
            wait_timer: None
        })
    );
    // Other reads keep the error.
    assert_eq!(
        forge.actions_permissions(&opts, &repo()),
        Err(ForgeError::NotFound)
    );
}

#[test]
fn a_403_through_gh_forge_is_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    let forge = script_forge(
        &dir,
        "echo 'gh: Resource not accessible by personal access token (HTTP 403)' >&2\nexit 1\n",
        Duration::from_secs(20),
    );
    let opts = CallOptions::default();
    assert_eq!(
        forge.branch_required_checks(&opts, &repo(), "main"),
        Err(ForgeError::Forbidden)
    );
    assert_eq!(
        forge.selected_actions(&opts, &repo()),
        Err(ForgeError::Forbidden)
    );
    assert_eq!(
        classify(Some(1), "HTTP 401: Bad credentials"),
        ForgeError::Denied
    );
    assert_eq!(ForgeError::Forbidden.to_string(), "forbidden");
    assert_eq!(ForgeError::Unsupported.to_string(), "unsupported");
}

#[test]
fn fake_forge_answers_the_read_methods_it_was_given() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.set_environment_view(EnvironmentInfo {
        exists: true,
        wait_timer: Some(5),
    });
    fake.set_environment_secret_names(vec!["E".into()]);
    fake.set_organization_secret_names(vec!["O".into()]);
    fake.set_branch_required_checks(vec!["check".into()]);
    fake.set_branch_rules(vec![BranchRule {
        kind: "deletion".into(),
        ruleset_id: None,
    }]);
    fake.set_actions_permissions(ActionsPermissions {
        enabled: false,
        allowed_actions: None,
    });
    fake.set_selected_actions(SelectedActions {
        github_owned_allowed: true,
        verified_allowed: true,
        patterns_allowed: vec![],
    });
    assert_eq!(
        fake.environment_view(&opts, &repo(), "prod")
            .unwrap()
            .wait_timer,
        Some(5)
    );
    assert_eq!(
        fake.environment_secret_names(&opts, &repo(), "prod")
            .unwrap(),
        ["E"]
    );
    assert_eq!(
        fake.repo_organization_secret_names(&opts, &repo()).unwrap(),
        ["O"]
    );
    assert_eq!(
        fake.branch_required_checks(&opts, &repo(), "main").unwrap(),
        ["check"]
    );
    assert_eq!(fake.branch_rules(&opts, &repo(), "main").unwrap().len(), 1);
    assert!(!fake.actions_permissions(&opts, &repo()).unwrap().enabled);
    assert!(
        fake.selected_actions(&opts, &repo())
            .unwrap()
            .verified_allowed
    );
    let calls = fake.calls();
    assert_eq!(calls.len(), 7);
    assert_eq!(calls[0].method, "environment_view");
    assert_eq!(calls[0].args, strs(&["acme/widgets", "prod"]));
    assert_eq!(calls[6].method, "selected_actions");
    // Unset answers follow the fake's convention.
    let empty = FakeForge::new();
    assert_eq!(
        empty.branch_rules(&opts, &repo(), "main"),
        Err(ForgeError::Other("unscripted branch_rules".into()))
    );
}

#[test]
fn an_implementor_without_the_read_methods_is_unsupported() {
    struct Bare;
    impl Forge for Bare {
        fn pr_open(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &PrRequest,
        ) -> Result<PrInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn pr_find(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
        ) -> Result<Option<PrInfo>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn pr_view(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<PrInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_dispatch(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: &str,
            _: &[(String, String)],
        ) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_enable(&self, _: &CallOptions, _: &RepoRef, _: &str) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_disable(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
        ) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_view(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
        ) -> Result<WorkflowInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn runs_list(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: u32,
        ) -> Result<Vec<RunInfo>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn run_view(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<RunInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn run_cancel(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn run_jobs(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: u64,
        ) -> Result<Vec<JobInfo>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn secret_names(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &SecretScope,
        ) -> Result<Vec<String>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn environment_put(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn repo_view(&self, _: &CallOptions, _: &RepoRef) -> Result<RepoInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn owner_is_user(&self, _: &CallOptions, _: &str) -> Result<bool, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn file_view(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: &str,
        ) -> Result<FileContent, ForgeError> {
            Err(ForgeError::Offline)
        }
    }
    let forge = Bare;
    let opts = CallOptions::default();
    let unsupported = ForgeError::Unsupported;
    assert_eq!(
        forge.environment_view(&opts, &repo(), "e").unwrap_err(),
        unsupported
    );
    assert_eq!(
        forge
            .environment_secret_names(&opts, &repo(), "e")
            .unwrap_err(),
        unsupported
    );
    assert_eq!(
        forge
            .repo_organization_secret_names(&opts, &repo())
            .unwrap_err(),
        unsupported
    );
    assert_eq!(
        forge
            .branch_required_checks(&opts, &repo(), "b")
            .unwrap_err(),
        unsupported
    );
    assert_eq!(
        forge.branch_rules(&opts, &repo(), "b").unwrap_err(),
        unsupported
    );
    assert_eq!(
        forge.actions_permissions(&opts, &repo()).unwrap_err(),
        unsupported
    );
    assert_eq!(
        forge.selected_actions(&opts, &repo()).unwrap_err(),
        unsupported
    );
    assert_eq!(
        forge.issue_list(&opts, &repo(), None, 1).unwrap_err(),
        unsupported
    );
    assert_eq!(forge.token_probe(&opts, &repo()).unwrap_err(), unsupported);
    assert_eq!(
        forge.label_ensure(&opts, &repo(), "l").unwrap_err(),
        unsupported
    );
}

fn issue_request(title: &str, labels: &[&str]) -> IssueRequest {
    IssueRequest {
        title: title.into(),
        body: format!("body of {title}"),
        labels: strs(labels),
        assignees: Vec::new(),
    }
}

fn open_issue(forge: &FakeForge, title: &str, labels: &[&str]) -> IssueInfo {
    for label in labels {
        forge
            .label_ensure(&CallOptions::default(), &repo(), label)
            .unwrap();
    }
    forge
        .issue_open(
            &CallOptions::default(),
            &repo(),
            &issue_request(title, labels),
        )
        .unwrap()
}

#[test]
fn issue_args_exact() {
    let fields = "number,url,title,body,state,labels,assignees,createdAt";
    assert_eq!(
        issue_list_args(&repo(), Some("alert"), 5),
        strs(&[
            "issue",
            "list",
            "--repo",
            "acme/widgets",
            "--state",
            "open",
            "--label",
            "alert",
            "--limit",
            "5",
            "--json",
            fields
        ])
    );
    assert_eq!(
        issue_list_args(&repo(), None, 2),
        strs(&[
            "issue",
            "list",
            "--repo",
            "acme/widgets",
            "--state",
            "open",
            "--limit",
            "2",
            "--json",
            fields
        ])
    );
    assert_eq!(
        issue_view_args(&repo(), 4),
        strs(&[
            "issue",
            "view",
            "4",
            "--repo",
            "acme/widgets",
            "--json",
            fields
        ])
    );
    let request = IssueRequest {
        title: "T".into(),
        body: "secret body".into(),
        labels: strs(&["a", "b"]),
        assignees: strs(&["me"]),
    };
    let args = issue_open_args(&repo(), &request);
    assert_eq!(
        args,
        strs(&[
            "issue",
            "create",
            "--repo",
            "acme/widgets",
            "--title",
            "T",
            "--body-file",
            "-",
            "--label=a",
            "--label=b",
            "--assignee",
            "me"
        ])
    );
    let dashed = IssueRequest {
        labels: strs(&["-x"]),
        ..IssueRequest::default()
    };
    assert!(issue_open_args(&repo(), &dashed).contains(&"--label=-x".to_string()));
    assert!(!args.iter().any(|arg| arg.contains("secret body")));
    assert_eq!(
        issue_edit_body_args(&repo(), 3),
        strs(&[
            "issue",
            "edit",
            "3",
            "--repo",
            "acme/widgets",
            "--body-file",
            "-"
        ])
    );
    assert_eq!(
        issue_comment_args(&repo(), 3),
        strs(&[
            "issue",
            "comment",
            "3",
            "--repo",
            "acme/widgets",
            "--body-file",
            "-"
        ])
    );
    assert_eq!(
        issue_close_args(&repo(), 3),
        strs(&["issue", "close", "3", "--repo", "acme/widgets"])
    );
    assert_eq!(
        label_ensure_args(&repo(), "alert"),
        strs(&[
            "label",
            "create",
            "--repo",
            "acme/widgets",
            "--force",
            "--",
            "alert"
        ])
    );
    assert_eq!(
        label_ensure_args(&repo(), "-x").last().map(String::as_str),
        Some("-x")
    );
}

#[test]
fn probe_args_exact() {
    assert_eq!(
        probe_scopes_args(&repo()),
        strs(&["api", "-i", "repos/acme/widgets"])
    );
    assert_eq!(
        probe_ref_create_args(&repo()),
        strs(&[
            "api",
            "-X",
            "POST",
            "repos/acme/widgets/git/refs",
            "--input",
            "-"
        ])
    );
    let body = probe_ref_create_body();
    assert!(body.contains(&"0".repeat(40)));
    assert_eq!(
        probe_secrets_key_args(&repo()),
        strs(&["api", "repos/acme/widgets/actions/secrets/public-key"])
    );
    assert_eq!(
        probe_hooks_args(&repo()),
        strs(&["api", "repos/acme/widgets/hooks"])
    );
    assert_eq!(
        probe_issues_args(&repo()),
        strs(&["api", "repos/acme/widgets/issues?per_page=1"])
    );
}

#[test]
fn fake_issue_open_list_edit_comment_close() {
    let forge = FakeForge::default();
    let opts = CallOptions::default();
    let first = open_issue(&forge, "first", &["alert"]);
    let second = open_issue(&forge, "second", &["other"]);
    let third = open_issue(&forge, "third", &["alert"]);
    assert_eq!((first.number, second.number, third.number), (1, 2, 3));

    let listed = forge.issue_list(&opts, &repo(), None, 10).unwrap();
    assert_eq!(
        listed.iter().map(|i| i.number).collect::<Vec<_>>(),
        vec![3, 2, 1]
    );
    let alerts = forge.issue_list(&opts, &repo(), Some("alert"), 10).unwrap();
    assert_eq!(alerts.len(), 2);
    assert_eq!(forge.issue_list(&opts, &repo(), None, 1).unwrap().len(), 1);

    forge
        .issue_edit_body(&opts, &repo(), 1, "new body")
        .unwrap();
    assert_eq!(forge.issues(&repo())[0].body, "new body");
    forge.issue_comment(&opts, &repo(), 1, "hello").unwrap();
    forge.issue_close(&opts, &repo(), 1, Some("done")).unwrap();
    assert_eq!(forge.issue_comments(&repo(), 1), strs(&["hello", "done"]));
    let open = forge.issue_list(&opts, &repo(), None, 10).unwrap();
    assert_eq!(open.len(), 2);
    assert!(open.iter().all(|issue| issue.state == IssueState::Open));
    assert_eq!(forge.issues(&repo())[0].state, IssueState::Closed);

    assert_eq!(
        forge.issue_comment(&opts, &repo(), 99, "x").unwrap_err(),
        ForgeError::NotFound
    );
    let calls = forge.calls();
    assert!(calls.iter().any(|call| call.method == "issue_close"));
    assert!(
        !calls
            .iter()
            .any(|call| call.args.iter().any(|a| a == "new body"))
    );
}

#[test]
fn fake_issue_injected_failures() {
    let forge = FakeForge::default();
    let opts = CallOptions::default();
    forge.label_ensure(&opts, &repo(), "alert").unwrap();
    for error in [
        ForgeError::Offline,
        ForgeError::NotFound,
        ForgeError::Denied,
        ForgeError::RateLimited { resets_at: Some(5) },
    ] {
        forge.inject_issue_failure(error.clone());
        assert_eq!(
            forge
                .issue_open(&opts, &repo(), &issue_request("t", &["alert"]))
                .unwrap_err(),
            error
        );
    }
    assert!(forge.issues(&repo()).is_empty());
    forge.refuse_assignee(&repo(), "ghost");
    let mut request = issue_request("t", &["alert"]);
    request.assignees = strs(&["ghost"]);
    assert_eq!(
        forge.issue_open(&opts, &repo(), &request).unwrap_err(),
        ForgeError::Other("could not assign user: 'ghost' not found".into())
    );
    assert_eq!(
        forge
            .issue_open(&opts, &repo(), &issue_request("t", &["missing"]))
            .unwrap_err(),
        ForgeError::NotFound
    );
    request.assignees = strs(&["me"]);
    assert_eq!(
        forge
            .issue_open(&opts, &repo(), &request)
            .unwrap()
            .assignees,
        strs(&["me"])
    );
}

#[test]
fn fake_missing_label_fails_open_until_ensured() {
    let forge = FakeForge::default();
    let opts = CallOptions::default();
    let request = issue_request("t", &["alert"]);
    assert_eq!(
        forge.issue_open(&opts, &repo(), &request).unwrap_err(),
        ForgeError::NotFound
    );
    forge.label_ensure(&opts, &repo(), "alert").unwrap();
    assert!(forge.issue_open(&opts, &repo(), &request).is_ok());
}

#[test]
fn fake_token_probe_classification() {
    let forge = FakeForge::default();
    let opts = CallOptions::default();
    assert!(forge.token_probe(&opts, &repo()).is_err());
    let issues_only = TokenScope {
        issues: true,
        ..TokenScope::default()
    };
    forge.set_token_scope(&repo(), issues_only);
    let scope = forge.token_probe(&opts, &repo()).unwrap();
    assert!(scope.usable() && !scope.broader());
    forge.inject_issue_failure(ForgeError::Forbidden);
    assert_eq!(
        forge.token_probe(&opts, &repo()).unwrap_err(),
        ForgeError::Forbidden
    );
}

#[test]
fn token_scope_broader() {
    let base = TokenScope {
        issues: true,
        ..TokenScope::default()
    };
    assert!(!base.broader());
    let cases = [
        TokenScope {
            contents_write: true,
            ..base.clone()
        },
        TokenScope {
            secrets_read: true,
            ..base.clone()
        },
        TokenScope {
            administration: true,
            ..base.clone()
        },
        TokenScope {
            unknown: true,
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["repo"]),
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["gist", "public_repo"]),
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["workflow"]),
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["admin:org"]),
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["delete_repo"]),
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["gist"]),
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["read:user", "write:packages"]),
            ..base.clone()
        },
        TokenScope {
            classic_scopes: strs(&["a-scope-github-adds-later"]),
            ..base
        },
    ];
    for case in cases {
        assert!(case.broader(), "{case:?}");
    }
    let harmless = TokenScope {
        classic_scopes: strs(&["read:user", "user:email"]),
        ..base
    };
    assert!(!harmless.broader());
    assert!(!TokenScope::default().usable());
}

fn answers(
    ref_create: crate::gh::ProbeAnswer,
    secrets_key: crate::gh::ProbeAnswer,
    hooks: crate::gh::ProbeAnswer,
    issues: crate::gh::ProbeAnswer,
) -> crate::gh::ProbeAnswers {
    crate::gh::ProbeAnswers {
        scopes: crate::gh::ProbeAnswer::Allowed,
        classic_scopes: Vec::new(),
        ref_create,
        secrets_key,
        hooks,
        issues,
    }
}

#[test]
fn probe_answer_sorting() {
    use crate::gh::{ProbeAnswer, probe_answer};
    assert_eq!(probe_answer(Ok(String::new())), Ok(ProbeAnswer::Allowed));
    assert_eq!(
        probe_answer(Err(ForgeError::Forbidden)),
        Ok(ProbeAnswer::Missing)
    );
    assert_eq!(
        probe_answer(Err(ForgeError::NotFound)),
        Ok(ProbeAnswer::Missing)
    );
    assert_eq!(
        probe_answer(Err(ForgeError::Other(
            "gh: Validation Failed (HTTP 422)".into()
        ))),
        Ok(ProbeAnswer::Validation)
    );
    assert_eq!(
        probe_answer(Err(ForgeError::Other("HTTP 500".into()))),
        Ok(ProbeAnswer::Unknown)
    );
    assert_eq!(
        probe_answer(Err(ForgeError::Other(
            "request 4221 failed (HTTP 500)".into()
        ))),
        Ok(ProbeAnswer::Unknown)
    );
    assert_eq!(
        probe_answer(Err(ForgeError::Offline)),
        Err(ForgeError::Offline)
    );
    assert_eq!(
        probe_answer(Err(ForgeError::Denied)),
        Err(ForgeError::Denied)
    );
}

#[test]
fn issue_from_request_uses_printed_url() {
    let request = IssueRequest {
        title: "T".into(),
        body: "B".into(),
        labels: strs(&["a"]),
        assignees: strs(&["me"]),
    };
    let info = crate::gh::issue_from_request(
        12,
        "Creating issue\nhttps://github.com/acme/widgets/issues/12\n",
        &request,
    );
    assert_eq!(info.number, 12);
    assert_eq!(info.url, "https://github.com/acme/widgets/issues/12");
    assert_eq!(info.title, "T");
    assert_eq!(info.labels, strs(&["a"]));
    assert_eq!(info.state, IssueState::Open);
    assert!(info.created_at.is_empty());
}

#[test]
fn probe_scope_from_answers() {
    use crate::gh::{ProbeAnswer::*, scope_from_answers};
    let scope = scope_from_answers(answers(Missing, Missing, Missing, Allowed));
    assert!(scope.usable() && !scope.broader());
    let scope = scope_from_answers(answers(Validation, Missing, Missing, Allowed));
    assert!(scope.contents_write && scope.broader());
    let scope = scope_from_answers(answers(Missing, Allowed, Missing, Allowed));
    assert!(scope.secrets_read && scope.broader());
    let scope = scope_from_answers(answers(Missing, Missing, Allowed, Allowed));
    assert!(scope.administration && scope.broader());
    let scope = scope_from_answers(answers(Missing, Missing, Unknown, Allowed));
    assert!(scope.unknown && scope.broader());
    let scope = scope_from_answers(answers(Missing, Validation, Missing, Allowed));
    assert!(scope.unknown && scope.broader());
    let mut classic = answers(Missing, Missing, Missing, Allowed);
    classic.classic_scopes = strs(&["repo"]);
    let scope = scope_from_answers(classic);
    assert!(scope.broader() && !scope.unknown);
    let scope = scope_from_answers(answers(Missing, Missing, Missing, Missing));
    assert!(!scope.usable());
}

#[test]
fn scopes_header_parsing() {
    use crate::gh::scopes_from_headers;
    let out = "HTTP/2.0 200 OK\nX-Oauth-Scopes: repo, gist\nContent-Type: x\n\n{\"a\":\"X-OAuth-Scopes: nope\"}";
    assert_eq!(scopes_from_headers(out), strs(&["repo", "gist"]));
    assert!(scopes_from_headers("HTTP/2.0 200 OK\n\n{}").is_empty());
    assert!(scopes_from_headers("HTTP/2.0 200 OK\nX-OAuth-Scopes: \n\n").is_empty());
}

#[test]
fn gh_forge_token_probe_with_script() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
case "$*" in
  "api -i repos/acme/widgets") printf 'HTTP/2.0 200 OK\nX-OAuth-Scopes: gist\n\n{}'; exit 0;;
  *git/refs*) cat >/dev/null; echo "gh: Validation Failed (HTTP 422)" >&2; exit 1;;
  *public-key*|*hooks*) echo "gh: Not Found (HTTP 404)" >&2; exit 1;;
  *issues*) echo '[]'; exit 0;;
esac
echo "unexpected $*" >&2; exit 2
"#;
    let forge = script_forge(&dir, script, Duration::from_secs(10));
    let scope = forge.token_probe(&CallOptions::default(), &repo()).unwrap();
    assert!(scope.issues && scope.contents_write && !scope.secrets_read);
    assert_eq!(scope.classic_scopes, strs(&["gist"]));
    assert!(scope.broader());
}

#[test]
fn gh_forge_issue_open_sends_body_on_stdin() {
    let dir = tempfile::tempdir().unwrap();
    let script = r#"
case "$1 $2" in
  "issue create") body=$(cat); echo "https://github.com/acme/widgets/issues/7"; test "$body" = "the body" || exit 3;;
  "issue view") echo '{"number":7,"url":"u","title":"T","body":"the body","state":"OPEN","labels":[{"name":"alert"}],"assignees":[{"login":"me"}],"createdAt":"2026-01-01T00:00:00Z"}';;
  *) exit 2;;
esac
"#;
    let forge = script_forge(&dir, script, Duration::from_secs(10));
    let issue = forge
        .issue_open(
            &CallOptions::default(),
            &repo(),
            &IssueRequest {
                title: "T".into(),
                body: "the body".into(),
                labels: strs(&["alert"]),
                assignees: strs(&["me"]),
            },
        )
        .unwrap();
    assert_eq!(issue.number, 7);
    assert_eq!(issue.state, IssueState::Open);
    assert_eq!(issue.labels, strs(&["alert"]));
    assert_eq!(issue.assignees, strs(&["me"]));
}

fn cache(id: u64, key: &str, size: u64) -> CacheEntry {
    CacheEntry {
        id,
        key: key.into(),
        git_ref: "refs/heads/main".into(),
        size_in_bytes: size,
        created_at: "2026-12-17T10:00:00Z".into(),
        last_accessed_at: "2026-12-18T10:00:00Z".into(),
    }
}

#[test]
fn cache_args_exact() {
    assert_eq!(
        caches_list_args(&repo(), "", 1),
        strs(&[
            "api",
            "repos/acme/widgets/actions/caches?per_page=100&page=1"
        ])
    );
    assert_eq!(
        caches_list_args(&repo(), "cargo target-", 3),
        strs(&[
            "api",
            "repos/acme/widgets/actions/caches?per_page=100&page=3&key=cargo%20target-"
        ])
    );
    assert_eq!(
        cache_delete_args(&repo(), 42),
        strs(&[
            "api",
            "-X",
            "DELETE",
            "repos/acme/widgets/actions/caches/42"
        ])
    );
    assert_eq!(
        cache_usage_args(&repo()),
        strs(&["api", "repos/acme/widgets/actions/cache/usage"])
    );
}

#[test]
fn gh_forge_parses_caches_usage_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CallOptions::default();
    let list = r#"{"total_count":2,"actions_caches":[
        {"id":1,"ref":"refs/heads/main","key":"deps-a","version":"v1",
         "last_accessed_at":"2026-12-18T10:00:00Z","created_at":"2026-12-17T10:00:00Z",
         "size_in_bytes":1024},
        {"id":2,"ref":"refs/pull/5/merge","key":"other","version":"v1",
         "last_accessed_at":"2026-12-19T10:00:00Z","created_at":"2026-12-17T11:00:00Z",
         "size_in_bytes":7}]}"#;
    let forge = script_forge(
        &dir,
        &format!("cat <<'EOF'\n{list}\nEOF\n"),
        Duration::from_secs(20),
    );
    // The client-side prefix filter drops entries the server let through.
    assert_eq!(
        forge.caches_list(&opts, &repo(), "deps-").unwrap(),
        vec![CacheEntry {
            id: 1,
            key: "deps-a".into(),
            git_ref: "refs/heads/main".into(),
            size_in_bytes: 1024,
            created_at: "2026-12-17T10:00:00Z".into(),
            last_accessed_at: "2026-12-18T10:00:00Z".into(),
        }]
    );
    assert_eq!(forge.caches_list(&opts, &repo(), "").unwrap().len(), 2);

    let usage = r#"{"full_name":"acme/widgets","active_caches_size_in_bytes":2048,"active_caches_count":3}"#;
    let forge = script_forge(
        &dir,
        &format!("cat <<'EOF'\n{usage}\nEOF\n"),
        Duration::from_secs(20),
    );
    assert_eq!(
        forge.cache_usage(&opts, &repo()).unwrap(),
        CacheUsage {
            active_caches_count: 3,
            active_caches_size_in_bytes: 2048
        }
    );

    let forge = script_forge(&dir, "exit 0\n", Duration::from_secs(20));
    assert_eq!(forge.cache_delete(&opts, &repo(), 1), Ok(()));
    let forge = script_forge(
        &dir,
        "echo 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
        Duration::from_secs(20),
    );
    assert_eq!(
        forge.cache_delete(&opts, &repo(), 99),
        Err(ForgeError::NotFound)
    );
}

#[test]
fn gh_forge_lists_caches_until_a_short_page() {
    let dir = tempfile::tempdir().unwrap();
    // $2 is the request path; page 1 is full (100 entries), page 2 has one.
    let body = r#"
entry() { printf '{"id":%s,"ref":"r","key":"k-%s","size_in_bytes":1}' "$1" "$1"; }
case "$2" in
*'&page=1&'*)
  printf '{"total_count":101,"actions_caches":['
  i=1
  while [ $i -le 100 ]; do
    [ $i -gt 1 ] && printf ','
    entry $i
    i=$((i+1))
  done
  printf ']}'
  ;;
*'&page=2&'*) printf '{"total_count":101,"actions_caches":['; entry 101; printf ']}' ;;
*) echo "unexpected $2" >&2; exit 1 ;;
esac
"#;
    let forge = script_forge(&dir, body, Duration::from_secs(20));
    let all = forge
        .caches_list(&CallOptions::default(), &repo(), "k-")
        .unwrap();
    assert_eq!(all.len(), 101);
    assert_eq!(all[100].id, 101);
    assert_eq!(all[0].created_at, "");
}

#[test]
fn file_view_keeps_the_sha_of_a_file_over_one_megabyte() {
    let dir = tempfile::tempdir().unwrap();
    // The contents API answers a 1 to 100 MB file with empty content and encoding "none".
    let json = r#"{"name":"big.json","path":"big.json","sha":"abc123def456","size":5242880,
        "type":"file","content":"","encoding":"none"}"#;
    let forge = script_forge(
        &dir,
        &format!("cat <<'EOF'\n{json}\nEOF\n"),
        Duration::from_secs(20),
    );
    let file = forge
        .file_view(&CallOptions::default(), &repo(), "big.json", "main")
        .unwrap();
    assert_eq!(file.sha, "abc123def456");
    assert_eq!(file.text, "");
    // A response with no content field at all still keeps the sha.
    let forge = script_forge(
        &dir,
        "echo '{\"sha\":\"abc123def456\",\"encoding\":\"none\"}'\n",
        Duration::from_secs(20),
    );
    let file = forge
        .file_view(&CallOptions::default(), &repo(), "big.json", "main")
        .unwrap();
    assert_eq!(file.sha, "abc123def456");
}

#[test]
fn fake_caches_list_by_prefix_across_pages_delete_usage_and_fail_once() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.set_cache_page_size(2);
    for (id, key, size) in [
        (1, "deps-a", 10),
        (2, "other", 20),
        (3, "deps-b", 30),
        (4, "deps-c", 40),
        (5, "deps-d", 50),
    ] {
        fake.seed_cache(cache(id, key, size));
    }
    let listed = fake.caches_list(&opts, &repo(), "deps-").unwrap();
    assert_eq!(
        listed.iter().map(|entry| entry.id).collect::<Vec<_>>(),
        [1, 3, 4, 5]
    );
    // Four matches at two per page: two full pages and an empty third.
    let pages: Vec<String> = fake
        .calls()
        .iter()
        .filter(|call| call.method == "caches_list")
        .map(|call| call.args[2].clone())
        .collect();
    assert_eq!(pages, ["1", "2", "3"]);
    assert_eq!(fake.caches_list(&opts, &repo(), "").unwrap().len(), 5);

    assert_eq!(
        fake.cache_usage(&opts, &repo()).unwrap(),
        CacheUsage {
            active_caches_count: 5,
            active_caches_size_in_bytes: 150
        }
    );
    assert_eq!(fake.cache_delete(&opts, &repo(), 2), Ok(()));
    assert_eq!(
        fake.cache_delete(&opts, &repo(), 2),
        Err(ForgeError::NotFound)
    );
    assert_eq!(
        fake.cache_usage(&opts, &repo()).unwrap(),
        CacheUsage {
            active_caches_count: 4,
            active_caches_size_in_bytes: 130
        }
    );

    for method in ["caches_list", "cache_delete", "cache_usage"] {
        fake.fail_once(method, ForgeError::Offline);
    }
    assert_eq!(
        fake.caches_list(&opts, &repo(), ""),
        Err(ForgeError::Offline)
    );
    assert_eq!(fake.caches_list(&opts, &repo(), "").unwrap().len(), 4);
    assert_eq!(
        fake.cache_delete(&opts, &repo(), 1),
        Err(ForgeError::Offline)
    );
    assert_eq!(fake.cache_delete(&opts, &repo(), 1), Ok(()));
    assert_eq!(fake.cache_usage(&opts, &repo()), Err(ForgeError::Offline));
    assert_eq!(
        fake.cache_usage(&opts, &repo())
            .unwrap()
            .active_caches_count,
        3
    );
}

#[test]
fn cache_methods_default_to_unsupported() {
    struct Bare;
    impl Forge for Bare {
        fn pr_open(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &PrRequest,
        ) -> Result<PrInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn pr_find(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
        ) -> Result<Option<PrInfo>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn pr_view(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<PrInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_dispatch(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: &str,
            _: &[(String, String)],
        ) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_enable(&self, _: &CallOptions, _: &RepoRef, _: &str) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_disable(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
        ) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn workflow_view(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
        ) -> Result<WorkflowInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn runs_list(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: u32,
        ) -> Result<Vec<RunInfo>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn run_view(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<RunInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn run_cancel(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn run_jobs(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: u64,
        ) -> Result<Vec<JobInfo>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn secret_names(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &SecretScope,
        ) -> Result<Vec<String>, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn environment_put(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: &str,
            _: &str,
        ) -> Result<(), ForgeError> {
            Err(ForgeError::Offline)
        }
        fn repo_view(&self, _: &CallOptions, _: &RepoRef) -> Result<RepoInfo, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn owner_is_user(&self, _: &CallOptions, _: &str) -> Result<bool, ForgeError> {
            Err(ForgeError::Offline)
        }
        fn file_view(
            &self,
            _: &CallOptions,
            _: &RepoRef,
            _: &str,
            _: &str,
        ) -> Result<FileContent, ForgeError> {
            Err(ForgeError::Offline)
        }
    }
    let opts = CallOptions::default();
    assert_eq!(
        Bare.caches_list(&opts, &repo(), "k").unwrap_err(),
        ForgeError::Unsupported
    );
    assert_eq!(
        Bare.cache_delete(&opts, &repo(), 1).unwrap_err(),
        ForgeError::Unsupported
    );
    assert_eq!(
        Bare.cache_usage(&opts, &repo()).unwrap_err(),
        ForgeError::Unsupported
    );
    assert_eq!(
        Bare.tree(&opts, &repo(), "main").unwrap_err(),
        ForgeError::Unsupported
    );
}

#[test]
fn tree_args_read_the_whole_tree_of_a_ref_in_one_call() {
    assert_eq!(
        tree_args(&repo(), "release/1 x"),
        strs(&[
            "api",
            "repos/acme/widgets/git/trees/release/1%20x?recursive=1"
        ])
    );
}

/// A recursive tree as the provider answers it: folders, a submodule and files.
const TREE_JSON: &str = r#"{"sha":"t0","url":"u","tree":[
    {"path":"crates","mode":"040000","type":"tree","sha":"t1"},
    {"path":"crates/a.rs","mode":"100644","type":"blob","sha":"b1","size":3},
    {"path":"crates/deep/b.rs","mode":"100755","type":"blob","sha":"b2","size":4},
    {"path":"vendor/lib","mode":"160000","type":"commit","sha":"c1"},
    {"path":"README.md","mode":"100644","type":"blob","sha":"b3","size":5}
],"truncated":false}"#;

#[test]
fn gh_tree_keeps_the_blobs_with_their_shas() {
    let blobs = gh::tree_from_json(TREE_JSON, &repo(), "main").unwrap();
    let pairs: Vec<(&str, &str)> = blobs
        .iter()
        .map(|blob| (blob.path.as_str(), blob.sha.as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("crates/a.rs", "b1"),
            ("crates/deep/b.rs", "b2"),
            ("README.md", "b3")
        ]
    );
    // Through the program: the request names the tree of the ref, recursively.
    let dir = tempfile::tempdir().unwrap();
    let body = format!(
        "case \"$2\" in\n'repos/acme/widgets/git/trees/main?recursive=1') cat <<'EOF'\n{TREE_JSON}\nEOF\n;;\n*) echo \"unexpected $2\" >&2; exit 1 ;;\nesac\n"
    );
    let forge = script_forge(&dir, &body, Duration::from_secs(20));
    assert_eq!(
        forge
            .tree(&CallOptions::default(), &repo(), "main")
            .unwrap(),
        blobs
    );
}

#[test]
fn gh_tree_refuses_a_truncated_tree_and_names_it() {
    let json = r#"{"sha":"t0","tree":[{"path":"a","type":"blob","sha":"b1"}],"truncated":true}"#;
    let error = gh::tree_from_json(json, &repo(), "main").unwrap_err();
    assert_eq!(error, truncated_tree_error(&repo(), "main"));
    assert!(error.to_string().contains("truncated"), "{error}");
    assert!(
        gh::tree_from_json("not json", &repo(), "main")
            .unwrap_err()
            .to_string()
            .contains("unexpected gh output")
    );
    let dir = tempfile::tempdir().unwrap();
    let forge = script_forge(
        &dir,
        "echo 'gh: Not Found (HTTP 404)' >&2\nexit 1\n",
        Duration::from_secs(20),
    );
    assert_eq!(
        forge.tree(&CallOptions::default(), &repo(), "main"),
        Err(ForgeError::NotFound)
    );
}

#[test]
fn fake_tree_records_the_call_and_fails_once_or_as_truncated() {
    let fake = FakeForge::new();
    let blobs = vec![TreeBlob {
        path: "a/b".into(),
        sha: "s1".into(),
    }];
    fake.set_tree(blobs.clone());
    let with_token = CallOptions::with_token(Token::new("t0ken-value".to_string()));
    assert_eq!(fake.tree(&with_token, &repo(), "trunk").unwrap(), blobs);
    fake.fail_once("tree", ForgeError::Offline);
    assert_eq!(
        fake.tree(&CallOptions::default(), &repo(), "trunk"),
        Err(ForgeError::Offline)
    );
    assert_eq!(fake.tree(&with_token, &repo(), "trunk").unwrap(), blobs);
    fake.set_tree_truncated(true);
    assert_eq!(
        fake.tree(&with_token, &repo(), "trunk"),
        Err(truncated_tree_error(&repo(), "trunk"))
    );
    let calls = fake.calls();
    assert_eq!(calls.len(), 4);
    assert!(
        calls
            .iter()
            .all(|call| call.method == "tree" && call.args == ["acme/widgets", "trunk"])
    );
    assert_eq!(
        calls.iter().map(|call| call.had_token).collect::<Vec<_>>(),
        [true, false, true, true]
    );
    assert!(!format!("{calls:?}").contains("t0ken-value"));
}

#[test]
fn fake_records_the_options_of_every_call_and_keeps_the_token_out_of_debug() {
    let fake = FakeForge::new();
    fake.set_tree(Vec::new());
    fake.push_pr_find(Ok(None));
    let with_token = CallOptions::with_token(Token::new("t0ken-value".to_string()));
    fake.tree(&with_token, &repo(), "trunk").unwrap();
    fake.pr_find(&CallOptions::default(), &repo(), "topic")
        .unwrap();

    let recorded = fake.recorded();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].call.method, "tree");
    assert_eq!(
        recorded[0].options.token.as_ref().map(Token::expose),
        Some("t0ken-value")
    );
    assert_eq!(recorded[1].call.method, "pr_find");
    assert_eq!(recorded[1].options.token, None);
    assert_eq!(
        recorded.iter().map(|r| r.call.clone()).collect::<Vec<_>>(),
        fake.calls()
    );
    assert!(!format!("{:?}", recorded[0].options).contains("t0ken-value"));
    assert!(!format!("{recorded:?}").contains("t0ken-value"));
}

#[test]
fn fake_fail_nth_fails_exactly_the_nth_call_of_a_method() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.default_pr_find(Ok(None));
    fake.default_repo_view(Err(ForgeError::NotFound));
    fake.fail_nth("pr_find", 3, ForgeError::Offline);
    fake.fail_nth("repo_view", 2, ForgeError::Unsupported);

    let pr_finds: Vec<_> = (0..5)
        .map(|_| fake.pr_find(&opts, &repo(), "topic"))
        .collect();
    assert_eq!(
        pr_finds,
        [
            Ok(None),
            Ok(None),
            Err(ForgeError::Offline),
            Ok(None),
            Ok(None)
        ]
    );
    // Another method's calls do not move the count of `repo_view`.
    let repo_views: Vec<_> = (0..3).map(|_| fake.repo_view(&opts, &repo())).collect();
    assert_eq!(
        repo_views,
        [
            Err(ForgeError::NotFound),
            Err(ForgeError::Unsupported),
            Err(ForgeError::NotFound)
        ]
    );
}

#[test]
fn fake_fail_nth_covers_issue_methods_and_leaves_scripted_answers_for_later() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.fail_nth("pr_view", 2, ForgeError::Offline);
    fake.push_pr_view(Ok(pr(7)));
    assert_eq!(fake.pr_view(&opts, &repo(), 7), Ok(pr(7)));
    assert_eq!(fake.pr_view(&opts, &repo(), 7), Err(ForgeError::Offline));
    // The failed call did not use up an answer: the queue is empty only now.
    fake.push_pr_view(Ok(pr(8)));
    assert_eq!(fake.pr_view(&opts, &repo(), 8), Ok(pr(8)));

    fake.fail_nth("label_ensure", 2, ForgeError::Offline);
    assert_eq!(fake.label_ensure(&opts, &repo(), "a"), Ok(()));
    assert_eq!(
        fake.label_ensure(&opts, &repo(), "b"),
        Err(ForgeError::Offline)
    );
    assert_eq!(fake.label_ensure(&opts, &repo(), "c"), Ok(()));
    assert_eq!(fake.labels(&repo()), ["a", "c"]);
}

const LIST_DIR_REPO_JSON: &str = r#"{"default_branch":"main","visibility":"public","private":false,"allow_merge_commit":true,"allow_squash_merge":true,"allow_rebase_merge":true}"#;

/// A scripted `gh` that answers the folder listing with `listing` and the repository read with
/// `repository` (each a shell snippet).
fn list_dir_forge(dir: &tempfile::TempDir, listing: &str, repository: &str) -> GhForge {
    script_forge(
        dir,
        &format!("case \"$2\" in\n  */contents/*) {listing};;\n  *) {repository};;\nesac\n"),
        Duration::from_secs(20),
    )
}

#[test]
fn list_dir_args_exact() {
    assert_eq!(
        list_dir_args(&repo(), "a/b"),
        strs(&["api", "repos/acme/widgets/contents/a/b", "--jq", ".[].path"])
    );
}

#[test]
fn list_dir_gives_the_paths_and_an_empty_folder_is_some() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CallOptions::default();
    let forge = list_dir_forge(&dir, "printf 'a/x\\n\\n a/y \\n'", "exit 9");
    assert_eq!(
        forge.list_dir(&opts, &repo(), "a"),
        Ok(Some(strs(&["a/x", "a/y"])))
    );
    let empty = list_dir_forge(&dir, "exit 0", "exit 9");
    assert_eq!(empty.list_dir(&opts, &repo(), "a"), Ok(Some(Vec::new())));
}

#[test]
fn list_dir_404_is_none_only_when_the_repository_is_readable() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CallOptions::default();
    let readable = list_dir_forge(
        &dir,
        "echo 'gh: Not Found (HTTP 404)' >&2; exit 1",
        &format!("echo '{LIST_DIR_REPO_JSON}'"),
    );
    assert_eq!(readable.list_dir(&opts, &repo(), "a"), Ok(None));

    let unreadable = list_dir_forge(
        &dir,
        "echo 'gh: Not Found (HTTP 404)' >&2; exit 1",
        "echo 'gh: Not Found (HTTP 404)' >&2; exit 1",
    );
    assert_eq!(
        unreadable.list_dir(&opts, &repo(), "a"),
        Err(ForgeError::Other(
            "gh: Not Found (HTTP 404); and the repository: not found".into()
        ))
    );
}

#[test]
fn list_dir_other_failures_are_errors_never_classified() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CallOptions::default();
    for (stderr, expected) in [
        ("gh: boom", "gh: boom"),
        (
            "gh: API rate limit exceeded (HTTP 403)",
            "gh: API rate limit exceeded (HTTP 403)",
        ),
    ] {
        let forge = list_dir_forge(&dir, &format!("echo '{stderr}' >&2; exit 1"), "exit 9");
        assert_eq!(
            forge.list_dir(&opts, &repo(), "a"),
            Err(ForgeError::Other(expected.into()))
        );
    }
    let silent = list_dir_forge(&dir, "exit 3", "exit 9");
    assert!(matches!(
        silent.list_dir(&opts, &repo(), "a"),
        Err(ForgeError::Other(text)) if text.starts_with("gh exited with")
    ));
}

#[test]
fn list_dir_uses_only_the_call_token_and_redacts_it_everywhere() {
    let dir = tempfile::tempdir().unwrap();
    let with = CallOptions::with_token(Token::new("tok-xyz"));
    let env = list_dir_forge(
        &dir,
        "printf '[%s][%s]\\n' \"$GH_TOKEN\" \"$GITHUB_TOKEN\"",
        "exit 9",
    );
    assert_eq!(
        env.list_dir(&with, &repo(), "a"),
        Ok(Some(strs(&["[<redacted>][]"])))
    );
    assert_eq!(
        env.list_dir(&CallOptions::default(), &repo(), "a"),
        Ok(Some(strs(&["[][]"])))
    );

    let plain = list_dir_forge(&dir, "echo \"boom $GH_TOKEN\" >&2; exit 1", "exit 9");
    assert_eq!(
        plain.list_dir(&with, &repo(), "a"),
        Err(ForgeError::Other("boom <redacted>".into()))
    );
    let combined = list_dir_forge(
        &dir,
        "echo \"gh: Not Found (HTTP 404) $GH_TOKEN\" >&2; exit 1",
        "echo \"bad $GH_TOKEN\" >&2; exit 1",
    );
    let Err(ForgeError::Other(text)) = combined.list_dir(&with, &repo(), "a") else {
        panic!("expected an error");
    };
    assert!(!text.contains("tok-xyz"), "{text}");
    assert!(text.contains("<redacted>"), "{text}");
}

fn pr_request(head: &str, base: &str) -> PrRequest {
    PrRequest {
        title: "Add x".into(),
        body: "body".into(),
        head: head.into(),
        base: base.into(),
        draft: false,
    }
}

#[test]
fn store_seeded_file_view_reads_the_stored_file() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.put_file(&repo(), "main", "a/b.txt", "hello");
    let file = fake.file_view(&opts, &repo(), "a/b.txt", "main").unwrap();
    assert_eq!(file.text, "hello");
    assert_eq!(fake.file(&repo(), "main", "a/b.txt"), Some(file.clone()));
    fake.put_file(&repo(), "main", "c.txt", "hello");
    assert_eq!(fake.file(&repo(), "main", "c.txt").unwrap().sha, file.sha);
    assert_eq!(
        fake.file_view(&opts, &repo(), "missing", "main"),
        Err(ForgeError::NotFound)
    );
    assert_eq!(
        fake.file_view(&opts, &repo(), "a/b.txt", "other"),
        Err(ForgeError::NotFound)
    );
    // Reading through `file` records no call.
    assert_eq!(fake.calls().len(), 3);
}

#[test]
fn store_remove_file_makes_file_view_not_found() {
    let fake = FakeForge::new();
    fake.put_file(&repo(), "main", "a.txt", "x");
    fake.remove_file(&repo(), "main", "a.txt");
    assert_eq!(fake.file(&repo(), "main", "a.txt"), None);
    assert_eq!(
        fake.file_view(&CallOptions::default(), &repo(), "a.txt", "main"),
        Err(ForgeError::NotFound)
    );
}

#[test]
fn store_seeded_repo_view_answers_default_branch_and_settings() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.seed(&repo());
    let info = fake.repo_view(&opts, &repo()).unwrap();
    assert_eq!(info.default_branch, "main");
    assert_eq!(info.visibility, "public");
    assert!(!info.private);
    assert!(info.allow_merge_commit && info.allow_squash_merge && info.allow_rebase_merge);
    fake.set_default_branch(&repo(), "trunk");
    assert_eq!(
        fake.repo_view(&opts, &repo()).unwrap().default_branch,
        "trunk"
    );
}

#[test]
fn store_pr_open_find_view_and_merge() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.put_file(&repo(), "main", "keep.txt", "base");
    fake.put_file(&repo(), "main", "both.txt", "old");
    fake.put_file(&repo(), "topic", "both.txt", "new");
    fake.put_file(&repo(), "topic", "added.txt", "added");
    assert_eq!(fake.pr_find(&opts, &repo(), "topic").unwrap(), None);
    let first = fake
        .pr_open(&opts, &repo(), &pr_request("topic", "main"))
        .unwrap();
    assert_eq!(first.number, 1);
    assert_eq!(first.url, "https://github.com/acme/widgets/pull/1");
    assert_eq!(first.state, PrState::Open);
    assert_eq!(first.head_branch, "topic");
    assert_eq!(first.base_branch, "main");
    assert_eq!(first.merge_commit, None);
    let second = fake
        .pr_open(&opts, &repo(), &pr_request("other", "main"))
        .unwrap();
    assert_eq!(second.number, 2);
    assert_eq!(fake.pr_find(&opts, &repo(), "topic").unwrap(), Some(first));
    assert_eq!(fake.pr_view(&opts, &repo(), 9), Err(ForgeError::NotFound));

    let calls_before = fake.calls().len();
    let merged = fake.merge_pr(&repo(), 1).unwrap();
    assert_eq!(fake.calls().len(), calls_before);
    assert_eq!(merged.state, PrState::Merged);
    assert!(merged.merge_commit.is_some());
    assert_eq!(fake.pr_view(&opts, &repo(), 1).unwrap(), merged);
    let text = |path: &str| fake.file(&repo(), "main", path).map(|file| file.text);
    assert_eq!(text("both.txt").as_deref(), Some("new"));
    assert_eq!(text("added.txt").as_deref(), Some("added"));
    assert_eq!(text("keep.txt").as_deref(), Some("base"));
    assert!(fake.merge_pr(&repo(), 1).is_err());
    assert_eq!(fake.merge_pr(&repo(), 7), Err(ForgeError::NotFound));
}

#[test]
fn store_unseeded_repository_stays_scripted() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    assert_eq!(
        fake.repo_view(&opts, &repo()),
        Err(ForgeError::Other("unscripted repo_view".into()))
    );
    assert_eq!(
        fake.file_view(&opts, &repo(), "a", "main"),
        Err(ForgeError::Other("unscripted file_view".into()))
    );
    assert_eq!(
        fake.list_dir(&opts, &repo(), "a"),
        Err(ForgeError::Other("unscripted list_dir".into()))
    );
    fake.push_pr_view(Ok(pr(5)));
    assert_eq!(fake.pr_view(&opts, &repo(), 1).unwrap().number, 5);
    assert_eq!(fake.merge_pr(&repo(), 1), Err(ForgeError::NotFound));
    // Another repository is unaffected by seeding this one.
    let other = RepoRef::parse("acme/other").unwrap();
    fake.seed(&other);
    assert_eq!(
        fake.repo_view(&opts, &repo()),
        Err(ForgeError::Other("unscripted repo_view".into()))
    );
}

#[test]
fn store_failures_win_and_consume_nothing() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.seed(&repo());
    fake.push_pr_open(Ok(pr(40)));
    fake.fail_once("pr_open", ForgeError::Other("boom".into()));
    assert_eq!(
        fake.pr_open(&opts, &repo(), &pr_request("topic", "main")),
        Err(ForgeError::Other("boom".into()))
    );
    // The queued answer is still there, and the failed call stored no pull request.
    assert_eq!(
        fake.pr_open(&opts, &repo(), &pr_request("topic", "main"))
            .unwrap()
            .number,
        40
    );
    let stored = fake
        .pr_open(&opts, &repo(), &pr_request("topic", "main"))
        .unwrap();
    assert_eq!(stored.number, 1);
    fake.fail_once("file_view", ForgeError::Other("down".into()));
    fake.put_file(&repo(), "main", "a", "x");
    assert_eq!(
        fake.file_view(&opts, &repo(), "a", "main"),
        Err(ForgeError::Other("down".into()))
    );
    assert!(fake.file_view(&opts, &repo(), "a", "main").is_ok());
}

#[test]
fn store_queue_wins_then_store_then_default() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.put_file(&repo(), "main", "a", "stored");
    fake.default_file_view(Ok(FileContent {
        text: "default".into(),
        sha: "d".into(),
    }));
    fake.push_file_view(Ok(FileContent {
        text: "queued".into(),
        sha: "q".into(),
    }));
    let text = |fake: &FakeForge, path: &str| {
        fake.file_view(&opts, &repo(), path, "main")
            .map(|file| file.text)
    };
    assert_eq!(text(&fake, "a").unwrap(), "queued");
    assert_eq!(text(&fake, "a").unwrap(), "stored");
    // The store answers NotFound for a seeded repository; the default is for unseeded ones.
    assert_eq!(text(&fake, "b"), Err(ForgeError::NotFound));
    let other = RepoRef::parse("acme/other").unwrap();
    assert_eq!(
        fake.file_view(&opts, &other, "a", "main").unwrap().text,
        "default"
    );
}

#[test]
fn store_list_dir_present_empty_and_missing_folders() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.put_file(&repo(), "main", "dir/b.txt", "1");
    fake.put_file(&repo(), "main", "dir/a.txt", "2");
    fake.put_file(&repo(), "main", "dir/sub/c.txt", "3");
    fake.put_file(&repo(), "main", "dirty/x.txt", "4");
    fake.put_file(&repo(), "main", "gone/y.txt", "5");
    fake.put_file(&repo(), "side", "onside/z.txt", "6");
    fake.remove_file(&repo(), "main", "gone/y.txt");
    assert_eq!(
        fake.list_dir(&opts, &repo(), "dir").unwrap(),
        Some(strs(&["dir/a.txt", "dir/b.txt", "dir/sub"]))
    );
    assert_eq!(
        fake.list_dir(&opts, &repo(), "dir/sub").unwrap(),
        Some(strs(&["dir/sub/c.txt"]))
    );
    assert_eq!(
        fake.list_dir(&opts, &repo(), "").unwrap(),
        Some(strs(&["dir", "dirty"]))
    );
    // A folder whose files were all removed is missing: git has no empty folders.
    assert_eq!(fake.list_dir(&opts, &repo(), "gone").unwrap(), None);
    assert_eq!(fake.list_dir(&opts, &repo(), "nowhere").unwrap(), None);
    // Only the default branch is listed.
    assert_eq!(fake.list_dir(&opts, &repo(), "onside").unwrap(), None);
    fake.push_list_dir(Ok(Some(strs(&["queued"]))));
    assert_eq!(
        fake.list_dir(&opts, &repo(), "dir").unwrap(),
        Some(strs(&["queued"]))
    );
}

#[test]
fn store_tree_lists_blobs_of_the_ref_sorted() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.put_file(&repo(), "main", "z.txt", "1");
    fake.put_file(&repo(), "main", "a.txt", "2");
    let paths = |fake: &FakeForge| -> Result<Vec<String>, ForgeError> {
        Ok(fake
            .tree(&opts, &repo(), "main")?
            .into_iter()
            .map(|blob| blob.path)
            .collect())
    };
    assert_eq!(paths(&fake).unwrap(), strs(&["a.txt", "z.txt"]));
    fake.set_tree_truncated(true);
    assert!(paths(&fake).is_err());
}

#[test]
fn store_environments_and_secrets() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.put_environment(&repo(), "release", Some(5));
    fake.put_environment(&repo(), "plain", None);
    fake.put_repo_secret(&repo(), "TOKEN");
    fake.put_environment_secret(&repo(), "release", "KEY");
    fake.put_organization_secret(&repo(), "ORG");
    let view = |name: &str| fake.environment_view(&opts, &repo(), name).unwrap();
    assert_eq!(
        view("release"),
        EnvironmentInfo {
            exists: true,
            wait_timer: Some(5)
        }
    );
    assert_eq!(
        view("plain"),
        EnvironmentInfo {
            exists: true,
            wait_timer: None
        }
    );
    assert!(!view("nope").exists);
    assert_eq!(
        fake.secret_names(&opts, &repo(), &SecretScope::Repository)
            .unwrap(),
        strs(&["TOKEN"])
    );
    assert_eq!(
        fake.secret_names(&opts, &repo(), &SecretScope::Environment("release".into()))
            .unwrap(),
        strs(&["KEY"])
    );
    assert_eq!(
        fake.repo_organization_secret_names(&opts, &repo()).unwrap(),
        strs(&["ORG"])
    );
    fake.environment_put(&opts, &repo(), "release", "NEW", "value")
        .unwrap();
    assert_eq!(
        fake.environment_secret_names(&opts, &repo(), "release")
            .unwrap(),
        strs(&["KEY", "NEW"])
    );
    assert!(
        fake.environment_secret_names(&opts, &repo(), "plain")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn store_workflow_state() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    let path = ".github/workflows/ci.yml";
    fake.set_workflow_state(&repo(), path, WorkflowState::Disabled);
    let first = fake.workflow_view(&opts, &repo(), path).unwrap();
    assert_eq!(first.path, path);
    assert_eq!(first.state, WorkflowState::Disabled);
    fake.workflow_enable(&opts, &repo(), path).unwrap();
    let second = fake.workflow_view(&opts, &repo(), path).unwrap();
    assert_eq!(second.state, WorkflowState::Enabled);
    assert_eq!(second.id, first.id);
    fake.workflow_disable(&opts, &repo(), path).unwrap();
    assert_eq!(
        fake.workflow_view(&opts, &repo(), path).unwrap().state,
        WorkflowState::Disabled
    );
    // A workflow never set is enabled.
    assert_eq!(
        fake.workflow_view(&opts, &repo(), "other.yml")
            .unwrap()
            .state,
        WorkflowState::Enabled
    );
}

#[test]
fn store_pr_files_and_disable_log() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    assert!(!fake.has_files());
    let pr = PrInfo {
        number: 41,
        url: "https://example.com/pull/41".into(),
        state: PrState::Open,
        head_branch: "topic".into(),
        base_branch: "main".into(),
        merge_commit: None,
    };
    fake.put_pr(&repo(), pr.clone());
    assert_eq!(fake.prs(&repo()), vec![pr.clone()]);
    assert_eq!(fake.pr_find(&opts, &repo(), "topic"), Ok(Some(pr)));
    assert!(!fake.has_files());
    fake.put_file(&repo(), "main", "a.txt", "a");
    assert!(fake.has_files());

    // Disabling needs the file on the default branch once the repository asks for it.
    fake.require_workflow_file_to_disable(&repo());
    assert_eq!(
        fake.workflow_disable(&opts, &repo(), "ci.yml"),
        Err(ForgeError::NotFound)
    );
    fake.put_file(&repo(), "main", ".github/workflows/ci.yml", "x");
    assert_eq!(fake.workflow_disable(&opts, &repo(), "ci.yml"), Ok(()));
    fake.fail_once("workflow_disable", ForgeError::Offline);
    assert_eq!(
        fake.workflow_disable(&opts, &repo(), "ci.yml"),
        Err(ForgeError::Offline)
    );
    assert_eq!(
        fake.disabled_workflows(),
        vec![(repo().to_string(), "ci.yml".to_string())]
    );
}

#[test]
fn note_call_records_and_takes_injected_failures() {
    let fake = FakeForge::new();
    fake.fail_nth("push_branch", 2, ForgeError::Offline);
    assert_eq!(fake.note_call("push_branch", vec!["a".into()]), Ok(()));
    assert_eq!(
        fake.note_call("push_branch", vec!["b".into()]),
        Err(ForgeError::Offline)
    );
    assert_eq!(fake.note_call("push_branch", vec![]), Ok(()));
    let methods: Vec<_> = fake.calls().iter().map(|call| call.method).collect();
    assert_eq!(methods, ["push_branch"; 3]);
    assert_eq!(fake.calls()[0].args, ["a"]);
    fake.clear_calls();
    assert!(fake.calls().is_empty());
    // The numbering goes on: the next failure is for the call after the three made.
    fake.fail_once("push_branch", ForgeError::Denied);
    assert_eq!(
        fake.note_call("push_branch", vec![]),
        Err(ForgeError::Denied)
    );
}

/// Runs git with no global or system configuration and a fixed identity; panics when it fails.
fn run_git(dir: &std::path::Path, args: &[&str]) {
    bongos_test_support::git::Isolation::new().git_in(dir, args);
}

/// A folder of bare repositories holding `acme/widgets` with one commit on `trunk`.
fn git_base() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let bare = root.path().join("remotes/acme/widgets.git");
    std::fs::create_dir_all(&bare).unwrap();
    run_git(&bare, &["init", "--quiet", "--bare", "-b", "trunk"]);
    let work = root.path().join("work");
    std::fs::create_dir_all(work.join("docs")).unwrap();
    std::fs::create_dir_all(work.join(".github/workflows")).unwrap();
    std::fs::write(work.join(".github/workflows/ci.yml"), "on: push\n").unwrap();
    run_git(&work, &["init", "--quiet", "-b", "trunk"]);
    std::fs::write(work.join("README.md"), "hello\n").unwrap();
    std::fs::write(work.join("docs/a.md"), "a\n").unwrap();
    std::fs::write(work.join("docs/b.md"), "b\n").unwrap();
    run_git(
        &work,
        &[
            "add",
            "README.md",
            "docs/a.md",
            "docs/b.md",
            ".github/workflows/ci.yml",
        ],
    );
    run_git(&work, &["commit", "--quiet", "-m", "first"]);
    run_git(&work, &["push", "--quiet", bare.to_str().unwrap(), "trunk"]);
    root
}

#[test]
fn over_git_reads_a_committed_file_and_the_default_branch() {
    let root = git_base();
    let fake = FakeForge::over_git(&root.path().join("remotes"));
    let opts = CallOptions::default();
    let file = fake
        .file_view(&opts, &repo(), "README.md", "trunk")
        .unwrap();
    assert_eq!(file.text, "hello\n");
    assert_eq!(
        fake.repo_view(&opts, &repo()).unwrap().default_branch,
        "trunk"
    );
    assert_eq!(fake.calls().len(), 2);
}

#[test]
fn over_git_lists_a_folder_and_the_root() {
    let root = git_base();
    let fake = FakeForge::over_git(&root.path().join("remotes"));
    let opts = CallOptions::default();
    assert_eq!(
        fake.list_dir(&opts, &repo(), "docs"),
        Ok(Some(strs(&["docs/a.md", "docs/b.md"])))
    );
    assert_eq!(
        fake.list_dir(&opts, &repo(), ""),
        Ok(Some(strs(&[".github", "README.md", "docs"])))
    );
}

#[test]
fn over_git_a_missing_file_or_folder_is_none_or_not_found() {
    let root = git_base();
    let fake = FakeForge::over_git(&root.path().join("remotes"));
    let opts = CallOptions::default();
    assert_eq!(
        fake.file_view(&opts, &repo(), "nope.md", "trunk"),
        Err(ForgeError::NotFound)
    );
    assert_eq!(fake.list_dir(&opts, &repo(), "nope"), Ok(None));
}

#[test]
fn over_git_an_unreadable_repository_is_an_error() {
    let root = git_base();
    let fake = FakeForge::over_git(&root.path().join("remotes"));
    let opts = CallOptions::default();
    let other = RepoRef::parse("acme/other").unwrap();
    assert!(fake.file_view(&opts, &other, "README.md", "trunk").is_err());
    assert!(fake.list_dir(&opts, &other, "").is_err());
    assert!(fake.repo_view(&opts, &other).is_err());
}

#[test]
fn over_git_keeps_pull_requests_in_memory_without_seeding() {
    let root = git_base();
    let fake = FakeForge::over_git(&root.path().join("remotes"));
    fake.set_pr_url_base("https://example.com/");
    let opts = CallOptions::default();
    let pr = fake
        .pr_open(&opts, &repo(), &pr_request("topic", "trunk"))
        .unwrap();
    assert_eq!(pr.url, "https://example.com/acme/widgets/pull/1");
    assert_eq!(fake.pr_find(&opts, &repo(), "topic"), Ok(Some(pr.clone())));
    assert_eq!(fake.prs(&repo()), vec![pr.clone()]);
    // The repository is not seeded: other answers still come from the scripts.
    assert_eq!(
        fake.environment_view(&opts, &repo(), "prod"),
        Err(ForgeError::Other("unscripted environment_view".into()))
    );
    assert_eq!(
        fake.pr_view(&opts, &repo(), 1),
        Err(ForgeError::Other("unscripted pr_view".into()))
    );
    let merged = fake.merge_pr(&repo(), pr.number).unwrap();
    assert_eq!(merged.state, PrState::Merged);
}

#[test]
fn over_git_workflow_disable_needs_the_file_on_the_default_branch() {
    let root = git_base();
    let fake = FakeForge::over_git(&root.path().join("remotes"));
    let opts = CallOptions::default();
    assert_eq!(fake.workflow_disable(&opts, &repo(), "ci.yml"), Ok(()));
    assert_eq!(
        fake.workflow_disable(&opts, &repo(), "other.yml"),
        Err(ForgeError::NotFound)
    );
}

#[test]
fn fail_always_fails_every_call_of_the_method_and_records_them() {
    let fake = FakeForge::new();
    let opts = CallOptions::default();
    fake.default_repo_view(Ok(RepoInfo {
        default_branch: "main".into(),
        visibility: "public".into(),
        private: false,
        allow_merge_commit: true,
        allow_squash_merge: true,
        allow_rebase_merge: true,
    }));
    fake.fail_always("repo_view", ForgeError::Offline);
    assert_eq!(fake.repo_view(&opts, &repo()), Err(ForgeError::Offline));
    assert_eq!(fake.repo_view(&opts, &repo()), Err(ForgeError::Offline));
    assert_eq!(fake.calls().len(), 2);
    assert_eq!(
        fake.owner_is_user(&opts, "acme"),
        Err(ForgeError::Other("unscripted owner_is_user".into()))
    );
}

#[test]
fn fake_write_probe_sorts_the_host_answers() {
    let forge = FakeForge::default();
    let opts = CallOptions::with_token(Token::new("t"));
    assert_eq!(forge.write_probe(&opts, &repo()), Ok(WriteAccess::Allowed));
    forge.inject_method_failure("write_probe", ForgeError::Forbidden);
    assert_eq!(forge.write_probe(&opts, &repo()), Ok(WriteAccess::Missing));
    forge.inject_method_failure("write_probe", ForgeError::NotFound);
    assert_eq!(forge.write_probe(&opts, &repo()), Ok(WriteAccess::Missing));
    forge.inject_method_failure(
        "write_probe",
        ForgeError::Other("Validation Failed (HTTP 422)".into()),
    );
    assert_eq!(forge.write_probe(&opts, &repo()), Ok(WriteAccess::Allowed));
    forge.inject_method_failure("write_probe", ForgeError::Other("boom".into()));
    assert_eq!(forge.write_probe(&opts, &repo()), Ok(WriteAccess::Unknown));
    forge.inject_method_failure("write_probe", ForgeError::Offline);
    assert_eq!(forge.write_probe(&opts, &repo()), Err(ForgeError::Offline));
}

#[test]
fn gh_write_probe_posts_the_zero_sha_ref() {
    let dir = tempfile::tempdir().unwrap();
    let opts = CallOptions::with_token(Token::new("t"));
    for (script, want) in [
        ("echo '{}'", Ok(WriteAccess::Allowed)),
        (
            "echo 'Validation Failed (HTTP 422)' >&2; exit 1",
            Ok(WriteAccess::Allowed),
        ),
        (
            "echo 'Not Found (HTTP 404)' >&2; exit 1",
            Ok(WriteAccess::Missing),
        ),
        (
            "echo 'Resource not accessible by personal access token (HTTP 403)' >&2; exit 1",
            Ok(WriteAccess::Missing),
        ),
    ] {
        let forge = script_forge(&dir, script, Duration::from_secs(20));
        assert_eq!(forge.write_probe(&opts, &repo()), want, "{script}");
    }
}
