//! Every `emacs::` action. Each count-taking action has a `count` argument: `None` means no
//! prefix was given, which repeat commands treat as 1. Only actions with a registered handler
//! are dispatchable; later steps register the rest.

use gpui::{Action, actions};

use crate::prefix_arg::CountArg;
use schemars::JsonSchema;
use serde::Deserialize;

actions!(
    emacs,
    [
        /// Cancels the current operation: clears the region, closes popups, ends mark mode.
        KeyboardQuit,
        /// Copies the current lines below and comments out the originals.
        DuplicateAndComment,
        /// Comments or uncomments the region, or the current line.
        CommentDwim,
        /// Deletes the blank lines around the cursor.
        DeleteBlankLines,
        /// Moves the cursor to the middle, top or bottom visible line, cycling.
        Reposition,
        /// Switches the Meta key on macOS between Option and Command. Only macOS lists it.
        ToggleMetaKey,
    ]
);

actions!(
    cursor,
    [
        /// Flips the cursor between a block and a bar for this session.
        ToggleStyle,
    ]
);

macro_rules! count_action {
    ($(#[$meta:meta])* $name:ident) => {
        count_action!($(#[$meta])* $name; false);
    };
    ($(#[$meta:meta])* $name:ident; $inserts:expr) => {
        $(#[$meta])*
        #[derive(PartialEq, Clone, Debug, Deserialize, Default, JsonSchema, Action)]
        #[action(namespace = emacs)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            /// The prefix argument; absent when none was given.
            #[serde(default)]
            pub count: Option<i32>,
        }

        impl CountArg for $name {
            const READS: bool = true;
            const INSERTS: bool = $inserts;

            fn count(&self) -> Option<i32> {
                self.count
            }

            fn with_count(&self, count: i32) -> Option<Self> {
                Some(Self { count: Some(count) })
            }
        }
    };
}

macro_rules! motion_action {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(PartialEq, Clone, Debug, Deserialize, Default, JsonSchema, Action)]
        #[action(namespace = emacs)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            /// The prefix argument; absent when none was given.
            #[serde(default)]
            pub count: Option<i32>,
            /// Extends the region instead of moving the cursor alone.
            #[serde(default)]
            pub select: bool,
        }

        impl CountArg for $name {
            const READS: bool = true;

            fn count(&self) -> Option<i32> {
                self.count
            }

            fn with_count(&self, count: i32) -> Option<Self> {
                Some(Self { count: Some(count), ..self.clone() })
            }
        }
    };
}

macro_rules! zap_action {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(PartialEq, Clone, Debug, Deserialize, Default, JsonSchema, Action)]
        #[action(namespace = emacs)]
        #[serde(deny_unknown_fields)]
        pub struct $name {
            /// The prefix argument; absent when none was given.
            #[serde(default)]
            pub count: Option<i32>,
            /// The character to zap to; absent to ask for it.
            #[serde(default)]
            pub char: Option<char>,
        }

        impl CountArg for $name {
            const READS: bool = true;

            fn count(&self) -> Option<i32> {
                self.count
            }

            fn with_count(&self, count: i32) -> Option<Self> {
                Some(Self { count: Some(count), ..self.clone() })
            }
        }
    };
}

/// Implements `CountArg` with the defaults for actions that take no count.
macro_rules! no_count {
    ($($name:ident),* $(,)?) => {
        $(impl CountArg for $name {})*
    };
}

no_count!(
    KeyboardQuit,
    DuplicateAndComment,
    CommentDwim,
    DeleteBlankLines,
    Reposition,
    AppendNextKill,
    BrowseKillRing,
    ExchangePointAndMark,
    PopMark,
    PopGlobalMark,
    BeginningOfBuffer,
    EndOfBuffer,
    XrefFindDefinitions,
    XrefFindImplementations,
    SymbolJumpNext,
    SymbolJumpPrev,
    SymbolOverlayPut,
    SymbolOverlayRemoveAll,
    GotoStackPush,
    RectangleMarkMode,
    CopyRectangleAsKill,
    KillRectangle,
    DeleteRectangle,
    OpenRectangle,
    ClearRectangle,
    StringRectangle,
    YankRectangle,
    KeepRectangle,
    DabbrevExpand,
    Ignore,
);

