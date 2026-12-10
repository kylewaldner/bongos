//! Starting bongos at login.
//!
//! [`ToggleStartAtLogin`] turns it on or off and echoes the new state ("Start at login: on").
//! On Linux, on writes a systemd user unit and enables it with `systemctl --user` when that
//! answers, and an XDG autostart entry otherwise; on macOS it writes a LaunchAgent plist and loads
//! it. Off removes what on wrote, after disabling or unloading it. What runs the commands is a
//! [`LoginHost`], so a test drives the toggle with a fake and a temporary home directory.
//!
//! The first window of a start offers it once ([`offer_login_at_first_window`]): "Start bongos at
//! login?", RET answers yes, and the answer is remembered whatever it is, so the question is never
//! asked twice. Nothing acts while the server is off.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use bongos_server_model::login_files::{
    autostart_relative_path, launch_agent_relative_path, render_autostart_entry,
    render_launch_agent, render_systemd_unit, systemd_unit_file_name, systemd_unit_relative_path,
};
use db::kvp::KeyValueStore;
use futures::channel::oneshot;
use gpui::{App, AppContext as _, AsyncApp, Global, WindowHandle, actions};
use settings::Settings as _;
use workspace::{MinibufferMessageKind, MultiWorkspace, Workspace};

use crate::ServerSettings;
use crate::recovery::at_first_window;
use crate::wait::echo_in;

actions!(
    bongos,
    [
        /// Turns starting bongos at login on or off: on writes the login file of the platform
        /// (a systemd user unit, an autostart entry, or a macOS LaunchAgent), off removes it.
        ToggleStartAtLogin,
    ]
);

/// The key value store key that says the first-run question was asked.
pub const LOGIN_OFFERED_KEY: &str = "bongos_server/login_offered";

/// The question the first run asks.
pub const LOGIN_QUESTION: &str = "Start bongos at login? ";

/// The minibuffer host of the first-run question.
const OFFER_HOST: &str = "login_offer";

/// What the echo says for a state.
pub fn state_text(on: bool) -> String {
    format!("Start at login: {}", if on { "on" } else { "off" })
}

/// Which login files the toggle writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
}

impl Platform {
    /// The platform this build runs on.
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Platform::MacOs
        } else {
            Platform::Linux
        }
    }
}

/// What `systemctl --user` is asked to do with the unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Systemctl {
    Enable,
    Disable,
}

/// What runs the login commands of the platform.
pub trait LoginHost: Send + Sync + 'static {
    /// Whether `systemctl --user` answers.
    fn systemd_user_available(&self) -> bool;
    /// Runs `systemctl --user enable|disable <unit>`.
    fn systemctl_user(&self, verb: Systemctl, unit: &str) -> Result<()>;
    /// Runs `launchctl load` (`load`) or `launchctl unload` on the plist.
    fn launchctl(&self, load: bool, plist: &Path) -> Result<()>;
}

/// Runs the real commands.
pub struct SystemLoginHost;

impl LoginHost for SystemLoginHost {
    fn systemd_user_available(&self) -> bool {
        std::process::Command::new("systemctl")
            .args(["--user", "show-environment"])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn systemctl_user(&self, verb: Systemctl, unit: &str) -> Result<()> {
        let verb = match verb {
            Systemctl::Enable => "enable",
            Systemctl::Disable => "disable",
        };
        run(std::process::Command::new("systemctl").args(["--user", verb, unit]))
    }

    fn launchctl(&self, load: bool, plist: &Path) -> Result<()> {
        let verb = if load { "load" } else { "unload" };
        run(std::process::Command::new("launchctl")
            .arg(verb)
            .arg("-w")
            .arg(plist))
    }
}

fn run(command: &mut std::process::Command) -> Result<()> {
    let output = command
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("running {command:?}"))?;
    anyhow::ensure!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

/// Where the login files go and what they run.
#[derive(Clone, Debug)]
pub struct LoginConfig {
    /// The directory the login files' relative paths are under.
    pub home: PathBuf,
    /// The command line client the files run with `--daemon`.
    pub cli: PathBuf,
    /// The release channel's name.
    pub channel: String,
    pub platform: Platform,
}

impl LoginConfig {
    fn system() -> Self {
        let cli = std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(|dir| dir.join("cli")))
            .unwrap_or_else(|| PathBuf::from("cli"));
        Self {
            home: paths::home_dir().clone(),
            cli,
            channel: release_channel::RELEASE_CHANNEL.dev_name().to_string(),
            platform: Platform::current(),
        }
    }

