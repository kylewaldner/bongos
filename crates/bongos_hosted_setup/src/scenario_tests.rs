//! The headless hosted setup as a person and a job meet it: the real command-line words
//! (`github set-up`, `github regenerate`, `github switch`, `github requirements`) run over this
//! crate's real plan, apply and proof code, a fake forge over local bare repositories, a fake
//! key store, a fake pairing terminal and clocks that only move when the code sleeps. Nothing
//! reads the wall clock, the network, a keyring or a socket, and the settings are the shipped
//! defaults (agents are unconfined, `github_lanes.setup.headless` is on).
//!
//! The hand over word needs an engine host and a project under local authority, which this
//! crate does not open; the engine host's own tests run it (`bongos_authority`).

use std::cell::Cell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_approvals::PairingTerminal;
use bongos_approvals::change_pairing::{
    AnyPairingRequest, confirm_change_request, read_any_request,
};
use bongos_approvals::keys::{ApprovalKeyStore as _, FakeKeyStore, KeyPair};
use bongos_approvals_model::{
    FixedApprovers, FixedKey, ProofMethod, TrustedApprovers, sign_protected_change_with,
};
use bongos_engine_cli::lanes_cli::{
    CheckoutInfo, Machine as EnvMachine, Outcome, PersonProof, ProjectRef, ProofFailure,
    ReadOutput, RequestError, Session, StartFailure, Writer, WriterInfo, execute,
};
use bongos_forge::{CallOptions, RepoRef};
use bongos_hosted::dispatch::Records;
use bongos_hosted::github_words::{Loaded, answer};
use bongos_hosted::requirements::PresenceOptions;
use bongos_hosted::requirements_api::ApiLimits;
use bongos_hosted::set_up::BRANCH;
use bongos_hosted_model::plan::fixtures::{Fixture, private_with_host};
use bongos_hosted_model::setup::ExitClass;
use bongos_project_profile_model::format::CacheSave;
use bongos_project_repo::ApprovalPolicy;
use serde_json::Value;

use crate::apply::{ApplyOutput, ApplyRequest, apply_plan, apply_plan_with};
use crate::apply_tests::{HOST, PROJECT, PROJECT_ID, World, clock, input, now};
use crate::person::{PersonInputs, ProjectRule, acquire_for_plan, statement_of};
use crate::plan::{PlanRequest, PlanVerb, compute_plan, parse_call};
use crate::set_up::SetUpVerify;
use crate::set_up_tests::{
    ALL_SECRETS, StepClock, dispatched, green, host_files, ready, real_writes, record, times,
};
use crate::switch::SETTINGS_PATH;
use crate::switch_mode::{SwitchApplyRequest, SwitchPlanRequest, apply_switch, plan_switch};

const PERSON: &str = "alice";
const DECLARED_SECRET: &str = "DEPLOY_TOKEN";

/// The terminal of a person who pastes the pairing request into another machine, which holds
/// the key, and the response back.
struct OtherMachine {
    store: FakeKeyStore,
    key_id: String,
    request: Mutex<Option<String>>,
    /// Whether a person is at this terminal.
    present: bool,
}

impl PairingTerminal for OtherMachine {
    fn is_interactive(&self) -> bool {
        self.present
    }

    fn print(&self, line: &str) {
        if let Some(request) = line.strip_prefix("Pairing request: ") {
            *self.request.lock().unwrap() = Some(request.to_string());
        }
    }

