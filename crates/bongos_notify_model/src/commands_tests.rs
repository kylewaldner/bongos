use std::sync::Mutex;

use super::*;
use crate::deliver::Chain;
use crate::event::{Event, Source};

struct FakeRunner {
    result: Result<(), CommandError>,
    calls: Mutex<Vec<(String, Vec<String>)>>,
}

impl FakeRunner {
    fn new(result: Result<(), CommandError>) -> Arc<Self> {
        Arc::new(Self {
            result,
            calls: Mutex::new(Vec::new()),
        })
    }
}

impl CommandRunner for FakeRunner {
    fn run(&self, program: &str, args: &[String]) -> Result<(), CommandError> {
        self.calls
            .lock()
            .unwrap()
            .push((program.to_string(), args.to_vec()));
        self.result.clone()
    }
}

fn note(title: &str, body: &str, sound: bool) -> Notification {
    Notification::from_event(
        &Event {
            source: Source::Runs,
            kind: None,
            title: title.into(),
            body: body.into(),
            target: None,
            key: "k".into(),
        },
        sound,
    )
}

#[test]
fn notify_send_puts_text_after_double_dash() {
    let args = notify_send_args(&note("-rf", "body", true));
    let dash = args.iter().position(|a| a == "--").unwrap();
    assert_eq!(&args[dash + 1..], ["-rf", "body"]);
    assert!(args.contains(&"--app-name=bongos".to_string()));
    assert!(args.contains(&"--icon=bongos".to_string()));
    assert!(args.contains(&"--hint=string:sound-name:message-new-instant".to_string()));
    let quiet = notify_send_args(&note("t", "b", false));
    assert!(quiet.contains(&"--hint=boolean:suppress-sound:true".to_string()));
    assert!(!quiet.iter().any(|a| a.contains("sound-name")));
}

#[test]
fn osascript_escapes_and_adds_sound_only_when_on() {
    let args = osascript_args(&note("a\"b", "c\\d \"e\"", false));
    assert_eq!(args[0], "-e");
    assert_eq!(
        args[1],
        "display notification \"c\\\\d \\\"e\\\"\" with title \"a\\\"b\""
    );
    let loud = osascript_args(&note("t", "b", true));
    assert!(loud[1].ends_with(" sound name \"default\""));
}

#[test]
fn osascript_text_never_contains_newlines() {
    let script = &osascript_args(&note("t", "one\ntwo\rthree", false))[1];
    assert!(!script.contains('\n') && !script.contains('\r'));
}

#[test]
fn missing_command_is_command_missing() {
    let sink = NotifySendSink::new(FakeRunner::new(Err(CommandError::NotFound)));
    assert_eq!(
        sink.deliver(&note("t", "b", false)),
        Err(Undelivered::CommandMissing)
    );
}

#[test]
fn spawn_error_is_failed_and_chain_tries_next() {
    let bad = FakeRunner::new(Err(CommandError::Other("boom".into())));
    let good = FakeRunner::new(Ok(()));
    let n = note("t", "b", false);
    assert_eq!(
        NotifySendSink::new(bad.clone()).deliver(&n),
        Err(Undelivered::Failed("boom".into()))
    );
    let chain = Chain::new(vec![
        Arc::new(NotifySendSink::new(bad)),
        Arc::new(OsascriptSink::new(good.clone())),
    ]);
    assert_eq!(chain.deliver(&n), Ok(()));
    assert_eq!(good.calls.lock().unwrap()[0].0, "osascript");
}
