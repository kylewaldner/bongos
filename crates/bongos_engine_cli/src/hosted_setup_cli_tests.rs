//! The headless set up words with a fake machine: the read mode's plan and apply are canned, and
//! the proof of a person is acquired by the real person command code over a fake key store and no
//! terminal to pair from.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use bongos_approvals::keys::{ApprovalKeyStore as _, FakeKeyStore, KeyPair};
use bongos_approvals::person_command::{AcquireSettings, NoPairing, acquire, proof_policy};
use bongos_approvals_model::{
    FixedApprovers, FixedKey, ProofMethod, ProofVerb, ProtectedChangeStatement,
    SignedProtectedChange,
};
use bongos_engine_protocol::command::CliCommand;
use bongos_hosted_model::setup::ExitClass;
use bongos_project_repo_model::checks::ApprovalPolicy;
use chrono::{DateTime, Utc};
use futures::executor::block_on;
use serde_json::{Value, json};

use super::{DECLINED, HEADLESS_OFF, spell_hand_over, spell_set_up};
use crate::lanes_cli::{
    CheckoutInfo, EXIT_DONE, EXIT_HOST_START, EXIT_PENDING, EXIT_REFUSED, EXIT_USAGE, Machine,
    Outcome, PersonProof, ProjectRef, ProofFailure, ReadOutput, RequestError, Session,
    StartFailure, Writer, WriterInfo, execute,
};

const APPROVER: &str = "alice";

const MODE_LINE: &str =
    "proof: weaker (unconfined agents can reach the key; require_confined_agents = false)";

const NO_PROOF: &str =
    "Refused: no proof of a person (no key store on this machine and no terminal to pair from).";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).expect("a valid timestamp")
}

fn statement() -> ProtectedChangeStatement {
    ProtectedChangeStatement {
        project_id: "p1".into(),
        verb: ProofVerb::SetUp,
        definitions_commit: "c0ffee".into(),
        plan_digest: "plan".into(),
        before_digest: "before".into(),
        handoff: None,
        nonce: "nonce-1".into(),
        method: ProofMethod::Keyring,
    }
}

fn plan_document() -> Value {
    json!({
        "verb": "set-up",
        "project": "p1",
        "listing": { "lines": ["new file .github/workflows/bongos-lanes.yml in the workflow host"] },
        "pending_steps": ["write .github/workflows/bongos-lanes.yml (workflow-host)"],
        "failing_requirements": [
            { "name": "BONGOS_TOKEN", "where": "owner/host", "presence": { "state": "missing" } }
        ],
        "statement": { "verb": "set-up", "nonce": "nonce-1" },
    })
}

fn output(code: i32, stdout: &str, stderr: &str) -> ReadOutput {
    ReadOutput {
        code,
        stdout: stdout.to_string(),
        stderr: stderr.to_string(),
    }
}

/// A machine with one project, the headless setting on, a key of [`APPROVER`] in its key store
/// (a project that does not require confined agents lets it sign), no terminal to pair from, and
/// canned answers of the read mode.
struct Fake {
    headless: bool,
    projects: Vec<ProjectRef>,
    under_github: Option<bool>,
    plan: Result<ReadOutput, String>,
    apply: Result<ReadOutput, String>,
    answer: Option<String>,
    store_unavailable: bool,
    /// Why the proof's process does not start, when it does not.
    proof_not_started: Option<String>,
    /// The process environment the proof is acquired in.
    process_env: HashMap<String, String>,
    vars: HashMap<String, String>,
    /// Whether the machine prints at once ([`Env::show`]).
    shows: bool,
    log: RefCell<Vec<String>>,
    /// What the apply read on its standard input.
    input: RefCell<Option<String>>,
}

impl Fake {
    fn new() -> Self {
        Self {
            headless: true,
            projects: vec![ProjectRef {
                id: "p1".into(),
                name: "one".into(),
                folder: PathBuf::from("/work/one"),
                state: PathBuf::from("/state/p1"),
                checkout: None,
            }],
            under_github: None,
            plan: Ok(output(0, &plan_document().to_string(), "")),
            apply: Ok(output(
                0,
                &format!(
                    "{MODE_LINE}\nwrote .github/workflows/bongos-lanes.yml\npull request #12: https://github.com/owner/host/pull/12\n"
                ),
                "",
            )),
            answer: Some("y\n".into()),
            store_unavailable: false,
            proof_not_started: None,
            process_env: HashMap::new(),
            vars: HashMap::new(),
            shows: false,
            log: RefCell::new(Vec::new()),
            input: RefCell::new(None),
        }
    }

