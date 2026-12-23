//! The headless set up words with a fake machine: the read mode's plan and apply are canned, and
//! the proof of a person is acquired by the real person command code over a fake key store and no
//! terminal to pair from.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

use bongos_approvals::keys::{ApprovalKeyStore as _, FakeKeyStore, KeyPair};
use bongos_approvals::person_command::{AcquireSettings, NoPairing, acquire, proof_policy};
use bongos_approvals_model::{
    FixedApprovers, FixedKey, ProofMethod, ProofVerb, ProtectedChangeStatement,
    SignedProtectedChange,
};
use bongos_hosted_model::setup::ExitClass;
use bongos_project_repo_model::checks::ApprovalPolicy;
use chrono::{DateTime, Utc};
use futures::executor::block_on;
use serde_json::{Value, json};

use super::{DECLINED, HEADLESS_OFF, spell_set_up};
use crate::lanes_cli::{
    EXIT_DONE, EXIT_HOST_START, EXIT_PENDING, EXIT_REFUSED, EXIT_USAGE, Env, Outcome, PersonProof,
    ProjectRef, ProofFailure, ReadOutput, RequestError, Session, StartFailure, WriterInfo, execute,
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

impl Env for Fake {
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
        let store = FakeKeyStore::new();
        let key = block_on(store.create(APPROVER)).unwrap();
        store.set_unavailable(self.store_unavailable);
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
            statement(),
            &store,
            &NoPairing,
            &AcquireSettings {
                approver: APPROVER,
                policy: &policy,
                env: &self.process_env,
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

    fn var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
    }

    fn show(&self, text: &str) -> bool {
        if self.shows {
            self.log.borrow_mut().push(format!("show {text}"));
        }
        self.shows
    }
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
