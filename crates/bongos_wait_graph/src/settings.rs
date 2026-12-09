use settings::{RegisterSetting, Settings, SettingsContent};

/// The `wait_graph` settings.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct WaitGraphSettings {
    /// Whether the wait graph is on (`enabled`).
    pub enabled: bool,
}

impl Settings for WaitGraphSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let wait_graph = content
            .wait_graph
            .clone()
            .expect("default.json defines the `wait_graph` settings");
        WaitGraphSettings {
            enabled: wait_graph
                .enabled
                .expect("default.json defines `wait_graph.enabled`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui::TestAppContext;
    use settings::{Settings as _, SettingsStore};

    use super::WaitGraphSettings;

    #[gpui::test]
    fn the_wait_graph_is_off_by_default(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::new(cx, &settings::default_settings());
            cx.set_global(store);
            assert!(!WaitGraphSettings::get_global(cx).enabled);
        });
    }
}
