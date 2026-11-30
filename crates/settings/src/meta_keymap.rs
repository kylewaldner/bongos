//! Which modifier acts as Meta in the Emacs keymap.

use crate::BaseKeymap;
use crate::MacMetaKey;

/// The modifier the keymap's Meta bindings are written with.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MetaModifier {
    Alt,
    Command,
}

/// Command acts as Meta only on macOS, under the Emacs base keymap, when the user chose it.
/// Every other case keeps Alt.
pub fn meta_modifier(macos: bool, base: BaseKeymap, choice: MacMetaKey) -> MetaModifier {
    if macos && base == BaseKeymap::Emacs && choice == MacMetaKey::Command {
        MetaModifier::Command
    } else {
        MetaModifier::Alt
    }
}
