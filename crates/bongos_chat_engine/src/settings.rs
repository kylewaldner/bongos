use settings::{ChatAgentContent, RegisterSetting, Settings, SettingsContent};

/// The `chats` settings (user level only: chats belong to the work tree, which is per machine).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct ChatsSettings {
    /// While false, no record is indexed, no session type is seeded and every `chat` action is
    /// hidden.
    pub enabled: bool,
    /// Default width of the Chats list window, in pixels.
    pub default_width: f32,
    /// Whether a dual-layout chat shows the prompts pane.
    pub prompt_pane: bool,
    /// Seconds without output after which a running chat is idle.
    pub idle_after_secs: u64,
    /// Milliseconds between pasting a prompt and submitting it.
    pub submit_delay_ms: u64,
    /// The directory of session types as written (it may start with `~`); `None` means the
    /// default, `<home>/.bongos/chat-types`.
    pub types_dir: Option<String>,
    /// Whether running chats report their state over the chat channel socket. The report server
    /// runs only while this and `enabled` are both true.
    pub channels: bool,
    pub claude: AgentCommand,
    pub codex: AgentCommand,
}

/// How to run one agent CLI.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentCommand {
    pub command: String,
    pub extra_args: Vec<String>,
}

impl AgentCommand {
    fn from_content(content: Option<&ChatAgentContent>, default_command: &str) -> Self {
        Self {
            command: content
                .and_then(|content| content.command.clone())
                .unwrap_or_else(|| default_command.to_string()),
            extra_args: content
                .and_then(|content| content.extra_args.clone())
                .unwrap_or_default(),
        }
    }
}

impl Settings for ChatsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let chats = content.chats.clone().expect("default.json defines `chats`");
        let agents = chats.agents.unwrap_or_default();
        Self {
            enabled: chats.enabled.expect("default.json defines `chats.enabled`"),
            default_width: chats
                .default_width
                .expect("default.json defines `chats.default_width`"),
            prompt_pane: chats
                .prompt_pane
                .expect("default.json defines `chats.prompt_pane`"),
            idle_after_secs: chats
                .idle_after_secs
                .expect("default.json defines `chats.idle_after_secs`"),
            submit_delay_ms: chats
                .submit_delay_ms
                .expect("default.json defines `chats.submit_delay_ms`"),
            types_dir: chats.types_dir.filter(|dir| !dir.trim().is_empty()),
            channels: chats
                .channels
                .expect("default.json defines `chats.channels`"),
            claude: AgentCommand::from_content(agents.claude.as_ref(), "claude"),
            codex: AgentCommand::from_content(agents.codex.as_ref(), "codex"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use settings::SettingsStore;

    #[gpui::test]
    fn test_default_settings_turn_channels_on(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
            ChatsSettings::register(cx);
            assert!(ChatsSettings::get_global(cx).channels);
        });
    }

    #[gpui::test]
    fn test_a_settings_file_with_the_removed_dock_key_loads_without_error(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut store = SettingsStore::new(cx, &settings::default_settings());
            let parsed = store.set_user_settings(
                r#"{ "chats": { "dock": "left", "default_width": 500, "channels": false } }"#,
                cx,
            );
            parsed.expect("a user file with `chats.dock` loads");
            cx.set_global(store);
            ChatsSettings::register(cx);
            let settings = ChatsSettings::get_global(cx);
            assert_eq!(settings.default_width, 500.0);
            assert!(!settings.channels);
        });
    }
}
