# Command or Option as Meta on macOS

With the Emacs keymap on macOS, the Command key is Meta by default: `M-x` is Command-X, `M-f` is
Command-F. Option stays an ordinary modifier, so Option-E then E types an accented e. The keymap
view, the menus and the command palette show the physical key you press.

Linux and Windows are unchanged: Alt is Meta there. The VS Code and Vim base keymaps are unchanged
too, and keep every Command shortcut they have.

## Switching back to Option

Set `emacs.macos_meta_key` in your settings file:

```json
{ "emacs": { "macos_meta_key": "option" } }
```

The values are `"command"` (the default) and `"option"`. Any other value is ignored and the
default applies. The Settings page has the same choice, and the command `emacs: toggle meta key`
writes the other value. A change applies at once in open windows, terminals, dialogs and the prompt
editor. An explicit `"option"` is never rewritten, and neither is `option_as_meta` in the terminal
settings, which wins over this setting for the terminal when you set it.

## What Command-as-Meta takes

Every Meta chord of the Emacs keymap moves from Option to Command, so the Command chord below runs
the Meta command instead of its usual macOS action. The macOS action is still reachable another way:

| Command chord | Becomes | The macOS action is reached by |
|---|---|---|
| Command-Q | `M-q` rewrap | `C-x C-c` quit, the menu, `M-x` |
| Command-W | `M-w` copy region or line | `C-x 5 0` or `C-x 0` close, the menu |
| Command-V | `M-v` page up | `C-y` yank, the menu |
| Command-C | `M-c` capitalize word | `M-w`, the menu |
| Command-X | `M-x` command palette | `C-w` kill region or line, the menu |
| Command-Z, Command-Shift-Z | `M-z`, `M-Z` zap | `C-/`, `C-_` undo; `M-_` redo |
| Command-F, B, D, L, U, T, Y, M, R, G, N, P, I | the matching `M-` chord | `C-s` search; the menus; `C-x 5 2` new window; `M-x` |
| Command-S | `M-s` prefix | `C-x C-s` save |
| Command-; | `M-;` avy jump | not a macOS shortcut |
| Command-. ? ^ < > { } % | xref, project search, join lines, buffer start and end, paragraphs, query replace | `C-Home`, `C-End` |
| Command-A, E, K, J, @, \, /, , | sentence moves and kill, comment newline, mark word, delete horizontal space, dabbrev, go back | `C-x h` select all; `C-x C-;` comments; the Settings menu item; `M-x` |
| Control-Command-F, B, J, @, \, V, Shift-V | expression moves, newline, mark expression, indent region, scroll the other window | full screen stays on Fn-F and `M-x`; a terminal keeps Control-Command-V |
| Command-0 to 9, Command-- | digit and negative argument | font size and tabs through `M-x` |
| Command-Left, Right, Up, Down, Backspace, Delete | word moves, line moves, backward kill word | `C-a`, `C-e`, `C-Home`, `C-End` |

The first keystrokes of every binding that uses Meta (so a `ctrl-x` line appears for `C-x M-o`
style bindings), generated from `assets/keymaps/macos/emacs.json` and
`assets/keymaps/specific-overrides-macos.json` (a test fails when this list and the keymaps differ):

