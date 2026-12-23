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
        "printf '[%s][%s]' \"$GH_TOKEN\" \"$GITHUB_TOKEN\"\n",
        Duration::from_secs(20),
    );
    let with = CallOptions::with_token(Token::new("tok-123"));
    let args = strs(&["x"]);
    assert_eq!(forge.run(&with, &args, None).unwrap(), "[tok-123][]");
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
}
