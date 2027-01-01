use std::collections::HashSet;
use std::fmt::{Display, Formatter};

use crate::{
    self as settings, KeybindSource, KeymapFile, Leader, MetaModifier, VIM_KEYMAP_PATH,
    emacs_ghosts, meta_keymap,
    settings_content::{BaseKeymapContent, MacMetaKeyContent},
};
use gpui::{App, KeyBinding};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{RegisterSetting, Settings};

/// Base key bindings scheme. Base keymaps can be overridden with user keymaps.
///
/// Default: Emacs
#[derive(
    Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default, RegisterSetting,
)]
pub enum BaseKeymap {
    VSCode,
    Vim,
    #[default]
    Emacs,
    None,
}

impl From<BaseKeymapContent> for BaseKeymap {
    fn from(value: BaseKeymapContent) -> Self {
        match value {
            BaseKeymapContent::VSCode => Self::VSCode,
            BaseKeymapContent::Vim => Self::Vim,
            BaseKeymapContent::Emacs => Self::Emacs,
            // Retired keymaps fall back to Emacs; the stored value is left alone.
            BaseKeymapContent::JetBrains
            | BaseKeymapContent::SublimeText
            | BaseKeymapContent::Atom
            | BaseKeymapContent::TextMate
            | BaseKeymapContent::Cursor => Self::Emacs,
            BaseKeymapContent::None => Self::None,
        }
    }
}
impl Into<BaseKeymapContent> for BaseKeymap {
    fn into(self) -> BaseKeymapContent {
        match self {
            BaseKeymap::VSCode => BaseKeymapContent::VSCode,
            BaseKeymap::Vim => BaseKeymapContent::Vim,
            BaseKeymap::Emacs => BaseKeymapContent::Emacs,
            BaseKeymap::None => BaseKeymapContent::None,
        }
    }
}

impl Display for BaseKeymap {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            BaseKeymap::VSCode => write!(f, "VS Code"),
            BaseKeymap::Vim => write!(f, "Vim"),
            BaseKeymap::Emacs => write!(f, "Emacs"),
            BaseKeymap::None => write!(f, "None"),
        }
    }
}

impl BaseKeymap {
    pub const OPTIONS: [(&'static str, Self); 4] = [
        ("Emacs (Default)", Self::Emacs),
        ("Vim", Self::Vim),
        ("VS Code", Self::VSCode),
        ("None", Self::None),
    ];

    /// The Emacs keymap asset for this platform, if the base keymap has one.
    pub fn asset_path(&self) -> Option<&'static str> {
        match self {
            BaseKeymap::Emacs => {
                profile_keymap(*self, false)
                    .into_iter()
                    .find_map(|part| match part {
                        KeymapPart::Asset { path, .. } if path.contains("emacs") => Some(path),
                        _ => None,
                    })
            }
            BaseKeymap::VSCode | BaseKeymap::Vim | BaseKeymap::None => None,
        }
    }

    pub fn names() -> impl Iterator<Item = &'static str> {
        Self::OPTIONS.iter().map(|(name, _)| *name)
    }

    pub fn from_names(option: &str) -> BaseKeymap {
        Self::OPTIONS
            .iter()
            .copied()
            .find_map(|(name, value)| (name == option).then_some(value))
            .unwrap_or_default()
    }
}

/// One piece of the keymap a base keymap loads, in load order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeymapPart {
    /// A bundled keymap asset, bound with the given source.
    Asset {
        path: &'static str,
        source: KeybindSource,
        transform: PartTransform,
        ghosts: GhostFilter,
    },
    /// The leader rows derived from the bundled Emacs keymap at `emacs`, for the platform the
    /// part was built for (macOS when `macos` is true), bound with the given source.
    Leader {
        emacs: &'static str,
        leader: Leader,
        macos: bool,
        source: KeybindSource,
    },
}