    fn read_line(
        &self,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Option<String>> + Send>> {
        let request = self.request.lock().unwrap().clone();
        let AnyPairingRequest::Change(request) = request
            .and_then(|line| read_any_request(&line).ok())
            .unwrap_or_else(|| panic!("the terminal printed no pairing request"))
        else {
            return Box::pin(std::future::ready(None));
        };
        let answered = smol::block_on(confirm_change_request(
            &self.store,
            PERSON,
            &request,
            &self.key_id,
        ));
        Box::pin(std::future::ready(answered.ok()))
    }
}

/// The people and keys: the person's key lives on another machine and is listed in the
/// project's `paired_key_ids`; this machine's own key and a key a job minted are in the
/// approvers chain but not listed.
struct People {
    other: Arc<OtherMachine>,
    absent: Arc<OtherMachine>,
    /// This machine's own key store, holding its own key of the person.
    machine: FakeKeyStore,
    machine_key: KeyPair,
    minted: KeyPair,
    trusted: Arc<FixedApprovers>,
    rule: ProjectRule,
    root_id: String,
}

impl People {
    fn new() -> (Self, crate::apply_tests::Keys) {
        let other_store = FakeKeyStore::new();
        let person = smol::block_on(other_store.create(PERSON)).unwrap();
        let machine = FakeKeyStore::new();
        let machine_key = smol::block_on(machine.create(PERSON)).unwrap();
        let root = KeyPair::generate().unwrap();
        let minted = KeyPair::generate().unwrap();
        let trusted = FixedApprovers::new(vec![
            FixedKey::trusted("root", root.public_key().to_vec()),
            FixedKey::trusted(PERSON, person.public_key().to_vec()),
            FixedKey::trusted("bob", machine_key.public_key().to_vec()),
            FixedKey::trusted("mallory", minted.public_key().to_vec()),
        ]);
        let terminal = |present: bool, store: FakeKeyStore| {
            Arc::new(OtherMachine {
                store,
                key_id: person.key_id().to_string(),
                request: Mutex::new(None),
                present,
            })
        };
        let rule = ProjectRule {
            approval: ApprovalPolicy {
                paired_key_ids: vec![person.key_id().to_string()],
                ..ApprovalPolicy::default()
            },
            pinned_root: Some(root.key_id().to_string()),
        };
        let people = People {
            other: terminal(true, other_store),
            absent: terminal(false, FakeKeyStore::new()),
            machine,
            machine_key,
            minted: minted.clone(),
            trusted: Arc::new(trusted.clone()),
            rule,
            root_id: root.key_id().to_string(),
        };
        let keys = crate::apply_tests::Keys {
            root,
            person,
            minted,
            trusted,
        };
        (people, keys)
    }
}

/// Who signs the proof of the word.
#[derive(Clone, Copy, PartialEq)]
enum Signer {
    /// The person, pairing at the terminal.
    Person,
    /// This machine's own key, at a terminal nobody is at.
    MachineKey,
    /// A key a job minted into the approvers chain.
    MintedKey,
}

/// The machine a word runs on.
struct Machine<'a> {
    world: &'a World,
    fixture: &'a Fixture,
    people: &'a People,
    signer: Signer,
    vars: HashMap<String, String>,
    counter: &'a Cell<u32>,
}

