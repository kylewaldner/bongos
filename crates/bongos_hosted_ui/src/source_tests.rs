//! Tests of what each command shows: the refusal under local authority, else its buffer.

use std::cell::Cell;

use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::HostedSettings;
use bongos_project_repo_model::authority::Provenance;

use crate::render::{StatusData, SyncData};
use crate::source::{Command, HostedSource, RequirementsData, produce};

const NOW: u64 = 1_000_000;

struct Fake {
    local: bool,
    reads: Cell<u32>,
}

impl Fake {
    fn new(local: bool) -> Self {
        Self {
            local,
            reads: Cell::new(0),
        }
    }
}

impl HostedSource for Fake {
    fn local_authority(&self) -> bool {
        self.local
    }

    fn requirements(&self) -> Result<RequirementsData, String> {
        self.reads.set(self.reads.get() + 1);
        Ok(RequirementsData {
            list: Vec::new(),
            provenance: Provenance::Live,
        })
    }

    fn status(&self) -> Result<StatusData, String> {
        self.reads.set(self.reads.get() + 1);
        Ok(StatusData {
            settings: HostedSettings::default(),
            kinds: Vec::new(),
            pass: None,
            verify: None,
            provenance: Provenance::Live,
        })
    }

    fn sync(&self) -> Result<SyncData, String> {
        self.reads.set(self.reads.get() + 1);
        Err("the remote said no".to_string())
    }
}

const COMMANDS: [Command; 3] = [Command::Requirements, Command::Status, Command::Sync];

#[test]
fn under_local_authority_each_command_shows_the_refusal_and_reads_nothing() {
    for command in COMMANDS {
        let source = Fake::new(true);
        let buffer = produce(command, &source, NOW);
        assert_eq!(buffer.text, format!("{AUTHORITY_REFUSAL}\n"), "{command:?}");
        assert_eq!(source.reads.get(), 0, "{command:?} read nothing");
    }
}

#[test]
fn under_a_remote_authority_each_command_shows_its_own_buffer() {
    let titles: Vec<String> = COMMANDS
        .into_iter()
        .map(|command| produce(command, &Fake::new(false), NOW).title)
        .collect();
    assert_eq!(
        titles,
        ["GitHub requirements", "GitHub status", "GitHub sync"]
    );
    let requirements = produce(Command::Requirements, &Fake::new(false), NOW);
    assert_eq!(
        requirements.text,
        "no hosted lane kind is declared; nothing is required\n"
    );
    let status = produce(Command::Status, &Fake::new(false), NOW);
    assert!(
        status
            .text
            .contains("last pass\n    no pass was recorded\n")
    );
}

#[test]
fn a_read_that_fails_shows_its_error() {
    let buffer = produce(Command::Sync, &Fake::new(false), NOW);
    assert_eq!(buffer.title, "GitHub sync");
    assert_eq!(buffer.text, "the remote said no\n");
}
