use client::BONGOS_URL_SCHEME;
use gpui::{AsyncApp, actions};

actions!(
    cli,
    [
        /// Registers the bongos:// URL scheme handler.
        #[action(deprecated_aliases = ["cli::RegisterZedScheme"])]
        RegisterBongosScheme
    ]
);

pub async fn register_bongos_scheme(cx: &AsyncApp) -> anyhow::Result<()> {
    cx.update(|cx| cx.register_url_scheme(BONGOS_URL_SCHEME))
        .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Action, App};

    #[gpui::test]
    fn test_register_bongos_scheme_builds_by_name(cx: &mut App) {
        let action = cx
            .build_action("cli::RegisterBongosScheme", None)
            .expect("the action builds by its current name");
        assert!(action.partial_eq(&RegisterBongosScheme));
    }

    #[gpui::test]
    fn test_keymap_naming_old_scheme_action_loads(cx: &mut App) {
        let content = r#"[{ "bindings": { "ctrl-alt-shift-r": "cli::RegisterZedScheme" } }]"#;
        let key_bindings = match settings::KeymapFile::load(content, cx) {
            settings::KeymapFileLoadResult::Success { key_bindings } => key_bindings,
            other => panic!("expected Success, got {other:?}"),
        };
        assert_eq!(key_bindings.len(), 1);
        assert!(key_bindings[0].action().partial_eq(&RegisterBongosScheme));
    }

    #[gpui::test]
    fn test_register_zed_scheme_alias_builds_current_action(cx: &mut App) {
        let action = cx
            .build_action("cli::RegisterZedScheme", None)
            .expect("the deprecated name still builds");
        assert!(action.partial_eq(&RegisterBongosScheme));
        assert_eq!(
            RegisterBongosScheme::deprecated_aliases(),
            &["cli::RegisterZedScheme"]
        );
    }
}