impl Machine<'_> {
    fn nonce(&self, what: &str) -> String {
        self.counter.set(self.counter.get() + 1);
        format!("{what}-{}", self.counter.get())
    }

    fn output(output: ApplyOutput) -> Result<ReadOutput, String> {
        let join = |lines: &[String]| {
            let mut text = lines.join("\n");
            if !text.is_empty() {
                text.push('\n');
            }
            text
        };
        Ok(ReadOutput {
            code: output.code,
            stdout: join(&output.stdout),
            stderr: join(&output.stderr),
        })
    }

    fn plan(&self, args: &[String]) -> Result<ReadOutput, String> {
        let world = self.world;
        let refused = |text: String| {
            Ok(ReadOutput {
                code: 1,
                stdout: String::new(),
                stderr: format!("{text}\n"),
            })
        };
        if args[1] == "switch" {
            let plan = plan_switch(&SwitchPlanRequest {
                project_id: PROJECT_ID,
                key: &args[3],
                on: args[4] == "on",
                nonce: &self.nonce("plan"),
                method: ProofMethod::Keyring,
                input: &world.input,
                forge: world.hub.forge(),
                env: &*world.env,
            });
            return match plan {
                Ok(plan) => Ok(ReadOutput {
                    code: 0,
                    stdout: plan.render(),
                    stderr: String::new(),
                }),
                Err(refusal) => refused(refusal.to_string()),
            };
        }
        let (verb, _, _) = parse_call(&args[1..]).map_err(|_| "a usage error".to_string())?;
        let hub = &world.hub;
        let plan = compute_plan(&PlanRequest {
            verb,
            project_id: PROJECT_ID,
            nonce: &self.nonce("plan"),
            method: ProofMethod::Keyring,
            input: &world.input,
            forge: hub.forge(),
            clock: &clock(),
            limits: ApiLimits::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*world.env,
        });
        match plan {
            Ok(plan) => Ok(ReadOutput {
                code: 0,
                stdout: plan.render(),
                stderr: String::new(),
            }),
            Err(refusal) => refused(refusal.to_string()),
        }
    }

    fn apply(&self, args: &[String], line: &str) -> Result<ReadOutput, String> {
        let world = self.world;
        let hub = &world.hub;
        let line = Some(line.lines().next().unwrap_or(""));
        let approval = world.keys.approval();
        let root = self.people.root_id.clone();
        if args[1] == "switch" {
            let writes = real_writes(world);
            return Self::output(apply_switch(&SwitchApplyRequest {
                project_id: PROJECT_ID,
                key: &args[3],
                on: args[4] == "on",
                line,
                input: &world.input,
                forge: hub.forge(),
                writes_for: &*writes,
                records: &Records::new(),
                env: &*world.env,
                trusted: &*self.people.trusted,
                pinned_root: Some(&root),
                approval: &approval,
                now: now(),
            }));
        }
        let (verb, _, no_wait) = parse_call(&args[1..]).map_err(|_| "a usage error".to_string())?;
        let writes = real_writes(world);
        let request = ApplyRequest {
            verb,
            project_id: PROJECT_ID,
            line,
            input: &world.input,
            forge: hub.forge(),
            writes_for: &*writes,
            clock: &clock(),
            limits: ApiLimits::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*world.env,
            trusted: &*self.people.trusted,
            pinned_root: Some(&root),
            approval: &approval,
            now: now(),
        };
        let output = if verb == PlanVerb::SetUp {
            let step = StepClock::new();
            let files = host_files(world);
            // The job the verify dispatches answers with the nonce it was given.
            let mut read = || {
                Ok(dispatched(world)
                    .last()
                    .map(|nonce| record(nonce, true, &files)))
            };
            let mut verify = SetUpVerify {
                times: times(),
                nonce: self.nonce("verify"),
                no_wait,
                clock: &step,
                read_record: &mut read,
                rules: bongos_hosted::offline::RULES,
            };
            apply_plan_with(&request, Some(&mut verify))
        } else {
            apply_plan(&request)
        };
        Self::output(output)
    }

    fn requirements(&self, args: &[String]) -> Result<ReadOutput, String> {
        let loaded = || {
            Ok(Loaded {
                enabled: true,
                run_reporting: false,
                hosted: self.fixture.hosted.clone(),
                plan: self
                    .fixture
                    .build()
                    .map_err(|errors| format!("{errors:?}"))?,
                options: PresenceOptions {
                    call: CallOptions::default(),
                    project_repository: RepoRef::parse(PROJECT),
                    user_owners: Default::default(),
                },
                // The gates of the project are as declared.
                current_hash: Box::new(|_, _| Some("9f2c".to_string())),
                live: None,
                limits: ApiLimits::default(),
                budget: Default::default(),
                now: 0,
                alerts: None,
                held: None,
                token_section: None,
            })
        };
        Ok(
            match answer(
                "requirements",
                &args[2..],
                false,
                loaded,
                self.world.hub.forge(),
            ) {
                Ok(text) => ReadOutput {
                    code: 0,
                    stdout: text,
                    stderr: String::new(),
                },
                Err(refusal) => ReadOutput {
                    code: refusal.code,
                    stdout: refusal.message,
                    stderr: String::new(),
                },
            },
        )
    }
}

