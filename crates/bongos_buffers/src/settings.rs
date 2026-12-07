use settings::{RegisterSetting, Settings, SettingsContent};

/// The fewest megabytes `scratch_buffers.append_limit_mb` can be.
pub const MIN_APPEND_LIMIT_MB: u64 = 1;
/// The most megabytes `scratch_buffers.append_limit_mb` can be.
pub const MAX_APPEND_LIMIT_MB: u64 = 1024;

/// The `scratch_buffers` settings.
#[derive(Clone, Debug, PartialEq, Eq, RegisterSetting)]
pub struct ScratchBuffersSettings {
    /// Whether scratch buffers are on.
    pub enabled: bool,
    /// The size an appended buffer may reach, in megabytes, before it is trimmed. Between 1 and 1024.
    pub append_limit_mb: u64,
    /// A scratch buffer with more characters than this is named in the quit notice.
    pub quit_notice_chars: usize,
    /// Whether saving a scratch buffer asks for a name and keeps it as a note.
    pub save_flow: bool,
}

impl Settings for ScratchBuffersSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let scratch = content
            .scratch_buffers
            .clone()
            .expect("default.json defines `scratch_buffers`");
        Self {
            enabled: scratch
                .enabled
                .expect("default.json defines `scratch_buffers.enabled`"),
            append_limit_mb: scratch
                .append_limit_mb
                .expect("default.json defines `scratch_buffers.append_limit_mb`")
                .clamp(MIN_APPEND_LIMIT_MB, MAX_APPEND_LIMIT_MB),
            quit_notice_chars: scratch
                .quit_notice_chars
                .expect("default.json defines `scratch_buffers.quit_notice_chars`"),
            save_flow: scratch
                .save_flow
                .expect("default.json defines `scratch_buffers.save_flow`"),
        }
    }
}
