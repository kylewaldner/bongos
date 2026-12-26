use std::sync::Arc;

use bongos_notify_model::{
    Chain, CommandError, CommandRunner, NotificationSink, NotifySendSink, OsascriptSink,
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
}

/// The command chain: `osascript` on macOS, `notify-send` elsewhere.
pub(crate) fn command_chain() -> Arc<dyn NotificationSink> {
    let runner: Arc<dyn CommandRunner> = Arc::new(ProcessRunner);
    let sink: Arc<dyn NotificationSink> = if cfg!(target_os = "macos") {
        Arc::new(OsascriptSink::new(runner))
    } else {
        Arc::new(NotifySendSink::new(runner))
    };
    Arc::new(Chain::new(vec![sink]))
}

/// The sink the app delivers through. Debug builds honor `BONGOS_NOTIFY_SINK_FILE`, which
/// replaces the chain with a file of one JSON line per notification.
pub(crate) fn default_sink() -> Arc<dyn NotificationSink> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os(SINK_FILE_VAR) {
        return Arc::new(FileSink {
            path: std::path::PathBuf::from(path),
        });
    }
    command_chain()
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
