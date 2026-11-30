//! Resolution of a macOS key code into a keystroke key, independent of the platform.
//!
//! The macOS backend asks the current keyboard layout what a key types with
//! various modifiers and this module decides which of those characters becomes
//! the keystroke key. It is a pure function over a [`MacKeyLayout`], so it
//! compiles and is tested on every platform.
//!
//! Known limit: a character that a layout types only with Option (`{` and `}`
//! on German and French layouts, for example) arrives as `cmd-alt-<key>`
//! (`cmd-alt-8`), not as `cmd-{`. Behavior here is unchanged by that limit.

/// Modifier mask for no modifiers, as passed to `UCKeyTranslate`.
pub const NO_MOD: u32 = 0;
/// Modifier mask for Command, as passed to `UCKeyTranslate`.
pub const CMD_MOD: u32 = 1;
/// Modifier mask for Shift, as passed to `UCKeyTranslate`.
pub const SHIFT_MOD: u32 = 2;
/// Modifier mask for Option, as passed to `UCKeyTranslate`.
pub const OPTION_MOD: u32 = 8;

/// A keyboard layout that can say what a key types under a modifier mask.
pub trait MacKeyLayout {
    /// The characters the key with `key_code` types under `modifiers`
    /// (a combination of the `*_MOD` masks).
    fn chars_for_modified_key(&self, key_code: u16, modifiers: u32) -> String;
}

/// The modifier keys held during a key event.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MacKeyFlags {
    /// Control is held.
    pub control: bool,
    /// Option is held.
    pub alt: bool,
    /// Shift is held.
    pub shift: bool,
    /// Command is held.
    pub command: bool,
    /// Function is held.
    pub function: bool,
}

/// The outcome of resolving a key event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedKey {
    /// The keystroke key.
    pub key: String,
    /// The text the key types, when no control, command or function is held.
    pub key_char: Option<String>,
    /// Whether shift still counts as a modifier (cleared when the key already
    /// carries the shift).
    pub shift: bool,
}

fn always_use_command_layout(layout: &dyn MacKeyLayout) -> bool {
    if layout.chars_for_modified_key(0, NO_MOD).is_ascii() {
        return false;
    }

    layout.chars_for_modified_key(0, CMD_MOD).is_ascii()
}