/// How a bundled keymap asset is rewritten before it is loaded, for Command as Meta.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PartTransform {
    /// Loaded as written.
    None,
    /// Every `alt` binding is rewritten to its `cmd` chord.
    AltToCmd,
    /// `alt` bindings are rewritten to `cmd`; the other bindings whose first keystroke is taken
    /// by a translated row are dropped, and so are swallowed Command chords
    /// (`meta_keymap::drop_swallowed`).
    AltToCmdDropTaken,
    /// Bindings whose first keystroke is taken by a translated row are dropped, and so are
    /// swallowed Command chords and Option plus printable key bindings.
    DropMetaTaken,
}

/// Which inherited rows a bundled keymap asset drops after its transform.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GhostFilter {
    /// Every row is kept.
    None,
    /// Rows the Emacs keymap shadows in every shipped focus path are dropped
    /// (`emacs_ghosts::drop_ghosts`). The claims are the rows of the Emacs keymap at `emacs` and
    /// of the overrides keymap at `overrides`, after the transforms those parts get in the same
    /// profile: under Command as Meta (this part's transform is `DropMetaTaken`) `AltToCmd` and
    /// `AltToCmdDropTaken`, otherwise none.
    Emacs {
        emacs: &'static str,
        overrides: &'static str,
    },
}

impl KeymapPart {
    const fn asset(path: &'static str, source: KeybindSource) -> Self {
        Self::Asset {
            path,
            source,
            transform: PartTransform::None,
            ghosts: GhostFilter::None,
        }
    }

    const fn transformed(self, transform: PartTransform) -> Self {
        match self {
            Self::Asset {
                path,
                source,
                ghosts,
                ..
            } => Self::Asset {
                path,
                source,
                transform,
                ghosts,
            },
            leader => leader,
        }
    }

    const fn with_ghosts(self, ghosts: GhostFilter) -> Self {
        match self {
            Self::Asset {
                path,
                source,
                transform,
                ..
            } => Self::Asset {
                path,
                source,
                transform,
                ghosts,
            },
            leader => leader,
        }
    }

    /// The first keystrokes of the rows this part translates to `cmd`; empty for a part that
    /// does not translate.
    pub fn translated_first_keystrokes(&self) -> anyhow::Result<HashSet<String>> {
        match *self {
            KeymapPart::Asset {
                path,
                transform: PartTransform::AltToCmd | PartTransform::AltToCmdDropTaken,
                ..
            } => {
                let sections = KeymapFile::asset_sections(path)?;
                let (translated, _) = meta_keymap::split_translated(&sections);
                Ok(meta_keymap::taken_first_keystrokes(&translated))
            }
            _ => Ok(HashSet::new()),
        }
    }

    /// For an asset with `GhostFilter::Emacs`: its sections after its transform, and the claim
    /// sections the filter reads (the Emacs keymap, then the overrides, each after the transform
    /// its own part gets). `None` for any other part.
    pub fn ghost_filter_input(
        &self,
        taken: &HashSet<String>,
    ) -> anyhow::Result<Option<(Vec<serde_json::Value>, Vec<serde_json::Value>)>> {
        let KeymapPart::Asset {
            path,
            transform,
            ghosts: GhostFilter::Emacs { emacs, overrides },
            ..
        } = *self
        else {
            return Ok(None);
        };
        let (emacs_transform, overrides_transform) = if transform == PartTransform::DropMetaTaken {
            (PartTransform::AltToCmd, PartTransform::AltToCmdDropTaken)
        } else {
            (PartTransform::None, PartTransform::None)
        };
        let inherited = transformed_asset_sections(path, transform, taken)?;
        let mut claims = transformed_asset_sections(emacs, emacs_transform, taken)?;
        claims.extend(transformed_asset_sections(
            overrides,
            overrides_transform,
            taken,
        )?);
        Ok(Some((inherited, claims)))
    }

    /// The key bindings of this part, with their source set.
    pub fn load(&self, cx: &App) -> anyhow::Result<Vec<KeyBinding>> {
        self.load_with_taken(&HashSet::new(), cx)
    }

