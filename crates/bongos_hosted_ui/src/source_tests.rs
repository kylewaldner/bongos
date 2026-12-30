//! Tests of what each command shows: the refusal under local authority, else its buffer.

use std::cell::Cell;

use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::HostedSettings;
use bongos_project_repo_model::authority::Provenance;

use crate::render::{StatusData, SyncData};
use bongos_lanes::github_host::HostedView;

use crate::source::{Command, HostedSource, RequirementsData, produce, produce_with_view};

const NOW: u64 = 1_000_000;

struct Fake {
    local: bool,
    reads: Cell<u32>,
    /// The order of the reads, by name.
    order: std::cell::RefCell<Vec<&'static str>>,
}

impl Fake {
    fn new(local: bool) -> Self {
        Self {
            local,
            reads: Cell::new(0),
            order: Default::default(),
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
            token_section: None,
        })
    }

    fn status(&self) -> Result<StatusData, String> {
        self.reads.set(self.reads.get() + 1);
        Ok(StatusData {
            settings: HostedSettings::default(),
            kinds: Vec::new(),
            fan: None,
            pass: None,
            verify: None,
            endings: Vec::new(),
            provenance: Provenance::Live,
            refresh_error: None,
            job_budget: false,
            held: None,
        })
    }

    fn sync(&self) -> Result<SyncData, String> {
        self.reads.set(self.reads.get() + 1);
        self.order.borrow_mut().push("sync");
        Err("the remote said no".to_string())
    }

    fn hosted_view(&self) -> Result<HostedView, String> {
        self.order.borrow_mut().push("view");
        Ok(HostedView::default())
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

#[test]
fn status_and_sync_read_the_hosted_view_for_the_views_after_their_own_read() {
    for command in [Command::Status, Command::Sync] {
        let source = Fake::new(false);
        let (buffer, view) = produce_with_view(command, &source, NOW);
        assert_eq!(
            buffer,
            produce(command, &Fake::new(false), NOW),
            "{command:?}"
        );
        assert_eq!(view, Some(Ok(HostedView::default())), "{command:?}");
        assert_eq!(source.order.borrow().last(), Some(&"view"), "{command:?}");
    }
    // A sync refreshes the shared state before the view is read.
    let source = Fake::new(false);
    produce_with_view(Command::Sync, &source, NOW);
    assert_eq!(*source.order.borrow(), ["sync", "view"]);
}

#[test]
fn requirements_and_local_authority_read_no_hosted_view() {
    let source = Fake::new(false);
    let (_, view) = produce_with_view(Command::Requirements, &source, NOW);
    assert_eq!(view, None);
    for command in COMMANDS {
        let source = Fake::new(true);
        let (buffer, view) = produce_with_view(command, &source, NOW);
        assert_eq!(buffer.text, format!("{AUTHORITY_REFUSAL}\n"));
        assert_eq!(view, None, "{command:?}");
        assert!(source.order.borrow().is_empty(), "{command:?}");
    }
}