    fn run(&self, words: &str) -> Outcome {
        let args: Vec<String> = words.split_whitespace().map(str::to_string).collect();
        execute(&args, self)
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }

    fn wrote(&self) -> bool {
        self.log().iter().any(|entry| entry.contains(" apply"))
    }

    fn acquired(&self) -> bool {
        self.log().iter().any(|entry| entry == "person_proof")
    }
}

impl Machine for Fake {
    fn lanes_enabled(&self) -> bool {
        true
    }

    fn pools_enabled(&self) -> bool {
        true
    }

    fn projects(&self) -> Result<Vec<ProjectRef>, String> {
        Ok(self.projects.clone())
    }

    fn state_dir(&self) -> PathBuf {
        PathBuf::from("/state")
    }

    fn current_dir(&self) -> PathBuf {
        PathBuf::from("/elsewhere")
    }

    fn work_enabled(&self) -> bool {
        true
    }

    fn project_repository_enabled(&self) -> bool {
        true
    }

    fn checkout_under_github(&self, _project: &ProjectRef) -> Option<bool> {
        self.under_github
    }

    fn now(&self) -> String {
        "2027-01-15T09:00:00+00:00".to_string()
    }

    fn record_miss(&self, _line: &str) -> Result<(), String> {
        Ok(())
    }

    fn github_setup_headless(&self) -> bool {
        self.headless
    }

    fn ask(&self, question: &str) -> Option<String> {
        self.log.borrow_mut().push(format!("ask {question}"));
        self.answer.clone()
    }

    fn var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
    }

    fn show(&self, text: &str) -> bool {
        if self.shows {
            self.log.borrow_mut().push(format!("show {text}"));
        }
        self.shows
    }

    fn checkout(&self, _dir: &Path) -> Option<CheckoutInfo> {
        None
    }

    fn runner_settings(&self, _project: &ProjectRef) -> Option<Value> {
        None
    }

    fn github_lanes_enabled(&self) -> bool {
        true
    }

    fn github_job_budget(&self) -> bool {
        true
    }
}

impl Writer for Fake {
    fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
        None
    }

    fn connect(&self, _socket: &Path) -> Result<Box<dyn Session>, RequestError> {
        self.log.borrow_mut().push("connect".into());
        Err(RequestError::Unreachable("no socket".into()))
    }

    fn start_host(
        &self,
        _project: &ProjectRef,
        _reason: &str,
        _hand_over: bool,
    ) -> Result<WriterInfo, StartFailure> {
        self.log.borrow_mut().push("start_host".into());
        Err(StartFailure {
            message: "no host here".into(),
            log: PathBuf::from("/logs/host.log"),
        })
    }

    fn read_mode(&self, project: &ProjectRef, args: &[String]) -> Result<ReadOutput, String> {
        self.log
            .borrow_mut()
            .push(format!("read_mode {} {}", project.id, args.join(" ")));
        self.plan.clone()
    }

    fn read_mode_input(
        &self,
        project: &ProjectRef,
        args: &[String],
        input: &str,
    ) -> Result<ReadOutput, String> {
        self.log
            .borrow_mut()
            .push(format!("read_mode_input {} {}", project.id, args.join(" ")));
        *self.input.borrow_mut() = Some(input.to_string());
        self.apply.clone()
    }

    fn person_proof(
        &self,
        _project: &ProjectRef,
        plan: &Value,
    ) -> Result<PersonProof, ProofFailure> {
        self.log.borrow_mut().push("person_proof".into());
        assert_eq!(
            plan["statement"]["nonce"], "nonce-1",
            "the plan's statement"
        );
        if let Some(text) = &self.proof_not_started {
            return Err(ProofFailure::NotStarted(text.clone()));
        }
        sign(statement(), self.store_unavailable, &self.process_env)
    }
}