<!-- chords:begin -->
- `cmd-%`
- `cmd-,`
- `cmd--`
- `cmd-.`
- `cmd-/`
- `cmd-0`
- `cmd-1`
- `cmd-2`
- `cmd-3`
- `cmd-4`
- `cmd-5`
- `cmd-6`
- `cmd-7`
- `cmd-8`
- `cmd-9`
- `cmd-;`
- `cmd-<`
- `cmd->`
- `cmd-?`
- `cmd-@`
- `cmd-[`
- `cmd-\`
- `cmd-]`
- `cmd-^`
- `cmd-_`
- `cmd-a`
- `cmd-b`
- `cmd-backspace`
- `cmd-c`
- `cmd-ctrl-%`
- `cmd-ctrl-;`
- `cmd-ctrl-@`
- `cmd-ctrl-\`
- `cmd-ctrl-b`
- `cmd-ctrl-f`
- `cmd-ctrl-j`
- `cmd-ctrl-k`
- `cmd-ctrl-left`
- `cmd-ctrl-r`
- `cmd-ctrl-right`
- `cmd-ctrl-s`
- `cmd-ctrl-shift-v`
- `cmd-ctrl-shift-z`
- `cmd-ctrl-v`
- `cmd-ctrl-w`
- `cmd-ctrl-y`
- `cmd-ctrl-z`
- `cmd-d`
- `cmd-delete`
- `cmd-down`
- `cmd-e`
- `cmd-f`
- `cmd-g`
- `cmd-i`
- `cmd-j`
- `cmd-k`
- `cmd-l`
- `cmd-left`
- `cmd-m`
- `cmd-n`
- `cmd-o`
- `cmd-p`
- `cmd-q`
- `cmd-r`
- `cmd-right`
- `cmd-s`
- `cmd-shift-c`
- `cmd-shift-i`
- `cmd-shift-l`
- `cmd-shift-t`
- `cmd-shift-u`
- `cmd-shift-y`
- `cmd-shift-z`
- `cmd-space`
- `cmd-t`
- `cmd-u`
- `cmd-up`
- `cmd-v`
- `cmd-w`
- `cmd-x`
- `cmd-y`
- `cmd-z`
- `cmd-{`
- `cmd-}`
- `ctrl-x`
<!-- chords:end -->

## Command chords that do nothing

A Command or Command-Shift chord on a printable key (a letter, a digit, punctuation, or Space)
that no Meta chord above takes does nothing, so a Command chord never runs a macOS shortcut where
you expect Meta. Command-Shift-A and Command-Shift-P are unbound this way, and Command-A,
Command-, (Settings), Command-K and Command-/ are Meta chords (`M-a`, `M-,`, `M-k` and `M-/`);
`C-x h` selects all, and the Settings and Open menu items stay clickable without a Command key.
Chords with Control or Option, and Command with any other key (Return, Tab, the arrows, Escape,
Backspace, Delete, Home, End, the page keys and the function keys), keep their bindings, so
Command-Return still commits and confirms.

Two chords are kept and keep their macOS action: Command-H (Hide, and split left in the file
finder) and Command-` (cycle windows). No Meta binding moves onto them, so with Command as Meta
`M-h` (mark-paragraph) is `C-c h` instead, and an `` M-` `` command is reached through `M-x`.

Where a surface lost its only key this way, it has an Emacs key: `C-c a` opens a picker's actions
menu (and the recent projects actions), `C-c p` selects the previous file finder entry, `C-c j`
and `C-c k` split down and up from the file and text finders, `C-c n` adds a toolchain in the
toolchain selector, and `C-c ,` opens the settings file from the settings window. Everything else
is in a menu or in `M-x`.

macOS keeps Command-Space, Command-Tab, Command-Shift-Tab, Command-Shift-3, Command-Shift-4,
Command-Control-Q and Command-Option-Escape for itself, so a Meta binding on them cannot fire. The
two that matter have a stand-in: `C-c SPC` is `M-SPC` (just one space) and `C-c %` is `M-%` (query
replace). The keymap view marks the chords macOS keeps.

## The meta word in your keymap

In `keymap.json` you may write `meta-` for the Meta key: `meta-x` is `alt-x` or `cmd-x`, whichever
is Meta right now, so one keymap works under both settings. `alt-` and `cmd-` keep their physical
meaning.

## Layout limit

Command-Shift chords match by the character the layout types with Command and Shift
(`M-%` is Command-Shift-5 on a US layout). A character a layout types only with Option, such as
`{`, `}`, `[`, `]` and `@` on German and French layouts, arrives as Command-Option-key, so `M-{`
and `M-}` cannot fire as Command chords there. Reach them with `M-x`, or switch back to Option.
