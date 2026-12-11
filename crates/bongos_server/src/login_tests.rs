//! Starting at login: what the toggle writes and runs on each platform, and the first-run offer.

use std::path::Path;
use std::sync::Arc;

use bongos_server_model::login_files::{
    autostart_relative_path, launch_agent_relative_path, render_autostart_entry,
    render_launch_agent, render_systemd_unit, systemd_unit_relative_path,
};
use db::AppDatabase;
use db::kvp::KeyValueStore;
use gpui::TestAppContext;

use crate::login::test_host::FakeLoginHost;
use crate::login::{
    LOGIN_OFFERED_KEY, LOGIN_QUESTION, LoginConfig, LoginHost, Platform, set_setup, toggle_login,
};
use crate::offer_login_at_first_window;
use crate::offer_tests::{answer, init_test, open_question};
use crate::session_tests::open_window;

const CHANNEL: &str = "testing";

fn config(home: &Path, platform: Platform) -> LoginConfig {
    LoginConfig {
        home: home.to_path_buf(),
        cli: Path::new("/opt/bongos/bin/cli").to_path_buf(),
        channel: CHANNEL.to_string(),
        platform,
    }
}

fn fake(systemd: bool) -> Arc<FakeLoginHost> {
    Arc::new(FakeLoginHost {
        systemd,
        ..Default::default()
    })
}

#[test]
fn test_toggle_on_writes_the_systemd_unit_and_enables_it() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path(), Platform::Linux);
    let host = fake(true);

    assert!(toggle_login(&config, host.as_ref()).unwrap());

    let unit = std::fs::read_to_string(home.path().join(systemd_unit_relative_path(CHANNEL)));
    assert_eq!(unit.unwrap(), render_systemd_unit(&config.cli, CHANNEL));
    assert!(!home.path().join(autostart_relative_path(CHANNEL)).exists());
    assert_eq!(
        host.calls(),
        vec!["systemctl --user Enable bongos-testing.service"]
    );
}

#[test]
fn test_without_systemd_the_autostart_entry_is_written() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path(), Platform::Linux);
    let host = fake(false);

    assert!(toggle_login(&config, host.as_ref()).unwrap());

    let entry = std::fs::read_to_string(home.path().join(autostart_relative_path(CHANNEL)));
    assert_eq!(entry.unwrap(), render_autostart_entry(&config.cli, CHANNEL));
    assert!(
        !home
            .path()
            .join(systemd_unit_relative_path(CHANNEL))
            .exists()
    );
    assert_eq!(host.calls(), Vec::<String>::new());
}

#[test]
fn test_toggle_off_removes_the_file_and_disables_the_unit() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path(), Platform::Linux);
    let host = fake(true);
    assert!(toggle_login(&config, host.as_ref()).unwrap());

    assert!(!toggle_login(&config, host.as_ref()).unwrap());

    assert!(
        !home
            .path()
            .join(systemd_unit_relative_path(CHANNEL))
            .exists()
    );
    assert_eq!(
        host.calls(),
        vec![
            "systemctl --user Enable bongos-testing.service",
            "systemctl --user Disable bongos-testing.service",
        ]
    );
}

#[test]
fn test_macos_writes_the_launch_agent_plist() {
    let home = tempfile::tempdir().unwrap();
    let config = config(home.path(), Platform::MacOs);
    let host = fake(false);

    assert!(toggle_login(&config, host.as_ref()).unwrap());

    let plist = home.path().join(launch_agent_relative_path(CHANNEL));
    assert_eq!(
        std::fs::read_to_string(&plist).unwrap(),
        render_launch_agent(&config.cli, CHANNEL)
    );
    assert_eq!(
        host.calls(),
        vec!["launchctl load rocks.bongos.testing.plist"]
    );
}

/// The marker store and fake host of a first-run test, with the setup installed.
fn install(
    systemd: bool,
    home: &Path,
    cx: &mut TestAppContext,
) -> (KeyValueStore, Arc<FakeLoginHost>) {
    let host = fake(systemd);
    let shared: Arc<dyn LoginHost> = host.clone();
    cx.update(|cx| set_setup(config(home, Platform::Linux), shared, cx));
    (KeyValueStore::from_app_db(&AppDatabase::test_new()), host)
}

#[gpui::test]
async fn test_the_first_run_offer_defaults_to_yes_and_writes_the_marker(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_test(cx).await;
    let home = tempfile::tempdir().unwrap();
    let (store, host) = install(true, home.path(), cx);
    let window = open_window(&app_state, cx).await;

    let reader = store.clone();
    let _ = cx.update(|cx| offer_login_at_first_window(store, cx));
    cx.run_until_parked();
    assert_eq!(open_question(&window, cx).as_deref(), Some(LOGIN_QUESTION));
    answer(&window, "enter", cx);

    assert_eq!(open_question(&window, cx), None);
    assert_eq!(
        reader.read_kvp(LOGIN_OFFERED_KEY).unwrap().as_deref(),
        Some("1")
    );
    assert!(
        home.path()
            .join(systemd_unit_relative_path(CHANNEL))
            .exists()
    );
    assert_eq!(
        host.calls(),
        vec!["systemctl --user Enable bongos-testing.service"]
    );
}

#[gpui::test]
async fn test_a_second_run_does_not_ask(cx: &mut TestAppContext) {
    let (app_state, _harness) = init_test(cx).await;
    let home = tempfile::tempdir().unwrap();
    let (store, host) = install(true, home.path(), cx);
    store
        .write_kvp(LOGIN_OFFERED_KEY.to_string(), "1".to_string())
        .await
        .unwrap();
    let window = open_window(&app_state, cx).await;

    let _ = cx.update(|cx| offer_login_at_first_window(store, cx));
    cx.run_until_parked();

    assert_eq!(open_question(&window, cx), None);
    assert_eq!(host.calls(), Vec::<String>::new());
    assert!(
        !home
            .path()
            .join(systemd_unit_relative_path(CHANNEL))
            .exists()
    );
}