/// The proof of [`APPROVER`] for `statement`, signed by the real person command code over a fake
/// key store.
fn sign(
    statement: ProtectedChangeStatement,
    store_unavailable: bool,
    process_env: &HashMap<String, String>,
) -> Result<PersonProof, ProofFailure> {
    let store = FakeKeyStore::new();
    let key = block_on(store.create(APPROVER)).unwrap();
    store.set_unavailable(store_unavailable);
    let root = KeyPair::generate().unwrap();
    let trusted = FixedApprovers::new(vec![
        FixedKey::trusted("root", root.public_key().to_vec()),
        FixedKey::trusted(APPROVER, key.public_key().to_vec()),
    ]);
    let policy = proof_policy(
        &ApprovalPolicy {
            require_confined_agents: false,
            ..ApprovalPolicy::default()
        },
        false,
    );
    let mut mode = String::new();
    let proof = block_on(acquire(
        statement,
        &store,
        &NoPairing,
        &AcquireSettings {
            approver: APPROVER,
            policy: &policy,
            env: process_env,
            trusted: &trusted,
            pinned_root: Some(root.key_id()),
            now: now(),
        },
        &mut |line| mode = line.to_string(),
    ))
    .map_err(|refusal| ProofFailure::Refused(refusal.to_string()))?;
    Ok(PersonProof {
        line: proof.line(),
        mode,
    })
}

#[test]
fn with_the_setting_off_the_words_refuse_and_write_nothing() {
    let fake = Fake {
        headless: false,
        ..Fake::new()
    };
    for words in [
        "github set-up --yes",
        "github regenerate --yes",
        "github switch dispatch on --yes",
    ] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}: {outcome:?}");
        assert_eq!(outcome.stderr, format!("{HEADLESS_OFF}\n"));
        assert_eq!(
            HEADLESS_OFF,
            "headless set up is off (github_lanes.setup.headless)"
        );
    }
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}

#[test]
fn a_dry_run_prints_the_listing_and_writes_nothing() {
    let fake = Fake::new();
    let outcome = fake.run("github set-up --dry-run");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(
        outcome.stdout,
        "new file .github/workflows/bongos-lanes.yml in the workflow host\n\
         to do: write .github/workflows/bongos-lanes.yml (workflow-host)\n\
         requirement missing: BONGOS_TOKEN (owner/host)\n"
    );
    assert_eq!(fake.log(), ["read_mode p1 hosted-setup set-up plan"]);
    assert!(!fake.acquired() && !fake.wrote());
}

#[test]
fn yes_with_no_proof_refuses_with_the_person_command_text_and_writes_nothing() {
    let fake = Fake {
        store_unavailable: true,
        answer: None,
        ..Fake::new()
    };
    let outcome = fake.run("github set-up --yes");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{NO_PROOF}\n"));
    // `--yes` skipped the question, not the proof.
    assert_eq!(
        fake.log(),
        ["read_mode p1 hosted-setup set-up plan", "person_proof"]
    );
    assert!(!fake.wrote());
}

#[test]
fn a_no_at_the_question_writes_nothing() {
    for answer in [Some("n\n"), Some("\n"), None] {
        let fake = Fake {
            answer: answer.map(str::to_string),
            ..Fake::new()
        };
        let outcome = fake.run("github regenerate");
        assert_eq!(outcome.code, EXIT_REFUSED, "{answer:?}: {outcome:?}");
        assert_eq!(outcome.stderr, format!("{DECLINED}\n"));
        assert_eq!(
            fake.log(),
            [
                "read_mode p1 hosted-setup regenerate plan",
                "ask Write this change? [y/N] "
            ]
        );
        assert!(!fake.acquired() && !fake.wrote());
    }
}

#[test]
fn a_good_run_prints_the_mode_line_then_the_report() {
    let fake = Fake {
        vars: HashMap::from([("GH_TOKEN".to_string(), "ghp_sekrit".to_string())]),
        apply: Ok(output(
            0,
            &format!(
                "{MODE_LINE}\nwrote .github/workflows/bongos-lanes.yml with ghp_sekrit\npull request #12: https://github.com/owner/host/pull/12\n"
            ),
            "",
        )),
        ..Fake::new()
    };
    let outcome = fake.run("github set-up");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let lines: Vec<&str> = outcome.stdout.lines().collect();
    let mode_at = lines.iter().position(|line| *line == MODE_LINE).unwrap();
    assert_eq!(
        lines.iter().filter(|line| **line == MODE_LINE).count(),
        1,
        "{lines:?}"
    );
    assert_eq!(
        &lines[mode_at + 1..],
        [
            "wrote .github/workflows/bongos-lanes.yml with <secret>",
            "pull request #12: https://github.com/owner/host/pull/12"
        ]
    );
    assert!(!outcome.stdout.contains("ghp_sekrit"));
    assert_eq!(
        fake.log(),
        [
            "read_mode p1 hosted-setup set-up plan",
            "ask Write this change? [y/N] ",
            "person_proof",
            "read_mode_input p1 hosted-setup set-up apply",
        ]
    );
    // The signed line went to the apply's standard input, for the plan's statement.
    let input = fake.input.borrow().clone().unwrap();
    let signed = SignedProtectedChange::from_line(input.trim()).unwrap();
    assert_eq!(signed.statement.nonce, "nonce-1");
}