    fn unit_path(&self) -> PathBuf {
        self.home.join(systemd_unit_relative_path(&self.channel))
    }

    fn autostart_path(&self) -> PathBuf {
        self.home.join(autostart_relative_path(&self.channel))
    }

    fn plist_path(&self) -> PathBuf {
        self.home.join(launch_agent_relative_path(&self.channel))
    }

    /// Whether a login file of this platform exists.
    pub fn is_on(&self) -> bool {
        match self.platform {
            Platform::Linux => self.unit_path().exists() || self.autostart_path().exists(),
            Platform::MacOs => self.plist_path().exists(),
        }
    }
}

/// Turns starting at login on or off, writing or removing the login files through `host`.
pub fn set_login(config: &LoginConfig, host: &dyn LoginHost, on: bool) -> Result<()> {
    match (config.platform, on) {
        (Platform::Linux, true) => {
            if host.systemd_user_available() {
                write_file(
                    &config.unit_path(),
                    &render_systemd_unit(&config.cli, &config.channel),
                )?;
                remove_file(&config.autostart_path())?;
                host.systemctl_user(
                    Systemctl::Enable,
                    &systemd_unit_file_name(&config.channel),
                )
            } else {
                write_file(
                    &config.autostart_path(),
                    &render_autostart_entry(&config.cli, &config.channel),
                )
            }
        }
        (Platform::Linux, false) => {
            let unit = config.unit_path();
            let disabled = if unit.exists() && host.systemd_user_available() {
                host.systemctl_user(Systemctl::Disable, &systemd_unit_file_name(&config.channel))
            } else {
                Ok(())
            };
            remove_file(&unit)?;
            remove_file(&config.autostart_path())?;
            disabled
        }
        (Platform::MacOs, true) => {
            let plist = config.plist_path();
            write_file(
                &plist,
                &render_launch_agent(&config.cli, &config.channel),
            )?;
            host.launchctl(true, &plist)
        }
        (Platform::MacOs, false) => {
            let plist = config.plist_path();
            let unloaded = if plist.exists() {
                host.launchctl(false, &plist)
            } else {
                Ok(())
            };
            remove_file(&plist)?;
            unloaded
        }
    }
}

/// Flips the state and returns the new one.
pub fn toggle_login(config: &LoginConfig, host: &dyn LoginHost) -> Result<bool> {
    let on = !config.is_on();
    set_login(config, host, on)?;
    Ok(on)
}

fn write_file(path: &Path, contents: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("creating {dir:?}"))?;
    }
    std::fs::write(path, contents).with_context(|| format!("writing {path:?}"))
}

fn remove_file(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("removing {path:?}")),
    }
}

struct Setup {
    config: LoginConfig,
    host: Arc<dyn LoginHost>,
}

struct GlobalSetup(Arc<Setup>);

impl Global for GlobalSetup {}

fn setup(cx: &App) -> Option<Arc<Setup>> {
    cx.try_global::<GlobalSetup>()
        .map(|global| global.0.clone())
}

/// Replaces what the toggle writes and runs.
pub fn set_setup(config: LoginConfig, host: Arc<dyn LoginHost>, cx: &mut App) {
    cx.set_global(GlobalSetup(Arc::new(Setup { config, host })));
}