/// Starts or extends the prefix argument: C-u.
#[derive(PartialEq, Clone, Debug, Default, Deserialize, JsonSchema, Action)]
#[action(namespace = emacs)]
#[serde(deny_unknown_fields)]
pub struct UniversalArgument;

/// Starts or extends the prefix argument with a digit: M-0 to M-9.
#[derive(PartialEq, Clone, Debug, Default, Deserialize, JsonSchema, Action)]
#[action(namespace = emacs)]
#[serde(deny_unknown_fields)]
pub struct DigitArgument {
    /// The digit, 0 to 9.
    #[serde(default)]
    pub digit: u8,
}

/// Starts or extends the prefix argument as negative: M--.
#[derive(PartialEq, Clone, Debug, Default, Deserialize, JsonSchema, Action)]
#[action(namespace = emacs)]
#[serde(deny_unknown_fields)]
pub struct NegativeArgument;

impl CountArg for UniversalArgument {
    const BUILDS: bool = true;
}

impl CountArg for DigitArgument {
    const BUILDS: bool = true;
}

impl CountArg for NegativeArgument {
    const BUILDS: bool = true;
}

motion_action!(
    /// Moves forward over N words.
    ForwardWord
);
motion_action!(
    /// Moves backward over N words.
    BackwardWord
);
motion_action!(
    /// Moves forward over N sentences.
    ForwardSentence
);
motion_action!(
    /// Moves backward over N sentences.
    BackwardSentence
);
count_action!(
    /// Kills to the end of the Nth sentence after the cursor.
    KillSentence
);
motion_action!(
    /// Moves forward over N balanced expressions.
    ForwardSexp
);
motion_action!(
    /// Moves backward over N balanced expressions.
    BackwardSexp
);
count_action!(
    /// Sets the mark and selects the paragraph; repeated, extends over the next one.
    MarkParagraph
);
count_action!(
    /// Sets the mark and selects the next word; repeated, extends over the next one.
    MarkWord
);
count_action!(
    /// Sets the mark and selects the next expression; repeated, extends over the next one.
    MarkSexp
);
actions!(
    emacs,
    [
        /// Completes the word before the cursor from other words; repeated, tries the next one.
        DabbrevExpand,
        /// Does nothing and consumes the key.
        Ignore,
    ]
);
count_action!(
    /// Kills to the end of the Nth word after the cursor.
    KillWord
);
count_action!(
    /// Kills back to the start of the Nth word before the cursor.
    BackwardKillWord
);
count_action!(
    /// Converts the next N words to upper case.
    UpcaseWord
);
count_action!(
    /// Converts the next N words to lower case.
    DowncaseWord
);
count_action!(
    /// Capitalizes the next N words.
    CapitalizeWord
);
count_action!(
    /// Converts the N words before the cursor to upper case; the cursor stays.
    UpcasePreviousWord
);
count_action!(
    /// Converts the N words before the cursor to lower case; the cursor stays.
    DowncasePreviousWord
);
count_action!(
    /// Capitalizes the N words before the cursor; the cursor stays.
    CapitalizePreviousWord
);
count_action!(
    /// Moves the word before the cursor N words forward.
    TransposeWords
);
count_action!(
    /// Moves the word before the cursor N words backward.
    TransposeWordsReverse
);
count_action!(
    /// Moves the character before the cursor N characters forward.
    TransposeChars
);
count_action!(
    /// Moves the line above the cursor past the next N lines.
    TransposeLines
);
count_action!(
    /// Moves the current lines up by N lines.
    MoveLineUp
);
count_action!(
    /// Moves the current lines down by N lines.
    MoveLineDown
);
count_action!(
    /// Duplicates the region, or the current line N times.
    DuplicateLine;
    true
);
count_action!(
    /// Inserts N newlines after the cursor and leaves the cursor before them.
    OpenLine;
    true
);
count_action!(
    /// Copies N characters from the nearest non-blank line above.
    CopyFromAbove
);
count_action!(
    /// Deletes the spaces and tabs around the cursor.
    DeleteHorizontalSpace
);
count_action!(
    /// Leaves exactly N spaces around the cursor.
    JustOneSpace;
    true
);
zap_action!(
    /// Kills up to and including the Nth occurrence of a character.
    ZapToChar
);
zap_action!(
    /// Kills up to, not including, the Nth occurrence of a character.
    ZapUpToChar
);
zap_action!(
    /// Kills back to and including the Nth previous occurrence of a character.
    ZapBackToChar
);
zap_action!(
    /// Kills back to, not including, the Nth previous occurrence of a character.
    ZapBackUpToChar
);
count_action!(
    /// Kills to the end of the line, or through the Nth line end.
    KillLine
);
count_action!(
    /// Kills the region, or N whole lines when there is none.
    KillRegionOrLine
);
count_action!(
    /// Copies the region, or N whole lines when there is none.
    CopyRegionOrLine
);
count_action!(
    /// Kills N whole lines, newline included, wherever the cursor is on the line.
    KillWholeLine
);
actions!(
    emacs,
    [
        /// Makes the next kill append to the newest kill ring entry.
        AppendNextKill,
        /// Lists the kill ring in the minibuffer and inserts the chosen entry.
        BrowseKillRing,
    ]
);
count_action!(
    /// Inserts the newest kill ring entry at the cursor, or the Nth newest with a count.
    Yank
);
count_action!(
    /// Right after a yank, replaces the yanked text with the next older kill ring entry.
    YankPop
);
count_action!(
    /// Scrolls the cursor line to the middle, top or bottom of the window, cycling.
    Recenter
);
count_action!(
    /// Jumps to a line, asking for it when no count is given.
    GotoLine
);
count_action!(
    /// Expands the selection to the next larger syntax node.
    ExpandRegion
);
count_action!(
    /// Contracts the selection to the previous smaller syntax node.
    ContractRegion
);
actions!(
    emacs,
    [
        /// Swaps the cursor and the mark, or the two ends of the region.
        ExchangePointAndMark,
        /// Moves the cursor to the mark and takes the previous mark off the ring.
        PopMark,
        /// Goes back to the newest earlier location in another file.
        PopGlobalMark,
        /// Moves the cursor to the start of the buffer, pushing the mark first.
        BeginningOfBuffer,
        /// Moves the cursor to the end of the buffer, pushing the mark first.
        EndOfBuffer,
        /// Goes to the definition of the symbol at the cursor, pushing the mark first.
        XrefFindDefinitions,
        /// Goes to the implementation of the symbol at the cursor, pushing the mark first.
        XrefFindImplementations,
    ]
);
actions!(
    emacs,
    [
        /// Jumps to the next occurrence of the symbol at the cursor: symbol-jump-next.
        SymbolJumpNext,
        /// Jumps to the previous occurrence of the symbol at the cursor: symbol-jump-prev.
        SymbolJumpPrev,
        /// Highlights every occurrence of the symbol at the cursor: symbol-overlay-put.
        SymbolOverlayPut,
        /// Removes every symbol highlight: symbol-overlay-remove-all.
        SymbolOverlayRemoveAll,
        /// Goes back in the goto stack: goto-stack-back.
        GotoStackBack,
        /// Goes forward in the goto stack: goto-stack-forward.
        GotoStackForward,
        /// Pushes the current location onto the goto stack: goto-stack-push.
        GotoStackPush,
        /// Lists the xref history: xref-history-list.
        XrefHistoryList,
    ]
);
count_action!(
    /// Sets the mark at the cursor and starts the region, or deactivates the region.
    SetMarkCommand
);
actions!(
    emacs,
    [
        /// Starts or ends selecting a rectangle between the mark and the cursor.
        RectangleMarkMode,
        /// Copies the rectangle between the mark and the cursor to the kill ring.
        CopyRectangleAsKill,
        /// Deletes the rectangle between the mark and the cursor and saves it to the kill ring.
        KillRectangle,
        /// Deletes the rectangle between the mark and the cursor without saving it.
        DeleteRectangle,
        /// Inserts blank space where the rectangle is, pushing its text to the right.
        OpenRectangle,
        /// Replaces the rectangle between the mark and the cursor with spaces.
        ClearRectangle,
        /// Replaces each row of the rectangle with a string, asking for it.
        StringRectangle,
        /// Inserts the newest rectangle from the kill ring with its top left at the cursor.
        YankRectangle,
        /// Keeps only the rectangle's text on its rows and deletes the rest of those rows.
        KeepRectangle,
    ]
);