#[test]
fn a_pending_step_exits_pending() {
    assert_eq!(EXIT_PENDING, ExitClass::Pending.code());
    let fake = Fake {
        apply: Ok(output(
            EXIT_PENDING,
            &format!(
                "{MODE_LINE}\nPENDING merge the pull request\npull request #12: https://github.com/owner/host/pull/12\n"
            ),
            "",
        )),
        ..Fake::new()
    };
    let outcome = fake.run("github set-up --yes --no-wait");
    assert_eq!(outcome.code, EXIT_PENDING, "{outcome:?}");
    assert!(outcome.stdout.contains("PENDING merge the pull request\n"));
    assert_eq!(
        fake.log().last().unwrap(),
        "read_mode_input p1 hosted-setup set-up apply --no-wait"
    );
}

const INSIDE_JOB: &str =
    "Refused: this command runs inside a bongos job (run build-1); a job is never the person.\n";

#[test]
fn a_run_marker_refuses_and_writes_nothing() {
    let marker = HashMap::from([("BONGOS_LANE".to_string(), "build-1".to_string())]);
    for words in [
        "github set-up --yes",
        "github set-up --dry-run",
        "github regenerate",
        "github switch dispatch on --yes",
    ] {
        let fake = Fake {
            vars: marker.clone(),
            process_env: marker.clone(),
            ..Fake::new()
        };
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}: {outcome:?}");
        assert_eq!(outcome.stderr, INSIDE_JOB, "{words}");
        assert_eq!(outcome.stdout, "", "{words}");
        // Refused before the plan, the listing or the question.
        assert!(fake.log().is_empty(), "{words}: {:?}", fake.log());
    }
}

#[test]
fn the_proofs_process_refuses_a_run_marker_the_command_did_not_see() {
    let fake = Fake {
        process_env: HashMap::from([("BONGOS_LANE".to_string(), "build-1".to_string())]),
        ..Fake::new()
    };
    let outcome = fake.run("github set-up --yes");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(outcome.stderr, INSIDE_JOB);
    assert!(!outcome.stdout.contains("proof:"));
    assert!(!fake.wrote());
}

#[test]
fn a_proof_process_that_does_not_start_exits_3_and_writes_nothing() {
    let fake = Fake {
        proof_not_started: Some("running /bin/bongos: not found".into()),
        ..Fake::new()
    };
    let outcome = fake.run("github set-up --yes");
    assert_eq!(outcome.code, EXIT_HOST_START, "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "github set-up: the proof's process did not start, so nothing was written: running /bin/bongos: not found\n"
    );
    assert!(fake.acquired() && !fake.wrote(), "{:?}", fake.log());
}

#[test]
fn set_up_in_two_words_parses_as_set_up() {
    let words =
        |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
    assert_eq!(
        spell_set_up(&words("github set up --yes")),
        words("github set-up --yes")
    );
    assert_eq!(
        spell_set_up(&words("--project p1 github set up")),
        words("--project p1 github set-up")
    );
    assert_eq!(
        spell_set_up(&words("github status")),
        words("github status")
    );
    let fake = Fake::new();
    let outcome = fake.run("github set up --dry-run");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(fake.log(), ["read_mode p1 hosted-setup set-up plan"]);
}

#[test]
fn a_read_mode_that_does_not_start_exits_3_and_writes_nothing() {
    let fake = Fake {
        plan: Err("running /bin/bongos: not found".into()),
        ..Fake::new()
    };
    let outcome = fake.run("github set-up --yes");
    assert_eq!(outcome.code, EXIT_HOST_START, "{outcome:?}");
    assert!(
        outcome.stderr.contains("nothing was written"),
        "{outcome:?}"
    );
    assert!(!fake.acquired() && !fake.wrote());
}

