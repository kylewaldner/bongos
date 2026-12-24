//! Held writes: whole-text writes to the user settings file that check the file still
//! holds the text the caller expects, and can leave the written text unloaded ("held")
//! until something else changes the file or the caller applies it.

use std::sync::Arc;

use anyhow::Result;
use fs::Fs;
use futures::{FutureExt as _, channel::oneshot};
use gpui::{App, AsyncApp};
use util::ResultExt as _;

use crate::{SettingsApplied, SettingsStore};

/// What a successful `write_user_text` does after writing the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteMode {
    /// Write the file and keep the store as it was; the watcher skips the written text.
    Hold,
    /// Write the file and load it, as a hand edit of the file would.
    Load,
}

/// The result of a `write_user_text` that did not fail.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The file held the expected text and now holds the new text.
    Written,
    /// The file no longer held the expected text, so nothing was written.
    Conflict { current: String },
}

impl SettingsStore {
    /// Replaces the user settings file with `new` when it still holds `expected`, in turn
    /// with every other settings write. A missing file counts as the empty text.
    pub fn write_user_text(
        &self,
        fs: Arc<dyn Fs>,
        expected: String,
        new: String,
        mode: WriteMode,
    ) -> oneshot::Receiver<Result<WriteOutcome>> {
        let (tx, rx) = oneshot::channel::<Result<WriteOutcome>>();
        self.setting_file_updates_tx
            .unbounded_send(Box::new(move |cx: AsyncApp| {
                async move {
                    let result = async {
                        let current = load_user_text(&fs).await?;
                        if current != expected {
                            return Ok(WriteOutcome::Conflict { current });
                        }
                        match mode {
                            WriteMode::Hold => {
                                // Hold before writing: the watcher may deliver the written
                                // text before this task resumes after the write.
                                let previous = cx.update_global(|store: &mut SettingsStore, _| {
                                    store.held_user_text.replace(new.clone())
                                });
                                if let Err(error) = Self::write_user_settings_file(&fs, new).await {
                                    cx.update_global(|store: &mut SettingsStore, _| {
                                        store.held_user_text = previous;
                                    });
                                    return Err(error);
                                }
                            }
                            WriteMode::Load => {
                                // The watcher may also deliver this text and load it again,
                                // which loads the same text and is harmless.
                                Self::write_user_settings_file(&fs, new.clone()).await?;
                                cx.update_global(|store: &mut SettingsStore, cx| {
                                    store.load_written_user_text(&new, cx);
                                    SettingsApplied::bump(cx);
                                });
                            }
                        }
                        Ok(WriteOutcome::Written)
                    }
                    .await;
                    let queue_result = match &result {
                        Ok(_) => Ok(()),
                        Err(error) => Err(anyhow::anyhow!("{error:?}")),
                    };
                    _ = tx.send(result);
                    queue_result
                }
                .boxed_local()
            }))
            .map_err(|error| anyhow::format_err!("Failed to write settings file: {error}"))
            .log_with_level(log::Level::Warn);
        rx
    }

    /// Loads the user settings file from disk, as a hand edit would, ending any hold. A
    /// missing file counts as the empty text. A failed load keeps the hold.
    pub fn apply_user_file(&self, fs: Arc<dyn Fs>) -> oneshot::Receiver<Result<()>> {
        let (tx, rx) = oneshot::channel::<Result<()>>();
        self.setting_file_updates_tx
            .unbounded_send(Box::new(move |cx: AsyncApp| {
                async move {
                    let result = async {
                        let text = load_user_text(&fs).await?;
                        cx.update_global(|store: &mut SettingsStore, cx| {
                            store.load_written_user_text(&text, cx);
                            SettingsApplied::bump(cx);
                        });
                        anyhow::Ok(())
                    }
                    .await;
                    let queue_result = match &result {
                        Ok(()) => Ok(()),
                        Err(error) => Err(anyhow::anyhow!("{error:?}")),
                    };
                    _ = tx.send(result);
                    queue_result
                }
                .boxed_local()
            }))
            .map_err(|error| anyhow::format_err!("Failed to apply settings file: {error}"))
            .log_with_level(log::Level::Warn);
        rx
    }

    /// The text a held write left in the user file without loading it, if the hold lasts.
    pub fn held_user_text(&self) -> Option<&str> {
        self.held_user_text.as_deref()
    }

    /// The last user file text the watcher delivered, with how many texts it has delivered.
    pub fn observed_user_text(&self) -> Option<(&str, u64)> {
        self.observed_user_text
            .as_ref()
            .map(|(text, generation)| (text.as_str(), *generation))
    }

    pub(crate) fn record_observed_user_text(&mut self, text: &str) {
        let generation = self
            .observed_user_text
            .as_ref()
            .map_or(0, |(_, generation)| *generation);
        self.observed_user_text = Some((text.to_string(), generation + 1));
    }

    fn load_written_user_text(&mut self, text: &str, cx: &mut App) {
        let parsed = self.set_user_settings(text, cx);
        if let Some(error) = parsed.parse_error() {
            log::warn!("the user settings file has errors: {error}");
        }
    }
}

/// The user settings file's text, or the empty text when there is no file.
async fn load_user_text(fs: &Arc<dyn Fs>) -> Result<String> {
    match fs.load(paths::settings_file()).await {
        Ok(text) => Ok(text),
        Err(error) => {
            if let Some(io_error) = error.downcast_ref::<std::io::Error>()
                && io_error.kind() == std::io::ErrorKind::NotFound
            {
                return Ok(String::new());
            }
            Err(error)
        }
    }
}