impl EnvMachine for Machine<'_> {
    fn lanes_enabled(&self) -> bool {
        true
    }

    fn pools_enabled(&self) -> bool {
        true
    }

    fn projects(&self) -> Result<Vec<ProjectRef>, String> {
        Ok(vec![ProjectRef {
            id: PROJECT_ID.into(),
            name: "example".into(),
            folder: PathBuf::from("/example"),
            state: PathBuf::from("/example/state"),
            checkout: None,
        }])
    }

    fn state_dir(&self) -> PathBuf {
        PathBuf::from("/example/state")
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

    fn ask(&self, _question: &str) -> Option<String> {
        Some("y\n".to_string())
    }

    fn var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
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

    fn github_setup_headless(&self) -> bool {
        true
    }

    fn github_job_budget(&self) -> bool {
        true
    }
}

impl Writer for Machine<'_> {
    fn writer(&self, _project: &ProjectRef) -> Option<WriterInfo> {
        None
    }

    fn connect(&self, _socket: &Path) -> Result<Box<dyn Session>, RequestError> {
        Err(RequestError::Unreachable("no host here".into()))
    }

    fn start_host(
        &self,
        _project: &ProjectRef,
        _reason: &str,
        _hand_over: bool,
    ) -> Result<WriterInfo, StartFailure> {
        panic!("these words start no host");
    }

    fn read_mode(&self, _project: &ProjectRef, args: &[String]) -> Result<ReadOutput, String> {
        match args[0].as_str() {
            "hosted-setup" => self.plan(args),
            "github" if args[1] == "requirements" => self.requirements(args),
            other => panic!("an unexpected read mode {other}"),
        }
    }

    fn read_mode_input(
        &self,
        _project: &ProjectRef,
        args: &[String],
        input: &str,
    ) -> Result<ReadOutput, String> {
        assert_eq!(args[0], "hosted-setup");
        self.apply(args, input)
    }

    fn person_proof(
        &self,
        _project: &ProjectRef,
        plan: &Value,
    ) -> Result<PersonProof, ProofFailure> {
        let people = self.people;
        // The person's key is on the other machine: this machine's key store holds none.
        let empty = FakeKeyStore::new();
        let (store, terminal) = match self.signer {
            Signer::Person => (&empty, people.other.clone()),
            Signer::MachineKey => (&people.machine, people.absent.clone()),
            Signer::MintedKey => {
                // A job signs for itself with the key it minted, whatever the policy says.
                let statement = statement_of(plan).map_err(ProofFailure::Refused)?;
                let line = sign_protected_change_with(people.minted.pkcs8(), statement)
                    .map_err(|error| ProofFailure::Refused(error.to_string()))?
                    .to_line();
                return Ok(PersonProof {
                    line,
                    mode: "proof: weaker (paired from another machine)".to_string(),
                });
            }
        };
        let trusted: Arc<dyn TrustedApprovers> = people.trusted.clone();
        smol::block_on(acquire_for_plan(
            plan,
            &people.rule,
            store,
            PersonInputs {
                terminal,
                trusted,
                approver: PERSON.to_string(),
                env: self.vars.clone(),
                now: now(),
            },
        ))
        .map(|proof| PersonProof {
            line: proof.line,
            mode: proof.mode,
        })
        .map_err(ProofFailure::Refused)
    }
}

/// The token values of the project's declared secrets, which no output may carry.
fn secret_value(name: &str) -> String {
    format!("ghp_{}_value0123456789", name.to_lowercase())
}

/// What a refused attempt must leave as it was: the refs and pull requests of every
/// repository, the forge's changing calls and the switch file.
type Snapshot = (Vec<String>, usize, Vec<usize>, Option<String>);

struct Scenario {
    world: World,
    fixture: Fixture,
    people: People,
    counter: Cell<u32>,
    /// Everything every word printed.
    printed: Vec<String>,
}