#[test]
fn no_such_project_exits_2_with_the_list() {
    let fake = Fake::new();
    let outcome = fake.run("github set-up --project nowhere --yes");
    assert_eq!(outcome.code, EXIT_USAGE, "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "no project nowhere; the projects are:\n  one (p1, /work/one)\n"
    );
    assert!(fake.log().is_empty());
}

#[test]
fn local_authority_refuses_with_hand_over_first() {
    let refusal = bongos_hosted::github_words::AUTHORITY_REFUSAL;
    // The plan of a registered project says it.
    let fake = Fake {
        plan: Ok(output(1, "", &format!("{refusal}\n"))),
        ..Fake::new()
    };
    let outcome = fake.run("github set-up --yes");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{refusal}\n"));
    assert!(!fake.acquired() && !fake.wrote());
    // A checkout under local authority is refused before the read mode.
    let fake = Fake {
        under_github: Some(false),
        ..Fake::new()
    };
    let outcome = fake.run("github switch dispatch on --yes");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{refusal}\n"));
    assert!(fake.log().is_empty());
}

#[test]
fn switch_names_its_key_and_value_to_the_plan_and_the_apply() {
    for value in ["on", "off"] {
        let fake = Fake {
            plan: Ok(output(
                0,
                &json!({
                    "verb": "switch", "key": "dispatch", "value": value, "current": "on",
                    "would_change": value == "off", "pending_steps": [],
                    "statement": { "nonce": "nonce-1" },
                })
                .to_string(),
                "",
            )),
            ..Fake::new()
        };
        let outcome = fake.run(&format!("github switch dispatch {value} --yes"));
        assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
        let shown = if value == "off" {
            "switch dispatch: on -> off"
        } else {
            "switch dispatch: already on"
        };
        assert_eq!(outcome.stdout.lines().next(), Some(shown));
        assert_eq!(
            fake.log(),
            [
                format!("read_mode p1 hosted-setup switch plan dispatch {value}"),
                "person_proof".to_string(),
                format!("read_mode_input p1 hosted-setup switch apply dispatch {value}"),
            ]
        );
    }
    let outcome = Fake::new().run("github switch dispatch maybe");
    assert_eq!(outcome.code, EXIT_USAGE, "{outcome:?}");
}

#[test]
fn the_listing_shows_before_the_question_and_the_mode_line_before_the_apply() {
    let fake = Fake {
        shows: true,
        ..Fake::new()
    };
    let outcome = fake.run("github set-up");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    let log = fake.log();
    assert_eq!(log.len(), 6, "{log:?}");
    assert!(log[1].starts_with("show new file .github/workflows/bongos-lanes.yml"));
    assert_eq!(log[2], "ask Write this change? [y/N] ");
    assert_eq!(log[3], "person_proof");
    assert_eq!(log[4], format!("show {MODE_LINE}\n"));
    assert_eq!(log[5], "read_mode_input p1 hosted-setup set-up apply");
    assert!(outcome.stdout.starts_with("wrote "), "{outcome:?}");
}

// The hand over: a fake engine host that answers the `authority-handoff` commands of one
// connection, and the same fake key store for the proof.

const HAND_PLAN: &str = "Hand over authority to github\nThe remote state is created at handoff 2";

fn hand_statement() -> ProtectedChangeStatement {
    ProtectedChangeStatement {
        project_id: "p1".into(),
        verb: ProofVerb::HandOver,
        definitions_commit: "c0ffee".into(),
        plan_digest: "plan".into(),
        before_digest: "before".into(),
        handoff: Some(2),
        nonce: "nonce-h".into(),
        method: ProofMethod::Keyring,
    }
}

/// The host's answer to `statement`, as the host's own document has it.
fn hand_statement_document(direction: &str) -> Value {
    let statement = hand_statement();
    json!({
        "dry_run": false,
        "plan": HAND_PLAN,
        "direction": direction,
        "remote": "origin",
        "expires_in_seconds": 600,
        "statement": {
            "project_id": statement.project_id,
            "verb": "hand-over",
            "definitions_commit": statement.definitions_commit,
            "plan_digest": statement.plan_digest,
            "before_digest": statement.before_digest,
            "handoff": 2,
            "nonce": statement.nonce,
            "method": "keyring",
            "signing_bytes_hex": statement
                .signing_bytes()
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        },
    })
}

