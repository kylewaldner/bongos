//! The `github` word read into typed requests ([`super::github::GithubCall`]): its verbs, the
//! bytes each sends, its usage errors and how long each waits for its answer.

use std::collections::BTreeSet;

use bongos_hosted::finish::{Caller, JobOutcome};
use bongos_hosted_model::github_request::{GithubRequest, GithubVerb};
use bongos_hosted_model::note::EndClass;

use super::*;

/// The wire line of the `github` host command whose payload, as the command line wrote it before
/// requests were typed, is `payload` with its `verb` set last.
fn old_wire(mut payload: Value, verb: &str) -> String {
    payload["verb"] = json!(verb);
    json!({ "extension": { "namespace": "github", "payload": payload } }).to_string()
}

/// A machine whose writer is a live host and whose process environment names no agent or job.
fn live_host() -> Fake {
    let mut fake = Fake::new().with_writer(host_writer());
    fake.vars = Some(std::collections::BTreeMap::new());
    fake
}

/// The wire lines `words` sends to a live host.
fn wires_of(fake: &Fake, words: &str) -> Vec<String> {
    let before = fake.sent().len();
    fake.run(words);
    fake.sent()[before..]
        .iter()
        .map(|command| serde_json::to_string(command).unwrap())
        .collect()
}

#[test]
fn the_github_subcommands_are_the_listed_verbs_evidence_and_the_four_local_words() {
    let command = LanesCli::command();
    let github = command.find_subcommand("github").unwrap();
    let subcommands: BTreeSet<String> = github
        .get_subcommands()
        .map(|subcommand| subcommand.get_name().to_string())
        .collect();
    for verb in GithubVerb::LISTED.iter().chain([&GithubVerb::Evidence]) {
        assert!(subcommands.contains(verb.as_str()), "{}", verb.as_str());
    }
    let expected: BTreeSet<String> = GithubVerb::LISTED
        .iter()
        .chain([&GithubVerb::Evidence])
        .map(|verb| verb.as_str())
        .chain(["set-up", "regenerate", "switch", "generate-files"])
        .map(str::to_string)
        .collect();
    assert_eq!(subcommands, expected);
}

#[test]
fn each_github_word_sends_the_bytes_it_always_sent() {
    let fake = live_host();
    let one = |words: &str, payload: Value, verb: &str| {
        assert_eq!(wires_of(&fake, words), [old_wire(payload, verb)], "{words}");
    };
    one(
        "github requirements --json",
        json!({ "json": true }),
        "requirements",
    );
    one("github status", json!({ "json": false }), "status");
    one("github prepare", json!({}), "prepare");
    one(
        "github dispatch --report",
        json!({ "report": true }),
        "dispatch",
    );
    one("github dispatch", json!({ "report": false }), "dispatch");
    one(
        "github verify-job --nonce n65",
        json!({ "nonce": "n65" }),
        "verify-job",
    );
    for verb in ["cache-key", "cache-budget", "cache-prune"] {
        one(
            &format!("github {verb} --profile ci"),
            json!({ "profile": "ci" }),
            verb,
        );
    }
    for verb in ["cache-place", "cache-fit"] {
        one(
            &format!("github {verb} --profile ci --index 0"),
            json!({ "profile": "ci" }),
            verb,
        );
    }
    one(
        "github warm --profile ci --phase build",
        json!({ "profile": "ci" }),
        "warm",
    );
    one(
        "github evidence run-7",
        json!({ "run": "run-7" }),
        "evidence",
    );
    one(
        "github release t1 --reason fixed-by-hand",
        json!({ "actor": { "by": "command_line" }, "reason": "fixed-by-hand", "task": "t1" }),
        "release",
    );
    one(
        "github release t1",
        json!({ "actor": { "by": "command_line" }, "task": "t1" }),
        "release",
    );
    one(
        "github clear-pause --reason limits-reset",
        json!({ "actor": { "by": "command_line" }, "reason": "limits-reset" }),
        "clear-pause",
    );
    // `finish` writes `kind` and `until` in the order their flags first appear.
    one(
        "github finish --kind build --class usage-limit --until 1700",
        json!({ "caller": "finish", "outcome": "usage-limit", "kind": "build", "until": 1700 }),
        "give-back",
    );
    one(
        "github finish --until 1700 --kind build",
        json!({ "caller": "finish", "outcome": "runner-lost", "until": 1700, "kind": "build" }),
        "give-back",
    );
    one(
        "github finish --kind a --until 1700 --kind b",
        json!({ "caller": "finish", "outcome": "runner-lost", "kind": "b", "until": 1700 }),
        "give-back",
    );
    one(
        "github finish",
        json!({ "caller": "finish", "outcome": "runner-lost" }),
        "give-back",
    );
    assert_eq!(
        wires_of(
            &fake,
            "github branch --request f0123456789abcdef0123 --round 2 --index 3"
        ),
        [
            old_wire(json!({}), "prepare"),
            old_wire(json!({}), "preflight"),
            old_wire(
                json!({ "request": "f0123456789abcdef0123", "round": 2, "index": 3 }),
                "branch"
            ),
        ]
    );

    // The give-backs of `github job`: with a pause, with none (`until` null), and the mark of its
    // end class.
    let project = project("p1", "/work/one");
    let sent = |request: GithubRequest| {
        let before = fake.sent().len();
        let mut command = github_extension(request);
        if let Command::Extension { no_writer, .. } = &mut command {
            *no_writer = NoWriter::Refuse;
        }
        run_command(&project, command, &fake);
        serde_json::to_string(&fake.sent()[before]).unwrap()
    };
    let give_back = |until: Value| {
        old_wire(
            json!({ "kind": "build", "caller": "end", "outcome": "at-rest", "until": until }),
            "give-back",
        )
    };
    assert_eq!(
        sent(github_job::give_back_request(
            "build",
            Caller::End,
            JobOutcome::AtRest,
            Some(1700)
        )),
        give_back(json!(1700))
    );
    assert_eq!(
        sent(github_job::give_back_request(
            "build",
            Caller::End,
            JobOutcome::AtRest,
            None
        )),
        give_back(Value::Null)
    );
    let mark_end = |until: Value| {
        old_wire(
            json!({
                "kind": "build",
                "caller": "mark-end",
                "outcome": "usage-limit",
                "until": until,
            }),
            "give-back",
        )
    };
    assert_eq!(
        sent(github_job::mark_end_request(
            "build",
            EndClass::UsageLimit,
            None
        )),
        mark_end(Value::Null)
    );
    assert_eq!(
        sent(github_job::mark_end_request(
            "build",
            EndClass::UsageLimit,
            Some(1700)
        )),
        mark_end(json!(1700))
    );
}