    /// `load`, where `taken` is the set of first keystrokes the translated rows took.
    pub fn load_with_taken(
        &self,
        taken: &HashSet<String>,
        cx: &App,
    ) -> anyhow::Result<Vec<KeyBinding>> {
        match *self {
            KeymapPart::Asset {
                path,
                source,
                transform: PartTransform::None,
                ghosts: GhostFilter::None,
            } => KeymapFile::load_asset(path, Some(source), cx),
            KeymapPart::Asset {
                path,
                source,
                transform,
                ..
            } => {
                let sections = match self.ghost_filter_input(taken)? {
                    Some((inherited, claims)) => emacs_ghosts::drop_ghosts(
                        &inherited,
                        &claims,
                        emacs_ghosts::SHIPPED_CONTEXT_STACKS,
                        emacs_ghosts::EMACS_INHERITED_ALLOW,
                    ),
                    None => transformed_asset_sections(path, transform, taken)?,
                };
                KeymapFile::load_asset_sections(path, sections, Some(source), cx)
            }
            KeymapPart::Leader {
                emacs,
                leader,
                macos,
                source,
            } => settings::load_leader_asset(emacs, leader, macos, source, cx),
        }
    }
}

/// The sections of the bundled keymap at `path` after `transform`, where `taken` is the set of
/// first keystrokes the translated rows took.
fn transformed_asset_sections(
    path: &str,
    transform: PartTransform,
    taken: &HashSet<String>,
) -> anyhow::Result<Vec<serde_json::Value>> {
    let sections = KeymapFile::asset_sections(path)?;
    Ok(match transform {
        PartTransform::None => sections,
        PartTransform::AltToCmd => meta_keymap::alt_to_cmd_sections(&sections),
        PartTransform::AltToCmdDropTaken => {
            let (mut translated, others) = meta_keymap::split_translated(&sections);
            translated.extend(meta_keymap::drop_swallowed(
                &meta_keymap::drop_taken(&others, taken),
                taken,
            ));
            translated
        }
        PartTransform::DropMetaTaken => meta_keymap::drop_option_printables(
            &meta_keymap::drop_swallowed(&meta_keymap::drop_taken(&sections, taken), taken),
        ),
    })
}

/// The keymap parts to load for a base keymap, in load order. User keymaps load after all of
/// them. `vim_enabled` is true when vim mode or helix mode is on.
pub fn profile_keymap(base: BaseKeymap, vim_enabled: bool) -> Vec<KeymapPart> {
    profile_keymap_for_platform(
        base,
        vim_enabled,
        cfg!(target_os = "macos"),
        MetaModifier::Alt,
    )
}