/// Resolves the key and typed text of a key event from the layout.
pub fn resolve(key_code: u16, flags: MacKeyFlags, layout: &dyn MacKeyLayout) -> ResolvedKey {
    let MacKeyFlags {
        control,
        alt,
        mut shift,
        command,
        function,
    } = flags;
    let mut key_char = None;

    // Cases to test when modifying this:
    //
    //           qwerty key | none | cmd   | cmd-shift
    // * Armenian         s | ս    | cmd-s | cmd-shift-s  (layout is non-ASCII, so we use cmd layout)
    // * Dvorak+QWERTY    s | o    | cmd-s | cmd-shift-s  (layout switches on cmd)
    // * Ukrainian+QWERTY s | с    | cmd-s | cmd-shift-s  (macOS reports cmd-s instead of cmd-S)
    // * Czech            7 | ý    | cmd-ý | cmd-7        (layout has shifted numbers)
    // * Norwegian        7 | 7    | cmd-7 | cmd-/        (macOS reports cmd-shift-7 instead of cmd-/)
    // * Russian          7 | 7    | cmd-7 | cmd-&        (shift-7 is . but when cmd is down, should use cmd layout)
    // * German QWERTZ    ; | ö    | cmd-ö | cmd-Ö        (Zed's shift special case only applies to a-z)
    //
    let mut chars_ignoring_modifiers = layout.chars_for_modified_key(key_code, NO_MOD);
    let mut chars_with_shift = layout.chars_for_modified_key(key_code, SHIFT_MOD);
    let always_use_cmd_layout = always_use_command_layout(layout);

    // Handle Dvorak+QWERTY / Russian / Armenian
    if command || always_use_cmd_layout {
        let chars_with_cmd = layout.chars_for_modified_key(key_code, CMD_MOD);
        let chars_with_both = layout.chars_for_modified_key(key_code, CMD_MOD | SHIFT_MOD);

        // We don't do this in the case that the shifted command key generates
        // the same character as the unshifted command key (Norwegian, e.g.)
        if chars_with_both != chars_with_cmd {
            chars_with_shift = chars_with_both;

        // Handle edge-case where cmd-shift-s reports cmd-s instead of
        // cmd-shift-s (Ukrainian, etc.)
        } else if chars_with_cmd.to_ascii_uppercase() != chars_with_cmd {
            chars_with_shift = chars_with_cmd.to_ascii_uppercase();
        }
        chars_ignoring_modifiers = chars_with_cmd;
    }

    if !control && !command && !function {
        let mut mods = NO_MOD;
        if shift {
            mods |= SHIFT_MOD;
        }
        if alt {
            mods |= OPTION_MOD;
        }

        key_char = Some(layout.chars_for_modified_key(key_code, mods));
    }

    let key = if shift
        && chars_ignoring_modifiers
            .chars()
            .all(|c| c.is_ascii_lowercase())
    {
        chars_ignoring_modifiers
    } else if shift {
        shift = false;
        chars_with_shift
    } else {
        chars_ignoring_modifiers
    };

    ResolvedKey {
        key,
        key_char,
        shift,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY_S: u16 = 1;
    const KEY_5: u16 = 23;
    const KEY_8: u16 = 28;
    const KEY_RIGHT_BRACKET: u16 = 30;
    const KEY_LEFT_BRACKET: u16 = 33;
    const KEY_APOSTROPHE: u16 = 39;
    const KEY_COMMA: u16 = 43;
    const KEY_PERIOD: u16 = 47;
    const KEY_ISO_SECTION: u16 = 10;

    type Table = &'static [(u16, u32, &'static str)];

    /// A hand-written layout. Command is ignored unless `cmd_uses` names a
    /// table to switch to when Command is down (Dvorak-QWERTY, Armenian).
    struct FakeLayout {
        table: Table,
        cmd_uses: Option<Table>,
    }

    impl MacKeyLayout for FakeLayout {
        fn chars_for_modified_key(&self, key_code: u16, modifiers: u32) -> String {
            let (table, mods) = match self.cmd_uses {
                Some(cmd_table) if modifiers & CMD_MOD != 0 => (cmd_table, modifiers & !CMD_MOD),
                _ => (self.table, modifiers & !CMD_MOD),
            };
            table
                .iter()
                .find(|(code, m, _)| *code == key_code && *m == mods)
                .map(|(_, _, chars)| chars.to_string())
                .unwrap_or_default()
        }
    }

    const US: Table = &[
        (0, NO_MOD, "a"),
        (KEY_S, NO_MOD, "s"),
        (KEY_S, SHIFT_MOD, "S"),
        (KEY_5, NO_MOD, "5"),
        (KEY_5, SHIFT_MOD, "%"),
        (KEY_5, SHIFT_MOD | OPTION_MOD, "ﬁ"),
        (KEY_8, NO_MOD, "8"),
        (KEY_8, SHIFT_MOD, "*"),
        (KEY_RIGHT_BRACKET, NO_MOD, "]"),
        (KEY_RIGHT_BRACKET, SHIFT_MOD, "}"),
        (KEY_LEFT_BRACKET, NO_MOD, "["),
        (KEY_LEFT_BRACKET, SHIFT_MOD, "{"),
        (KEY_COMMA, NO_MOD, ","),
        (KEY_COMMA, SHIFT_MOD, "<"),
        (KEY_PERIOD, NO_MOD, "."),
        (KEY_PERIOD, SHIFT_MOD, ">"),
    ];

    // UK differs from US on the section key and shifted 3, neither used here.
    const UK: Table = US;

    const GERMAN: Table = &[
        (0, NO_MOD, "a"),
        (KEY_5, NO_MOD, "5"),
        (KEY_5, SHIFT_MOD, "%"),
        (KEY_8, NO_MOD, "8"),
        (KEY_8, SHIFT_MOD, "("),
        (KEY_8, OPTION_MOD, "{"),
        (KEY_ISO_SECTION, NO_MOD, "<"),
        (KEY_ISO_SECTION, SHIFT_MOD, ">"),
    ];

    const FRENCH: Table = &[
        (0, NO_MOD, "q"),
        (KEY_8, NO_MOD, "_"),
        (KEY_8, SHIFT_MOD, "8"),
        (KEY_APOSTROPHE, NO_MOD, "ù"),
        (KEY_APOSTROPHE, SHIFT_MOD, "%"),
        (KEY_ISO_SECTION, NO_MOD, "<"),
        (KEY_ISO_SECTION, SHIFT_MOD, ">"),
    ];

    const DVORAK: Table = &[
        (0, NO_MOD, "a"),
        (KEY_S, NO_MOD, "o"),
        (KEY_S, SHIFT_MOD, "O"),
    ];

    const ARMENIAN: Table = &[
        (0, NO_MOD, "ա"),
        (KEY_S, NO_MOD, "ս"),
        (KEY_S, SHIFT_MOD, "Ս"),
    ];

    fn layout(table: Table) -> FakeLayout {
        FakeLayout {
            table,
            cmd_uses: None,
        }
    }

    fn cmd() -> MacKeyFlags {
        MacKeyFlags {
            command: true,
            ..Default::default()
        }
    }

    fn cmd_shift() -> MacKeyFlags {
        MacKeyFlags {
            command: true,
            shift: true,
            ..Default::default()
        }
    }

    #[test]
    fn mac_keystroke_us_and_uk_command_shift_symbols() {
        for table in [US, UK] {
            let layout = layout(table);
            for (code, expected) in [
                (KEY_5, "%"),
                (KEY_PERIOD, ">"),
                (KEY_COMMA, "<"),
                (KEY_LEFT_BRACKET, "{"),
                (KEY_RIGHT_BRACKET, "}"),
            ] {
                let resolved = resolve(code, cmd_shift(), &layout);
                assert_eq!(resolved.key, expected);
                assert!(!resolved.shift, "key {code}");
                assert_eq!(resolved.key_char, None);
            }
        }
    }

    #[test]
    fn mac_keystroke_german_and_french_command_symbols() {
        let german = layout(GERMAN);
        let french = layout(FRENCH);

        let resolved = resolve(KEY_5, cmd_shift(), &german);
        assert_eq!((resolved.key.as_str(), resolved.shift), ("%", false));
        let resolved = resolve(KEY_APOSTROPHE, cmd_shift(), &french);
        assert_eq!((resolved.key.as_str(), resolved.shift), ("%", false));

        for layout in [&german, &french] {
            assert_eq!(resolve(KEY_ISO_SECTION, cmd(), layout).key, "<");
            let resolved = resolve(KEY_ISO_SECTION, cmd_shift(), layout);
            assert_eq!((resolved.key.as_str(), resolved.shift), (">", false));
        }

        // Command-Option-8 on German stays the 8 key with alt (`cmd-alt-8`),
        // not `cmd-{`: resolve does not consume alt.
        let flags = MacKeyFlags {
            command: true,
            alt: true,
            ..Default::default()
        };
        let resolved = resolve(KEY_8, flags, &german);
        assert_eq!(resolved.key, "8");
        assert_eq!(resolved.key_char, None);
    }

    #[test]
    fn mac_keystroke_letters_keep_shift() {
        let resolved = resolve(KEY_S, cmd_shift(), &layout(US));
        assert_eq!(resolved.key, "s");
        assert!(resolved.shift);
    }

    #[test]
    fn mac_keystroke_option_shift_without_command() {
        let flags = MacKeyFlags {
            alt: true,
            shift: true,
            ..Default::default()
        };
        let resolved = resolve(KEY_5, flags, &layout(US));
        assert_eq!(resolved.key_char.as_deref(), Some("ﬁ"));
        assert_eq!(resolved.key, "%");
        assert!(!resolved.shift);
    }

    #[test]
    fn mac_keystroke_dvorak_qwerty_uses_command_layout() {
        let layout = FakeLayout {
            table: DVORAK,
            cmd_uses: Some(US),
        };
        assert_eq!(resolve(KEY_S, MacKeyFlags::default(), &layout).key, "o");
        assert_eq!(resolve(KEY_S, cmd(), &layout).key, "s");
        let resolved = resolve(KEY_S, cmd_shift(), &layout);
        assert_eq!(resolved.key, "s");
        assert!(resolved.shift);
    }

    #[test]
    fn mac_keystroke_non_ascii_layout_always_uses_command_layout() {
        let layout = FakeLayout {
            table: ARMENIAN,
            cmd_uses: Some(US),
        };
        let resolved = resolve(KEY_S, MacKeyFlags::default(), &layout);
        assert_eq!(resolved.key, "s");
        // The typed text still comes from the layout itself.
        assert_eq!(resolved.key_char.as_deref(), Some("ս"));
    }
}