/// The engine host of a project under the `current` authority.
struct HandHost {
    current: &'static str,
    /// What `run` answers.
    run: Result<Value, RequestError>,
    /// Every command received, in order.
    requests: RefCell<Vec<Value>>,
}

impl HandHost {
    fn verbs(&self) -> Vec<String> {
        self.requests
            .borrow()
            .iter()
            .map(|command| {
                let payload = &command["extension"]["payload"];
                format!(
                    "{} {} {}",
                    command["extension"]["namespace"].as_str().unwrap_or("?"),
                    payload["verb"].as_str().unwrap_or("?"),
                    payload["direction"].as_str().unwrap_or("")
                )
                .trim_end()
                .to_string()
            })
            .collect()
    }
}

struct HandSession(Rc<HandHost>);

impl Session for HandSession {
    fn request(&self, command: &CliCommand, _timeout: Duration) -> Result<Value, RequestError> {
        let command = serde_json::to_value(command).unwrap();
        let host = &self.0;
        host.requests.borrow_mut().push(command.clone());
        let payload = &command["extension"]["payload"];
        match payload["verb"].as_str() {
            Some("statement") => {
                let direction = payload["direction"].as_str().unwrap_or("");
                let allowed = matches!(
                    (host.current, direction),
                    ("local", "to-github") | ("github", "to-local")
                );
                if !allowed {
                    return Err(RequestError::Refused(format!(
                        "Hand over authority: this project's authority is `{}`; only a project \
                         under the other authority can be handed over this way",
                        host.current
                    )));
                }
                if payload["dry_run"] == true {
                    return Ok(json!({ "dry_run": true, "plan": HAND_PLAN }));
                }
                Ok(hand_statement_document(direction))
            }
            Some("run") => host.run.clone(),
            other => panic!("unexpected verb {other:?}"),
        }
    }
}

struct HandFake {
    headless: bool,
    host: Rc<HandHost>,
    answer: Option<String>,
    store_unavailable: bool,
    log: RefCell<Vec<String>>,
}

impl HandFake {
    fn new(current: &'static str) -> Self {
        Self {
            headless: true,
            host: Rc::new(HandHost {
                current,
                run: Ok(json!({
                    "handed_over": true,
                    "direction": if current == "local" { "to-github" } else { "to-local" },
                    "handoff": 2,
                    "remote": "origin",
                    "landed": "abc123",
                })),
                requests: RefCell::new(Vec::new()),
            }),
            answer: Some("y\n".into()),
            store_unavailable: false,
            log: RefCell::new(Vec::new()),
        }
    }

    fn with_run(mut self, run: Result<Value, RequestError>) -> Self {
        self.host = Rc::new(HandHost {
            current: self.host.current,
            run,
            requests: RefCell::new(Vec::new()),
        });
        self
    }

    fn run(&self, words: &str) -> Outcome {
        let args: Vec<String> = words.split_whitespace().map(str::to_string).collect();
        execute(&args, self)
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
}

impl Machine for HandFake {
    fn lanes_enabled(&self) -> bool {
        true
    }

    fn pools_enabled(&self) -> bool {
        true
    }

    fn projects(&self) -> Result<Vec<ProjectRef>, String> {
        Ok(vec![ProjectRef {
            id: "p1".into(),
            name: "one".into(),
            folder: PathBuf::from("/work/one"),
            state: PathBuf::from("/state/p1"),
            checkout: None,
        }])
    }

    fn state_dir(&self) -> PathBuf {
        PathBuf::from("/state")
    }

    fn current_dir(&self) -> PathBuf {
        PathBuf::from("/elsewhere")
    }

    fn work_enabled(&self) -> bool {
        true
    }

    fn project_repository_enabled(&self) -> bool {
        true
    }

    fn now(&self) -> String {
        "2027-01-15T09:00:00+00:00".to_string()
    }

    fn record_miss(&self, _line: &str) -> Result<(), String> {
        Ok(())
    }

    fn github_setup_headless(&self) -> bool {
        self.headless
    }

    fn ask(&self, question: &str) -> Option<String> {
        self.log.borrow_mut().push(format!("ask {question}"));
        self.answer.clone()
    }