/// `profile_keymap` for an explicit platform: macOS when `macos` is true, Linux otherwise.
pub fn profile_keymap_for_platform(
    base: BaseKeymap,
    vim_enabled: bool,
    macos: bool,
    meta: MetaModifier,
) -> Vec<KeymapPart> {
    let command = meta == MetaModifier::Command;
    let overrides_path = if macos {
        "keymaps/specific-overrides-macos.json"
    } else {
        "keymaps/specific-overrides.json"
    };
    let mut overrides = KeymapPart::asset(overrides_path, KeybindSource::Default);
    let vim = KeymapPart::asset(VIM_KEYMAP_PATH, KeybindSource::Vim);
    let default_path = if macos {
        "keymaps/default-macos.json"
    } else {
        "keymaps/default-linux.json"
    };
    let mut default = KeymapPart::asset(default_path, KeybindSource::Default);
    let emacs = if macos {
        "keymaps/macos/emacs.json"
    } else {
        "keymaps/linux/emacs.json"
    };

    let mut emacs_part = KeymapPart::asset(emacs, KeybindSource::Base);
    if command && macos && base == BaseKeymap::Emacs {
        default = default.transformed(PartTransform::DropMetaTaken);
        emacs_part = emacs_part.transformed(PartTransform::AltToCmd);
        overrides = overrides.transformed(PartTransform::AltToCmdDropTaken);
    }
    // Under Emacs the inherited rows the Emacs keymap shadows everywhere are dropped.
    if base == BaseKeymap::Emacs {
        default = default.with_ghosts(GhostFilter::Emacs {
            emacs,
            overrides: overrides_path,
        });
    }

    let mut parts = Vec::new();
    match base {
        BaseKeymap::None => {}
        BaseKeymap::Emacs => {
            parts.push(default);
            parts.push(emacs_part);
            if vim_enabled {
                parts.push(vim);
            }
        }
        BaseKeymap::VSCode | BaseKeymap::Vim => {
            parts.push(default);
            let (vscode, tail) = if macos {
                (
                    "keymaps/macos/vscode.json",
                    "keymaps/macos/vscode-tail.json",
                )
            } else {
                (
                    "keymaps/linux/vscode.json",
                    "keymaps/linux/vscode-tail.json",
                )
            };
            parts.push(KeymapPart::asset(vscode, KeybindSource::Base));
            // The bongos commands under `ctrl-k b` (`cmd-k b` on macOS), before the tail, which
            // binds again every single `ctrl-k` (`cmd-k`) that must not wait for the chord.
            parts.push(KeymapPart::Leader {
                emacs,
                leader: Leader::VsCode,
                macos,
                source: KeybindSource::Base,
            });
            if base == BaseKeymap::Vim {
                // vim.json, then the `space` chords after it so they outrank vim's own `space`,
                // then the tail.
                parts.push(vim);
                parts.push(KeymapPart::Leader {
                    emacs,
                    leader: Leader::VimSpace,
                    macos,
                    source: KeybindSource::Base,
                });
                parts.push(KeymapPart::asset(tail, KeybindSource::Base));
            } else {
                parts.push(KeymapPart::asset(tail, KeybindSource::Base));
                if vim_enabled {
                    parts.push(vim);
                }
            }
        }
    }
    parts.push(overrides);
    if command && macos && base == BaseKeymap::Emacs {
        // Emacs keys for the surfaces whose Command chords the swallow rule unbinds; only this
        // profile loads them.
        parts.push(KeymapPart::asset(
            COMMAND_META_KEYMAP_PATH,
            KeybindSource::Default,
        ));
    }
    parts
}

/// The bindings of every part of a base keymap's profile, in load order, with their sources. A
/// derived leader part parses its Emacs keymap once here.
pub fn profile_key_bindings(
    base_keymap: BaseKeymap,
    vim_enabled: bool,
    macos: bool,
    meta: MetaModifier,
    cx: &App,
) -> Vec<KeyBinding> {
    let parts = profile_keymap_for_platform(base_keymap, vim_enabled, macos, meta);
    // Under Command as Meta, the rows the Emacs and overrides parts translate take their first
    // keystroke away from the default part and from the overrides' own other rows.
    let mut taken = std::collections::HashSet::new();
    if meta == MetaModifier::Command {
        for part in &parts {
            taken.extend(
                part.translated_first_keystrokes()
                    .unwrap_or_else(|error| panic!("built-in keymap part {part:?}: {error}")),
            );
        }
    }
    let mut bindings = Vec::new();
    for part in parts {
        bindings.extend(
            part.load_with_taken(&taken, cx)
                .unwrap_or_else(|error| panic!("built-in keymap part {part:?}: {error}")),
        );
    }
    bindings
}

/// The keymap part loaded only on macOS with the Emacs base keymap and Command as Meta.
pub const COMMAND_META_KEYMAP_PATH: &str = "keymaps/macos/emacs-command-meta.json";

/// Which key acts as Meta on macOS while the base keymap is Emacs.
///
/// The shipped default.json value is `command`.
#[derive(
    Copy, Clone, Debug, Serialize, Deserialize, JsonSchema, PartialEq, Eq, Default, RegisterSetting,
)]
pub enum MacMetaKey {
    #[default]
    Option,
    Command,
}

impl From<MacMetaKeyContent> for MacMetaKey {
    fn from(value: MacMetaKeyContent) -> Self {
        match value {
            MacMetaKeyContent::Command => Self::Command,
            MacMetaKeyContent::Option => Self::Option,
        }
    }
}

impl Settings for MacMetaKey {
    fn from_settings(s: &crate::settings_content::SettingsContent) -> Self {
        s.emacs
            .as_ref()
            .and_then(|emacs| emacs.macos_meta_key)
            .unwrap()
            .into()
    }
}