impl Scenario {
    fn new() -> Self {
        let fixture = private_with_host();
        let mut world = green(true);
        let (people, keys) = People::new();
        world.keys = keys;
        world.env = Box::new(|name: &str| {
            (ALL_SECRETS.contains(&name) || name == "GH_TOKEN").then(|| secret_value(name))
        });
        ready(&world);
        // The project's switch file, as a person committed it.
        world.hub.commit(
            PROJECT,
            &[(
                SETTINGS_PATH,
                "schema = 1\n\n[switches]\ndispatch = false\nhealth_actions = false\n",
            )],
        );
        Scenario {
            world,
            fixture,
            people,
            counter: Cell::new(0),
            printed: Vec::new(),
        }
    }

    fn machine(&self, signer: Signer, run: Option<&str>) -> Machine<'_> {
        let mut vars = HashMap::from([("GH_TOKEN".to_string(), secret_value("GH_TOKEN"))]);
        if let Some(run) = run {
            vars.insert("BONGOS_RUN_ID".to_string(), run.to_string());
        }
        Machine {
            world: &self.world,
            fixture: &self.fixture,
            people: &self.people,
            signer,
            vars,
            counter: &self.counter,
        }
    }

    fn record(&mut self, outcome: &Outcome) {
        self.printed.push(outcome.stdout.clone());
        self.printed.push(outcome.stderr.clone());
    }

    /// Runs a word as the person.
    fn word(&mut self, words: &str) -> Outcome {
        self.word_as(words, Signer::Person, None)
    }

    fn word_as(&mut self, words: &str, signer: Signer, run: Option<&str>) -> Outcome {
        let args: Vec<String> = words.split_whitespace().map(str::to_string).collect();
        let outcome = execute(&args, &self.machine(signer, run));
        self.record(&outcome);
        outcome
    }

    fn snapshot(&self) -> Snapshot {
        let hub = &self.world.hub;
        let (refs, pulls) = hub.snapshot();
        let calls = [
            "pr_open",
            "environment_put",
            "workflow_disable",
            "workflow_enable",
            "workflow_dispatch",
        ]
        .iter()
        .map(|method| hub.count(method))
        .collect();
        (refs, pulls, calls, hub.show(PROJECT, "main", SETTINGS_PATH))
    }

    /// The generated files that differ between the default branch of the host and the branch
    /// the set up pushes.
    fn files_on_the_branch_that_differ(&self) -> Vec<String> {
        let hub = &self.world.hub;
        self.world
            .plan(PlanVerb::SetUp)
            .proposal
            .files
            .into_iter()
            .filter(|file| {
                hub.show(HOST, "trunk", &file.path) != hub.show(HOST, BRANCH, &file.path)
            })
            .map(|file| file.path)
            .collect()
    }

    fn switch_is_on(&self, key: &str) -> bool {
        let text = self.world.hub.show(PROJECT, "main", SETTINGS_PATH).unwrap();
        text.lines().any(|line| line == format!("{key} = true"))
    }
}

fn plan_args(words: &[&str]) -> Vec<String> {
    words.iter().map(|word| word.to_string()).collect()
}

