use std::sync::Arc;

use bongos_notify_model::{
    Chain, CommandError, CommandRunner, NotificationSink, NotifySendSink, OsascriptSink, Target,
};

/// Runs the notification command as a child process and waits for it.
struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    // The notifier delivers only on the background executor, so waiting here blocks no UI.
    #[allow(clippy::disallowed_methods)]
    fn run(&self, program: &str, args: &[String]) -> Result<(), CommandError> {
        let output = std::process::Command::new(program)
            .args(args)
            .output()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => CommandError::NotFound,
                _ => CommandError::Other(format!("{program}: {error}")),
            })?;
        if output.status.success() {
            Ok(())
        } else {
            let stderr = String::from_utf8_lossy(&output.stderr);
            Err(CommandError::Other(format!(
                "{program} {}: {}",
                output.status,
                stderr.trim()
            )))
        }
    }

    // Never waits and holds no pipes, so a click that starts the whole app does not hold it as a
    // piped child. A thread reaps the child once it exits.
    #[allow(clippy::disallowed_methods)]
    fn spawn_detached(&self, program: &str, args: &[String]) -> Result<(), CommandError> {
        let mut child = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::NotFound => CommandError::NotFound,
                _ => CommandError::Other(format!("{program}: {error}")),
            })?;
        std::thread::Builder::new()
            .name("notify-click-reaper".into())
            .spawn(move || {
                child.wait().ok();
            })
            .ok();
        Ok(())
    }
}

/// The runner of the app's commands, which a click also uses.
pub(crate) fn process_runner() -> Arc<dyn CommandRunner> {
    Arc::new(ProcessRunner)
}

/// What a click on a notification reports: the target it was made for.
pub(crate) type OnClick = Arc<dyn Fn(Target) + Send + Sync>;

/// The platform's own sink, when this platform has one that starts: D-Bus on Linux, Notification
/// Center on macOS.
#[cfg(any(target_os = "linux", target_os = "freebsd"))]
fn platform_sink(on_click: OnClick) -> Option<Arc<dyn NotificationSink>> {
    match bongos_notify_linux::ZbusBus::connect() {
        Ok(bus) => Some(Arc::new(bongos_notify_linux::DbusSink::new(bus, on_click))),
        Err(error) => {
            log::info!("notifications: no D-Bus sink: {error}");
            None
        }
    }
}

#[cfg(target_os = "macos")]
fn platform_sink(on_click: OnClick) -> Option<Arc<dyn NotificationSink>> {
    Some(Arc::new(bongos_notify_macos::MacosSink::new(on_click)))
}

#[cfg(not(any(target_os = "linux", target_os = "freebsd", target_os = "macos")))]
fn platform_sink(_on_click: OnClick) -> Option<Arc<dyn NotificationSink>> {
    None
}

/// The command chain behind the platform sink: `osascript` on macOS, `notify-send` elsewhere.
fn command_sink() -> Arc<dyn NotificationSink> {
    let runner = process_runner();
    if cfg!(target_os = "macos") {
        Arc::new(OsascriptSink::new(runner))
    } else {
        Arc::new(NotifySendSink::new(runner))
    }
}

/// The platform sink at the head of the chain, then the commands.
pub(crate) fn command_chain(on_click: OnClick) -> Arc<dyn NotificationSink> {
    let mut sinks: Vec<Arc<dyn NotificationSink>> = platform_sink(on_click).into_iter().collect();
    sinks.push(command_sink());
    Arc::new(Chain::new(sinks))
}

/// The sink the app delivers through. Debug builds honor `BONGOS_NOTIFY_SINK_FILE`, which
/// replaces the chain with a file of one JSON line per notification.
pub(crate) fn default_sink(on_click: OnClick) -> Arc<dyn NotificationSink> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os(SINK_FILE_VAR) {
        return Arc::new(FileSink {
            path: std::path::PathBuf::from(path),
        });
    }
    command_chain(on_click)
}

#[cfg(debug_assertions)]
pub(crate) const SINK_FILE_VAR: &str = "BONGOS_NOTIFY_SINK_FILE";

/// Appends one JSON line per notification to a file, so a test of the whole app can read what
/// it would have shown.
#[cfg(debug_assertions)]
pub(crate) struct FileSink {
    pub(crate) path: std::path::PathBuf,
}

#[cfg(debug_assertions)]
pub(crate) fn json_line(n: &bongos_notify_model::Notification) -> String {
    serde_json::json!({
        "source": n.source(),
        "title": n.title(),
        "body": n.body(),
        "target": n.target().map(bongos_notify_model::Target::url),
        "sound": n.sound(),
    })
    .to_string()
}

#[cfg(debug_assertions)]
impl NotificationSink for FileSink {
    fn deliver(
        &self,
        n: &bongos_notify_model::Notification,
    ) -> Result<(), bongos_notify_model::Undelivered> {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|error| bongos_notify_model::Undelivered::Failed(error.to_string()))?;
        writeln!(file, "{}", json_line(n))
            .map_err(|error| bongos_notify_model::Undelivered::Failed(error.to_string()))
    }
}