impl Settings for BaseKeymap {
    fn from_settings(s: &crate::settings_content::SettingsContent) -> Self {
        s.base_keymap.unwrap().into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RETIRED: [&str; 5] = ["JetBrains", "Atom", "SublimeText", "TextMate", "Cursor"];

    #[test]
    fn retired_values_load_as_emacs() {
        for name in RETIRED {
            let content: BaseKeymapContent = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert!(content.is_retired(), "{name}");
            assert_eq!(BaseKeymap::from(content), BaseKeymap::Emacs, "{name}");
        }
        for kept in [
            BaseKeymapContent::Emacs,
            BaseKeymapContent::Vim,
            BaseKeymapContent::VSCode,
            BaseKeymapContent::None,
        ] {
            assert!(!kept.is_retired());
        }
    }

    #[test]
    fn profile_keymap_table() {
        use KeybindSource::{Base, Default, Vim};
        // A derived leader part is listed as `leader:<its Emacs asset>`, and an asset that drops
        // ghosts as `<path> - ghosts of <emacs> + <overrides>`.
        let paths = |base, vim, macos: bool| -> Vec<(String, KeybindSource)> {
            profile_keymap_for_platform(base, vim, macos, MetaModifier::Alt)
                .into_iter()
                .map(|part| match part {
                    KeymapPart::Asset {
                        path,
                        source,
                        ghosts,
                        ..
                    } => match ghosts {
                        GhostFilter::None => (path.to_string(), source),
                        GhostFilter::Emacs { emacs, overrides } => {
                            (format!("{path} - ghosts of {emacs} + {overrides}"), source)
                        }
                    },
                    KeymapPart::Leader {
                        emacs,
                        leader,
                        macos: part_macos,
                        source,
                    } => {
                        assert_eq!(part_macos, macos);
                        let kind = match leader {
                            Leader::VsCode => "leader",
                            Leader::VimSpace => "space-leader",
                        };
                        (format!("{kind}:{emacs}"), source)
                    }
                })
                .collect()
        };
        let owned = |parts: Vec<(&str, KeybindSource)>| -> Vec<(String, KeybindSource)> {
            parts
                .into_iter()
                .map(|(path, source)| (path.to_string(), source))
                .collect()
        };
        for (macos, dir, default, overrides) in [
            (
                false,
                "linux",
                "keymaps/default-linux.json",
                "keymaps/specific-overrides.json",
            ),
            (
                true,
                "macos",
                "keymaps/default-macos.json",
                "keymaps/specific-overrides-macos.json",
            ),
        ] {
            let emacs = format!("keymaps/{dir}/emacs.json");
            let vscode = format!("keymaps/{dir}/vscode.json");
            let tail = format!("keymaps/{dir}/vscode-tail.json");
            let leader = format!("leader:{emacs}");
            let space_leader = format!("space-leader:{emacs}");
            let filtered_default = format!("{default} - ghosts of {emacs} + {overrides}");
            for vim_enabled in [false, true] {
                let vim_part: Vec<_> = vim_enabled
                    .then_some(("keymaps/vim.json", Vim))
                    .into_iter()
                    .collect();
                let mut expected =
                    vec![(filtered_default.as_str(), Default), (emacs.as_str(), Base)];
                expected.extend(vim_part.clone());
                expected.push((overrides, Default));
                assert_eq!(
                    paths(BaseKeymap::Emacs, vim_enabled, macos),
                    owned(expected)
                );

                let mut expected = vec![
                    (default, Default),
                    (vscode.as_str(), Base),
                    (leader.as_str(), Base),
                    (tail.as_str(), Base),
                ];
                expected.extend(vim_part);
                expected.push((overrides, Default));
                assert_eq!(
                    paths(BaseKeymap::VSCode, vim_enabled, macos),
                    owned(expected)
                );

                // Under `Vim` vim.json always loads, whatever `vim_enabled` says.
                assert_eq!(
                    paths(BaseKeymap::Vim, vim_enabled, macos),
                    owned(vec![
                        (default, Default),
                        (vscode.as_str(), Base),
                        (leader.as_str(), Base),
                        ("keymaps/vim.json", Vim),
                        (space_leader.as_str(), Base),
                        (tail.as_str(), Base),
                        (overrides, Default),
                    ])
                );

                assert_eq!(
                    paths(BaseKeymap::None, vim_enabled, macos),
                    owned(vec![(overrides, Default)])
                );
            }
        }
        // Under Command as Meta only the transforms change; the default part still drops ghosts.
        for (base, ghosts) in [
            (
                BaseKeymap::Emacs,
                GhostFilter::Emacs {
                    emacs: "keymaps/macos/emacs.json",
                    overrides: "keymaps/specific-overrides-macos.json",
                },
            ),
            (BaseKeymap::VSCode, GhostFilter::None),
            (BaseKeymap::Vim, GhostFilter::None),
        ] {
            let parts = profile_keymap_for_platform(base, false, true, MetaModifier::Command);
            assert!(matches!(
                parts[0],
                KeymapPart::Asset { path: "keymaps/default-macos.json", ghosts: part_ghosts, .. }
                    if part_ghosts == ghosts
            ));
            assert!(parts[1..].iter().all(|part| matches!(
                part,
                KeymapPart::Leader { .. }
                    | KeymapPart::Asset {
                        ghosts: GhostFilter::None,
                        ..
                    }
            )));
        }
        assert_eq!(
            profile_keymap(BaseKeymap::Emacs, false),
            profile_keymap_for_platform(
                BaseKeymap::Emacs,
                false,
                cfg!(target_os = "macos"),
                MetaModifier::Alt
            )
        );
    }

    #[test]
    fn command_meta_part_loads_only_for_macos_emacs_under_command() {
        for base in [
            BaseKeymap::Emacs,
            BaseKeymap::VSCode,
            BaseKeymap::Vim,
            BaseKeymap::None,
        ] {
            for macos in [false, true] {
                for meta in [MetaModifier::Alt, MetaModifier::Command] {
                    let parts = profile_keymap_for_platform(base, false, macos, meta);
                    let loaded = parts.iter().any(|part| {
                        matches!(part, KeymapPart::Asset { path, .. } if *path == COMMAND_META_KEYMAP_PATH)
                    });
                    let expected =
                        base == BaseKeymap::Emacs && macos && meta == MetaModifier::Command;
                    assert_eq!(loaded, expected, "{base:?} macos={macos} {meta:?}");
                    if expected {
                        assert!(
                            matches!(
                                parts.last(),
                                Some(KeymapPart::Asset { path, transform: PartTransform::None, .. })
                                    if *path == COMMAND_META_KEYMAP_PATH
                            ),
                            "loaded last and untransformed"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn lowercase_aliases_parse() {
        for (name, expected) in [
            ("emacs", BaseKeymapContent::Emacs),
            ("vscode", BaseKeymapContent::VSCode),
            ("none", BaseKeymapContent::None),
            ("vim", BaseKeymapContent::Vim),
            ("Vim", BaseKeymapContent::Vim),
            ("Emacs", BaseKeymapContent::Emacs),
            ("VSCode", BaseKeymapContent::VSCode),
            ("None", BaseKeymapContent::None),
        ] {
            let content: BaseKeymapContent = serde_json::from_str(&format!("\"{name}\"")).unwrap();
            assert_eq!(content, expected, "{name}");
        }
        assert_eq!(
            serde_json::to_string(&BaseKeymapContent::VSCode).unwrap(),
            "\"VSCode\""
        );
    }

    #[test]
    fn retired_values_are_not_options() {
        for name in RETIRED {
            assert!(
                BaseKeymap::OPTIONS
                    .iter()
                    .all(|(label, _)| !label.contains(name)),
                "{name}"
            );
        }
    }

    #[test]
    fn options_have_assets_only_where_needed() {
        for (_, keymap) in BaseKeymap::OPTIONS {
            if let Some(path) = keymap.asset_path() {
                assert!(path.contains("emacs"), "{path}");
            }
        }
    }
}