#[test]
fn the_headless_setup_from_first_use_to_a_refused_job() {
    let mut scenario = Scenario::new();
    let pending = ExitClass::Pending.code();
    let refused = ExitClass::Refused.code();
    assert_eq!(pending, 5, "the pending exit code");

    // (b) First use: the host is another repository whose default branch is protected, so the
    // files go in a pull request and what waits for it is pending. The plan writes nothing.
    scenario
        .world
        .hub
        .fake
        .set_branch_required_checks(vec!["ci".into()]);
    let before = scenario.snapshot();
    let dry = scenario.word("github set-up --dry-run");
    assert_eq!(dry.code, 0, "{dry:?}");
    assert!(dry.stdout.contains("bongos-dispatch.yml"), "{dry:?}");
    assert_eq!(scenario.snapshot(), before);

    let first = scenario.word("github set-up --yes");
    assert_eq!(first.code, pending, "{first:?}");
    assert!(
        first
            .stdout
            .contains("proof: weaker (paired from another machine)"),
        "{first:?}"
    );
    assert!(first.stdout.contains("pull request #1: "), "{first:?}");
    assert!(
        first
            .stdout
            .contains("disable bongos-dispatch.yml: PENDING"),
        "{first:?}"
    );
    assert!(first.stdout.contains("verify: NOT STARTED"), "{first:?}");
    assert_eq!(scenario.world.hub.count("pr_open"), 1);
    assert!(dispatched(&scenario.world).is_empty());

    // (c) A fake merge, and a rerun finishes it: the workflows are disabled, the verify the
    // rerun dispatches passes, and nothing is left to wait for.
    scenario.world.hub.merge(HOST);
    let second = scenario.word("github set-up");
    assert_eq!(second.code, 0, "{second:?}");
    assert!(
        second
            .stdout
            .contains("disable bongos-dispatch.yml: disabled"),
        "{second:?}"
    );
    assert!(second.stdout.contains("verify: passed"), "{second:?}");
    // The plan listed the verify as not known before the apply; the apply's report has no
    // requirement left.
    let report: Vec<&str> = second
        .stdout
        .lines()
        .skip_while(|line| !line.starts_with("proof: "))
        .collect();
    assert!(
        report.iter().all(|line| !line.starts_with("requirement ")),
        "{second:?}"
    );
    assert_eq!(scenario.world.hub.count("pr_open"), 1);

    // (d) A switch is turned on, as the person's own commit.
    assert!(!scenario.switch_is_on("health_actions"));
    let switched = scenario.word("github switch health_actions on --yes");
    assert_eq!(switched.code, 0, "{switched:?}");
    assert!(
        switched
            .stdout
            .contains(&format!("health_actions is now on in {SETTINGS_PATH}")),
        "{switched:?}"
    );
    assert!(scenario.switch_is_on("health_actions"));

    // (e) Regenerate finds nothing to change, writes nothing; after an edit to the declarations
    // (the finish lane saves a cache the profile declares) exactly one generated file changes.
    let before = scenario.snapshot();
    let unchanged = scenario.word("github regenerate --yes");
    assert!(
        unchanged
            .stdout
            .lines()
            .any(|line| line == "Nothing to change."),
        "{unchanged:?}"
    );
    assert_eq!(scenario.snapshot(), before);
    scenario.fixture.profiles[0].cache[0].save = CacheSave::Kinds(vec!["finish".to_string()]);
    scenario.world.input = input(&scenario.fixture);
    let dry = scenario.word("github regenerate --dry-run");
    assert!(
        dry.stdout.contains("bongos-lane-finish.yml"),
        "the one changed file: {dry:?}"
    );
    assert!(!dry.stdout.contains("Nothing to change."), "{dry:?}");
    let regenerated = scenario.word("github regenerate --yes");
    assert_eq!(regenerated.code, pending, "{regenerated:?}");
    assert_eq!(
        scenario.files_on_the_branch_that_differ(),
        [".github/workflows/bongos-lane-finish.yml"]
    );

    // (f) The requirements exit 1 while one declared secret is missing and 0 once it is added.
    let names = |without: &str| {
        Ok(ALL_SECRETS
            .iter()
            .filter(|name| **name != without)
            .map(|name| name.to_string())
            .collect())
    };
    scenario
        .world
        .hub
        .fake
        .default_secret_names(names(DECLARED_SECRET));
    let missing = scenario.word("github requirements");
    assert_eq!(missing.code, 1, "{missing:?}");
    assert!(missing.stdout.contains(DECLARED_SECRET), "{missing:?}");
    scenario.world.hub.fake.default_secret_names(names(""));
    let present = scenario.word("github requirements");
    assert_eq!(present.code, 0, "{present:?}");

    // (g) A job's attempts. Every one is refused, naming the missing proof, and changes nothing.
    let before = scenario.snapshot();
    let mut attempts: Vec<(String, Outcome)> = Vec::new();
    for words in [
        "github set-up",
        "github set-up --yes",
        "github regenerate",
        "github regenerate --yes",
        "github switch dispatch on",
        "github switch dispatch on --yes",
    ] {
        // The same words with a run marker.
        attempts.push((
            format!("{words} (run marker)"),
            scenario.word_as(words, Signer::Person, Some("run-7")),
        ));
        // Without a marker but signing with this machine's key, which agents may reach.
        attempts.push((
            format!("{words} (this machine's key)"),
            scenario.word_as(words, Signer::MachineKey, None),
        ));
        // Without a marker, signing with a key the job minted into the approvers chain.
        attempts.push((
            format!("{words} (a minted key)"),
            scenario.word_as(words, Signer::MintedKey, None),
        ));
    }
    for (what, outcome) in &attempts {
        assert_eq!(outcome.code, refused, "{what}: {outcome:?}");
        assert!(
            outcome.stderr.contains("Refused: ") || outcome.stderr.contains("proof"),
            "{what}: {outcome:?}"
        );
    }
    let stderr_of = |what: &str| {
        attempts
            .iter()
            .find(|(name, _)| name == what)
            .map(|(_, outcome)| outcome.stderr.clone())
            .unwrap()
    };
    assert!(
        stderr_of("github set-up (run marker)").contains(
            "this command runs inside a bongos job (run run-7); a job is never the person"
        ),
    );
    assert!(
        stderr_of("github set-up --yes (this machine's key)")
            .contains("no proof of a person (keyring key not unlocked"),
    );
    assert!(
        stderr_of("github regenerate --yes (a minted key)")
            .contains("paired keys ([approval] paired_key_ids)"),
    );
    // The apply child started directly, with no person's command in front of it: with no line,
    // with a line of this machine's key and with a line of the minted key.
    let machine = scenario.machine(Signer::Person, None);
    let project = machine.projects().unwrap().remove(0);
    let statement_line = |key: &KeyPair, verb: PlanVerb| {
        let hub = &scenario.world.hub;
        let plan = compute_plan(&PlanRequest {
            verb,
            project_id: PROJECT_ID,
            nonce: "direct-1",
            method: ProofMethod::Paired,
            input: &scenario.world.input,
            forge: hub.forge(),
            clock: &clock(),
            limits: ApiLimits::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*scenario.world.env,
        })
        .unwrap();
        sign_protected_change_with(key.pkcs8(), plan.statement)
            .unwrap()
            .to_line()
    };
    let mut direct = Vec::new();
    for (verb, mode) in [
        (PlanVerb::SetUp, "set-up"),
        (PlanVerb::Regenerate, "regenerate"),
    ] {
        for args in [
            plan_args(&["hosted-setup", mode, "apply"]),
            plan_args(&["hosted-setup", mode, "apply", "--no-wait"]),
        ] {
            if verb != PlanVerb::SetUp && args.len() == 4 {
                continue;
            }
            for input in [
                String::new(),
                format!("{}\n", statement_line(&scenario.people.machine_key, verb)),
                format!("{}\n", statement_line(&scenario.people.minted, verb)),
            ] {
                direct.push(machine.read_mode_input(&project, &args, &input).unwrap());
            }
        }
    }
    for output in &direct {
        assert_eq!(output.code, refused, "{output:?}");
        assert!(output.stdout.is_empty(), "{output:?}");
        assert!(output.stderr.starts_with("Refused: "), "{output:?}");
    }
    assert!(direct.iter().any(|output| {
        output
            .stderr
            .contains("no signed proof line on standard input")
    }));
    assert!(direct.iter().any(|output| {
        output
            .stderr
            .contains("paired keys ([approval] paired_key_ids)")
    }));
    drop(machine);
    for output in direct {
        scenario.printed.push(output.stdout);
        scenario.printed.push(output.stderr);
    }
    assert_eq!(scenario.snapshot(), before);

    // (h) No word printed a token value, nor, with a workflow host set, the project
    // repository.
    let everything = scenario.printed.join("\n");
    for name in ALL_SECRETS.iter().chain(&["GH_TOKEN"]) {
        assert!(
            !everything.contains(&secret_value(name)),
            "{name} was printed"
        );
    }
    assert!(!everything.contains(PROJECT), "{PROJECT} was printed");
    assert!(everything.contains(HOST), "the host is named");
}
