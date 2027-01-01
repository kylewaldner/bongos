use super::*;

#[test]
fn every_class_round_trips_through_its_code() {
    let classes = [
        ExitClass::Done,
        ExitClass::Refused,
        ExitClass::Usage,
        ExitClass::HostStart,
        ExitClass::Protocol,
        ExitClass::Pending,
    ];
    for (code, class) in (0..=5).zip(classes) {
        assert_eq!(class.code(), code);
        assert_eq!(ExitClass::from_code(code), Some(class));
    }
    assert_eq!(ExitClass::from_code(6), None);
    assert_eq!(ExitClass::from_code(-1), None);
}

#[test]
fn done_and_fail_add_one_newline_only_when_missing() {
    assert_eq!(CommandOutput::done("ok").stdout, "ok\n");
    assert_eq!(CommandOutput::done("ok\n").stdout, "ok\n");
    assert_eq!(CommandOutput::done("").stdout, "");
    let failed = CommandOutput::fail(ExitClass::Refused, "no");
    assert_eq!((failed.code, failed.stderr.as_str()), (1, "no\n"));
    assert_eq!(failed.stdout, "");
    assert_eq!(failed.class(), Some(ExitClass::Refused));
    assert_eq!(CommandOutput::fail(ExitClass::Usage, "no\n").stderr, "no\n");
    assert_eq!(CommandOutput::fail(ExitClass::Usage, "").stderr, "");
}

#[test]
fn message_keeps_the_text_as_given() {
    let ok = CommandOutput::message(0, "text");
    assert_eq!((ok.stdout.as_str(), ok.stderr.as_str()), ("text", ""));
    let bad = CommandOutput::message(9, "text\n\n");
    assert_eq!((bad.stdout.as_str(), bad.stderr.as_str()), ("", "text\n\n"));
    assert_eq!(bad.class(), None);
}

#[test]
fn display_is_stderr_and_the_output_downcasts_from_anyhow() {
    let output = CommandOutput::fail(ExitClass::HostStart, "not ready");
    assert_eq!(output.to_string(), "not ready\n");
    let error = anyhow::Error::new(output.clone());
    assert_eq!(error.downcast_ref::<CommandOutput>(), Some(&output));
}
