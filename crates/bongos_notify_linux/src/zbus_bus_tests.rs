use super::*;

#[test]
fn service_unknown_and_no_owner_map_to_no_daemon() {
    for name in [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.NameHasNoOwner",
    ] {
        assert_eq!(classify_method_error(name, None), Undelivered::NoDaemon);
    }
}

#[test]
fn other_errors_keep_their_text() {
    assert_eq!(
        classify_method_error("org.example.Broken", Some("it broke")),
        Undelivered::Failed("org.example.Broken: it broke".to_string())
    );
    assert_eq!(
        classify_method_error("org.example.Broken", None),
        Undelivered::Failed("org.example.Broken".to_string())
    );
}