    fn var(&self, _name: &str) -> Option<String> {
        None
    }

    fn checkout(&self, _dir: &Path) -> Option<CheckoutInfo> {
        None
    }

    fn runner_settings(&self, _project: &ProjectRef) -> Option<Value> {
        None
    }

    fn checkout_under_github(&self, _project: &ProjectRef) -> Option<bool> {
        None
    }

    fn show(&self, _text: &str) -> bool {
        false
    }

    fn github_lanes_enabled(&self) -> bool {
        true
    }

    fn github_job_budget(&self) -> bool {
        true
    }
}

impl Writer for HandFake {
    // A host of another process serves the project, so none is started or stopped.
    fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
        Some(WriterInfo {
            pid: 7,
            window: false,
            socket: Some(PathBuf::from("/state/p1/host.sock")),
        })
    }

    fn connect(&self, _socket: &Path) -> Result<Box<dyn Session>, RequestError> {
        self.log.borrow_mut().push("connect".into());
        Ok(Box::new(HandSession(self.host.clone())))
    }

    fn start_host(
        &self,
        _project: &ProjectRef,
        _reason: &str,
        _hand_over: bool,
    ) -> Result<WriterInfo, StartFailure> {
        panic!("a host serves the project already");
    }

    fn read_mode(&self, _project: &ProjectRef, _args: &[String]) -> Result<ReadOutput, String> {
        panic!("the hand over uses no read mode");
    }

    fn person_proof(
        &self,
        _project: &ProjectRef,
        plan: &Value,
    ) -> Result<PersonProof, ProofFailure> {
        self.log.borrow_mut().push("person_proof".into());
        assert_eq!(
            plan["statement"]["nonce"], "nonce-h",
            "the host's statement"
        );
        assert_eq!(plan["statement"]["handoff"], 2);
        sign(hand_statement(), self.store_unavailable, &HashMap::new())
    }

    fn read_mode_input(
        &self,
        _project: &ProjectRef,
        _args: &[String],
        _input: &str,
    ) -> Result<ReadOutput, String> {
        Err("this program cannot hand a proof line to the read mode".to_string())
    }
}

#[test]
fn a_hand_over_dry_run_prints_the_plan_and_changes_nothing() {
    let fake = HandFake::new("local");
    let outcome = fake.run("project hand-over --dry-run");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{HAND_PLAN}\n"));
    assert_eq!(fake.host.verbs(), ["authority-handoff statement to-github"]);
    assert_eq!(
        fake.host.requests.borrow()[0]["extension"]["payload"]["dry_run"],
        true
    );
    // No question, no proof, no run.
    assert_eq!(fake.log(), ["connect"]);
}

#[test]
fn naming_the_system_the_project_is_under_is_a_usage_error() {
    for (current, to) in [("local", "local"), ("github", "github")] {
        let fake = HandFake::new(current);
        let outcome = fake.run(&format!("project hand-over --to {to} --yes"));
        assert_eq!(outcome.code, EXIT_USAGE, "{current}: {outcome:?}");
        assert!(
            outcome
                .stderr
                .contains(&format!("under the {current} authority already")),
            "{outcome:?}"
        );
        assert_eq!(outcome.stdout, "");
        assert_eq!(fake.log(), ["connect"]);
        assert_eq!(fake.host.requests.borrow().len(), 1);
    }
}

#[test]
fn no_proof_refuses_and_the_authority_is_unchanged() {
    let fake = HandFake {
        store_unavailable: true,
        ..HandFake::new("local")
    };
    let outcome = fake.run("project hand-over --yes");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{NO_PROOF}\n"));
    // `--yes` skipped the question, not the proof; the line was never sent.
    assert_eq!(fake.log(), ["connect", "person_proof"]);
    assert_eq!(fake.host.verbs(), ["authority-handoff statement to-github"]);
}

#[test]
fn a_declined_question_changes_nothing() {
    let fake = HandFake {
        answer: Some("n\n".into()),
        ..HandFake::new("local")
    };
    let outcome = fake.run("project hand-over");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(outcome.stderr, format!("{DECLINED}\n"));
    assert!(outcome.stdout.contains(HAND_PLAN));
    assert!(!fake.log().contains(&"person_proof".to_string()));
    assert_eq!(fake.host.verbs(), ["authority-handoff statement to-github"]);
}