pub(crate) fn init(cx: &mut App) {
    set_setup(LoginConfig::system(), Arc::new(SystemLoginHost), cx);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|_, _: &ToggleStartAtLogin, window, cx| {
            let Some(setup) = setup(cx) else {
                return;
            };
            let handle = window.window_handle();
            let changed = cx.background_spawn(async move {
                toggle_login(&setup.config, setup.host.as_ref())
            });
            cx.spawn(async move |_, cx| {
                let text = match changed.await {
                    Ok(on) => state_text(on),
                    Err(error) => format!("Could not change start at login: {error:#}"),
                };
                echo_in(handle, text, MinibufferMessageKind::Message, cx);
            })
            .detach();
        });
    })
    .detach();
}

/// Asks "Start bongos at login?" in the first window of a start, once: with the marker
/// [`LOGIN_OFFERED_KEY`] absent from `store`, the marker is written whatever the answer is, and
/// yes turns it on. Does nothing while the server is off. The receiver resolves once the offer is
/// over, so a question of the first window can wait for it.
pub fn offer_login_at_first_window(store: KeyValueStore, cx: &mut App) -> oneshot::Receiver<()> {
    if !ServerSettings::get_global(cx).enabled {
        let (done, finished) = oneshot::channel();
        done.send(()).ok();
        return finished;
    }
    at_first_window(
        move |window, mut cx| async move { offer_login(store, window, &mut cx).await },
        cx,
    )
}

async fn offer_login(store: KeyValueStore, window: WindowHandle<MultiWorkspace>, cx: &mut AsyncApp) {
    match store.read_kvp(LOGIN_OFFERED_KEY) {
        Ok(None) => {}
        Ok(Some(_)) => return,
        Err(error) => {
            log::error!("could not read the login offer marker: {error:#}");
            return;
        }
    }
    let (answer, answered) = oneshot::channel();
    let asked = window.update(cx, |multi_workspace, window, cx| {
        multi_workspace.workspace().update(cx, |workspace, cx| {
            bongos_minibuffer::yes_or_no(
                workspace,
                OFFER_HOST,
                LOGIN_QUESTION,
                true,
                move |yes, _, _| {
                    answer.send(yes).ok();
                },
                window,
                cx,
            );
        });
    });
    if let Err(error) = asked {
        log::error!("could not ask about starting at login: {error:#}");
        return;
    }
    // A window closed without an answer leaves the question for the next start.
    let Ok(yes) = answered.await else {
        return;
    };
    if let Err(error) = store
        .write_kvp(LOGIN_OFFERED_KEY.to_string(), "1".to_string())
        .await
    {
        log::error!("could not write the login offer marker: {error:#}");
    }
    if !yes {
        return;
    }
    let Some(setup) = cx.update(|cx| setup(cx)) else {
        return;
    };
    let changed = cx
        .background_spawn(async move { set_login(&setup.config, setup.host.as_ref(), true) })
        .await;
    let text = match changed {
        Ok(()) => state_text(true),
        Err(error) => format!("Could not change start at login: {error:#}"),
    };
    echo_in(window.into(), text, MinibufferMessageKind::Message, cx);
}

#[cfg(test)]
pub(crate) mod test_host {
    use std::sync::Mutex;

    use super::*;

    /// A host that records what it was asked and runs nothing.
    #[derive(Default)]
    pub struct FakeLoginHost {
        pub systemd: bool,
        pub calls: Mutex<Vec<String>>,
    }

    impl FakeLoginHost {
        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl LoginHost for FakeLoginHost {
        fn systemd_user_available(&self) -> bool {
            self.systemd
        }

        fn systemctl_user(&self, verb: Systemctl, unit: &str) -> Result<()> {
            self.calls
                .lock()
                .unwrap()
                .push(format!("systemctl --user {verb:?} {unit}"));
            Ok(())
        }

        fn launchctl(&self, load: bool, plist: &Path) -> Result<()> {
            let name = plist.file_name().unwrap().to_string_lossy().into_owned();
            self.calls
                .lock()
                .unwrap()
                .push(format!("launchctl {} {name}", if load { "load" } else { "unload" }));
            Ok(())
        }
    }
}