#[test]
fn the_raw_argument_verbs_say_the_usage_errors_they_always_said() {
    let args =
        |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
    let cases: Vec<(&str, String)> = vec![
        (
            "github dispatch --now",
            "github dispatch: unknown argument --now; try --report".to_string(),
        ),
        (
            "github finish --class lost",
            "github finish: lost is not an end class; try job-time-limit, cancelled, runner-lost \
             or usage-limit"
                .to_string(),
        ),
        (
            "github finish --until soon",
            "github finish: --until soon is not unix seconds".to_string(),
        ),
        (
            "github finish --kind",
            "github finish: --kind needs a value".to_string(),
        ),
        (
            "github finish --kind build --class",
            "github finish: --class needs a value".to_string(),
        ),
        (
            "github finish --now",
            "github finish: unknown argument --now; try --kind, --class or --until".to_string(),
        ),
        (
            "github verify-job",
            bongos_hosted::verify_job::parse_nonce(&[]).unwrap_err(),
        ),
        (
            "github cache-key",
            bongos_hosted::cache_words::parse_profile(&[]).unwrap_err(),
        ),
        (
            "github cache-budget",
            bongos_hosted::cache_words::parse_profile_of("cache-budget", &[]).unwrap_err(),
        ),
        (
            "github cache-prune",
            bongos_hosted::cache_words::parse_profile_of("cache-prune", &[]).unwrap_err(),
        ),
        (
            "github cache-place --profile ci",
            bongos_hosted::cache_place::parse_args(&args("--profile ci")).unwrap_err(),
        ),
        (
            "github cache-fit --profile ci",
            bongos_hosted::cache_words::parse_profile_index_of("cache-fit", &args("--profile ci"))
                .unwrap_err(),
        ),
        (
            "github warm --profile ci",
            bongos_hosted::warm_job::parse_args(&args("--profile ci")).unwrap_err(),
        ),
        (
            "github job",
            "github job needs --kind <hosted lane kind>".to_string(),
        ),
        (
            "github branch --round 1 --index 0",
            github_branch::USAGE.to_string(),
        ),
    ];
    for (words, text) in cases {
        let fake = Fake::new();
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_USAGE, "{words}");
        assert_eq!(outcome.stderr, format!("{text}\n"), "{words}");
        assert!(fake.log().is_empty(), "{words}: {:?}", fake.log());
    }
    // The parsers' own texts name what is missing.
    for (words, needs) in [
        ("github verify-job", "--nonce"),
        ("github cache-key", "--profile"),
        ("github cache-place --profile ci", "--index"),
        ("github warm --profile ci", "--phase"),
    ] {
        let outcome = Fake::new().run(words);
        assert!(
            outcome.stderr.contains(needs),
            "{words}: {}",
            outcome.stderr
        );
    }
}

#[test]
fn the_slow_and_branch_answer_timeouts_come_from_the_request() {
    let fake = live_host();
    fake.run("github finish --kind build");
    fake.run("github prepare");
    fake.run("github status");
    fake.run("github branch --request f0123456789abcdef0123 --round 1 --index 0");
    let branch = GithubRequest::Branch {
        request: "f0123456789abcdef0123".to_string(),
        round: 1,
        index: 0,
    };
    assert_eq!(
        fake.timeouts(),
        [
            SLOW_ANSWER_TIMEOUT,
            SLOW_ANSWER_TIMEOUT,
            ANSWER_TIMEOUT,
            GithubRequest::Prepare.answer_timeout(),
            GithubRequest::Preflight.answer_timeout(),
            branch.answer_timeout(),
        ]
    );
    assert_eq!(GithubRequest::Prepare.answer_timeout(), SLOW_ANSWER_TIMEOUT);
    assert_eq!(
        GithubRequest::Preflight.answer_timeout(),
        github_branch::BRANCH_ANSWER_TIMEOUT
    );
    assert_eq!(
        branch.answer_timeout(),
        github_branch::BRANCH_ANSWER_TIMEOUT
    );
    // The job's give-back waits as long as `finish`'s.
    let project = project("p1", "/work/one");
    let before = fake.timeouts().len();
    run_command(
        &project,
        github_extension(github_job::give_back_request(
            "build",
            Caller::End,
            JobOutcome::AtRest,
            None,
        )),
        &fake,
    );
    assert_eq!(fake.timeouts()[before], SLOW_ANSWER_TIMEOUT);
    // The wire command alone no longer says: only the request does.
    let wire = CliCommand::extension("github", json!({ "verb": "give-back" }));
    assert_eq!(answer_timeout(&wire), ANSWER_TIMEOUT);
}