#[test]
fn a_good_hand_over_prints_the_handed_over_line() {
    for (current, other) in [("local", "github"), ("github", "local")] {
        let fake = HandFake::new(current);
        let outcome = fake.run("project hand-over");
        assert_eq!(outcome.code, EXIT_DONE, "{current}: {outcome:?}");
        let lines: Vec<&str> = outcome.stdout.lines().collect();
        assert_eq!(&lines[..2], HAND_PLAN.lines().collect::<Vec<_>>());
        assert_eq!(lines[2], MODE_LINE);
        assert_eq!(
            lines[3],
            format!("handed over to {other}: handoff 2, remote origin, landed as abc123")
        );
        assert_eq!(lines.len(), 4, "{lines:?}");
        assert_eq!(
            fake.log(),
            [
                "connect".to_string(),
                format!("ask Hand the authority over to {other}? [y/N] "),
                "person_proof".to_string()
            ]
        );
        // One connection; the line names the host's statement.
        let verbs = fake.host.verbs();
        assert_eq!(verbs.last().unwrap(), "authority-handoff run");
        let sent = fake.host.requests.borrow().last().unwrap().clone();
        let line = sent["extension"]["payload"]["line"].as_str().unwrap();
        let signed = SignedProtectedChange::from_line(line).unwrap();
        assert_eq!(signed.statement.nonce, "nonce-h");
    }
}

#[test]
fn without_to_the_direction_is_the_other_system() {
    let fake = HandFake::new("github");
    let outcome = fake.run("project hand-over --yes --to local");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(
        fake.host.verbs(),
        [
            "authority-handoff statement to-local",
            "authority-handoff run"
        ]
    );
    let fake = HandFake::new("github");
    assert_eq!(fake.run("project hand-over --yes").code, EXIT_DONE);
    assert_eq!(
        fake.host.verbs(),
        [
            "authority-handoff statement to-github",
            "authority-handoff statement to-local",
            "authority-handoff run"
        ]
    );
}

#[test]
fn a_refusal_of_the_host_is_printed() {
    let fake = HandFake::new("local").with_run(Err(RequestError::Refused(
        "Refused: lanes are in the middle of a job".into(),
    )));
    let outcome = fake.run("project hand-over --yes");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "Refused: lanes are in the middle of a job\n"
    );
    assert!(!outcome.stdout.contains("handed over"));
}

#[test]
fn a_connection_lost_after_the_run_says_the_result_is_unknown() {
    let fake = HandFake::new("local").with_run(Err(RequestError::Unreachable(
        "the connection closed".into(),
    )));
    let outcome = fake.run("project hand-over --yes");
    assert_eq!(outcome.code, EXIT_REFUSED, "{outcome:?}");
    assert_eq!(
        outcome.stderr,
        "project hand-over: the connection to the engine host was lost after the hand over was \
         sent, so the result is unknown; run `bongos project hand-over --dry-run` to see the \
         state\n",
        "{outcome:?}"
    );
    assert!(!outcome.stdout.contains("handed over"));
    assert_eq!(fake.host.verbs().last().unwrap(), "authority-handoff run");
}

#[test]
fn hand_over_is_also_written_as_two_words() {
    let words =
        |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
    assert_eq!(
        spell_hand_over(&words("--project p1 project hand over --dry-run")),
        words("--project p1 project hand-over --dry-run")
    );
    assert_eq!(
        spell_hand_over(&words("project hand-over")),
        words("project hand-over")
    );
    let fake = HandFake::new("local");
    let outcome = fake.run("project hand over --dry-run");
    assert_eq!(outcome.code, EXIT_DONE, "{outcome:?}");
    assert_eq!(outcome.stdout, format!("{HAND_PLAN}\n"));
}

#[test]
fn the_hand_over_needs_the_headless_setting() {
    let fake = HandFake {
        headless: false,
        ..HandFake::new("local")
    };
    for words in ["project hand-over --yes", "project hand over --dry-run"] {
        let outcome = fake.run(words);
        assert_eq!(outcome.code, EXIT_REFUSED, "{words}: {outcome:?}");
        assert_eq!(outcome.stderr, format!("{HEADLESS_OFF}\n"));
    }
    assert!(fake.log().is_empty(), "{:?}", fake.log());
}
