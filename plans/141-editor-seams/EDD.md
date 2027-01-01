# Editor seams EDD

## Designed ahead

Designed ahead on 2026-12-30 against bongos `c3788655b8` while feature 79-hide-split-button was in flight; depends on unmerged: none. Step 1 refreshed this EDD against main `e077490d7` on 2026-12-31 (see Revisions); the "Today" section below is re-read at that commit.

## Summary

A refactor with no behavior change. Prefix-argument meanings are declared by action type from the
crate that owns the action, resolved as declaration, then namespace default, then `Ignored`, and a
checked-in meaning table of every registered action proves that nothing resolves differently. The
Emacs commands come from one `emacs_commands!` table, which also gives the kill-command set and
the last-command identity by type. The navigation prompts share a preview driver and a `NavPrompt`
builder. `BufferKind` gets default bodies and a `ReportKind` helper. The isearch kill source becomes
a direct call; the buffer-core slots that the crate graph forces to stay record why. The shared
keymap registration test from 120 gains the app menus, and the name-list and source-grep removal
tests go.

## Today (against `e077490d7`, re-read in step 1)

Every row below was re-read at `e077490d7`. A row whose numbers moved says so; a row with no note
matched the design-ahead text at `c3788655b8`.

| Claim of the brief | Found today |
|---|---|
| Name-keyed tables | `bongos_emacs/src/meanings.rs:10-89`: `REDIRECTS` (8, `:10`), `COUNT_FIELDS` (10, `:22`), `COUNT_ONLY` (1, `:36`), `IGNORED` (49, `:39`, 35 of them `review::`, not 45: the other review names are in `REDIRECTS`/`COUNT_FIELDS`); `declare_all` at `:92`, called from `prefix_arg::init` (`prefix_arg.rs:279`). |
| String `declare` | `prefix_arg.rs:45` `declare(cx, name: &str, Meaning)`, `:58` `meaning(cx, name) -> Option<Meaning>`; the registry is `HashMap<String, Meaning>` (`:39`). The repeat fallback is `None => Route::Repeat` in `intercept.rs:116`. |
| Redirect carries the count | It does not. `Route::Redirect` builds the target with `cx.build_action(target, None)` (`intercept.rs:288`); only `CountField`/`CountFieldSwap` build with `count_input(binding input, N)` (`intercept.rs:268-275`). A typed redirect keeps both exactly. |
| String callers outside `bongos_emacs` | 19 files in 17 crates: `bongos_avy`, `bongos_buffers/actions.rs`, `bongos_diagram`, `bongos_markdown/actions.rs`, `bongos_navigation/{actions.rs,quick/actions.rs}`, `bongos_notes/actions.rs`, `bongos_project_profile_ui/actions.rs`, `bongos_runners`, `bongos_save_flow`, `bongos_scratch/actions.rs`, `bongos_server/windows.rs`, `bongos_terminal`, `bongos_unattended_ui/{progress_report.rs,throughput_command.rs}`, `bongos_undo_tree`, `bongos_window`, `bongos_work/authority_commands.rs`. Most already loop over `A::name_for_type()`. Inside `bongos_emacs`: `global_mark.rs:48`, `goto_stack.rs:83`, `count_adapters.rs:73`, `bongos_emacs.rs:156-164`, `register` (`:295-306`). |
| Owners of the central names | `task::Advance`/`AdvanceOverride` `bongos_work`; `chat::*` `bongos_chat`; `task::New`/`NewWithoutPlan` `bongos_builder`; `prompts::*` `bongos_prompts`; `workflow::RetryStep*` `bongos_workflow_ui`; `review::*`, `task::NewReview` `bongos_review`; `isearch::*` `bongos_isearch`; `query_replace::*` `bongos_query_replace`; `emacs::*` `bongos_emacs`. Only `bongos_work` has `bongos_emacs` as a normal dependency (`bongos_work/Cargo.toml:25`); `bongos_chat` (`Cargo.toml:50`), `bongos_review` (`:54`) and `bongos_workflow_ui` (`:42`) have it only under `[dev-dependencies]`, and `bongos_prompts` and `bongos_builder` not at all. All five depend on `bongos_work`, so a normal `bongos_emacs` dependency adds no new transitive edge (review fix 5). |
| Late declarations | `register` declares `Reads`/`Ignored` inside `cx.observe_new::<Editor>` (`bongos_emacs.rs:166`), so an Emacs command has no declared meaning until the first editor exists; the five names at `:156-164` are declared early. |
| Command registration | `bongos_emacs::init` `:142-287`: 86 `register(...)` calls plus one closure for `actions::Ignore`; three field macros `count_action!` (`actions.rs:37`), `motion_action!` (`:67`), `zap_action!` (`:96`) and `no_count!` (`:126`). |
| String identities | `kill_ring_sink.rs:18-30` `KILL_COMMANDS` (11), `:35` `APPEND_NEXT_KILL`; `last_command.rs:8` stores `Option<&'static str>`, `:27-32` `is_prefix_action` by name; readers `kill.rs:88`, `dabbrev.rs:104`, `yank.rs:189`, `mark.rs:233`, `mark_unit.rs:69`, `recenter.rs:52`, `kill_ring_sink.rs:128`; the interceptor records `key_action` names (none for a `Type` route or a key with no action) and the redirect target's name, chosen before the target is built, so a failed build still records it (`intercept.rs:219-246`, `:241-242`, written at `:300`). Other writers of `last_command::record`: the keystroke observer `last_command.rs:15-20` (none for a key with no action), `browse_kill_ring.rs:13` (import and calls), `goto_stack.rs:22,46`, `xref_history.rs:73`, `global_mark.rs:20`, `quit.rs:115`, the per-command record in `register` (`bongos_emacs.rs:327`), and `kill_ring_sink_tests.rs:139,417` (which also imports `KILL_COMMANDS` at `:18` and compares it at `:512`) (review fix 6). |
| Preview adapters | `switcher.rs:89` (in `start_with`, `:72-138`), `goto_file.rs:323` (`start`, `:256-389`, only `FileTarget::Project` previews), `lines.rs:136` (`start`, `:90-216`, the only one with a row and range), `quick/session.rs:170` (method `on_preview`, `:168-190`, which also calls `self.end(cx)` on confirm and cancel). `open_query` is `quick/session.rs:261-378`. `add_pane_choices` has three production callers (`switcher.rs:122`, `lines.rs:179`, `quick/session.rs:370`), `add_pane_choices_where` one (`goto_file.rs:370`); the brief's "12 places" counted imports and tests. `PreviewSession` is `bongos_navigation/src/preview.rs:94`. |
| `BufferKind` | `bongos_buffers_core/src/live.rs:49-99`, nine required methods, five with defaults. Trivial four in `HelpKind` (`bongos_modes/src/help_view.rs:35`), `BufferListKind` and `SideKind` (test support). `RunnersKind` (`bongos_runners/src/buffers.rs:59`), `ProjectsListKind` (`bongos_project_view/src/list.rs:90`) and `ProjectViewKind` (`view.rs:57`) have trivial `kill_check`, `has_live_process`, `restore_record` but a real `kill` (they drop their model entry). |
| Isearch kill source | `bongos_isearch/src/seams.rs:20-39`; installer `crates/bongos/src/zed.rs:241` (`install_isearch_kill_source`, which passes `yank_text_unless_secret`; was `:237`), called at `main.rs:1093` (was `:1094`) and by `bongos_tests.rs:1661`; stub injection in `commands_tests.rs:108,120`. |
| Buffer-core slots | `live.rs:1025 set_kill_handler` (callers of `kill`/`kill_many`: `bongos_navigation/switcher_kill.rs:112`, `bongos_buffer_list/marks.rs:154,188`, `bongos_buffers/{kill.rs:74,limit.rs:250}`; stubs in `live_tests.rs:634`, `surface_tests.rs:227`, `switcher_kill_tests.rs:683`), `:1184 set_empty_window_fallback` (read in `run_empty_window_fallback` `:1455`, from `fill_left_pane` and `on_pane_event`; stubs in `live_tests.rs:246`, `bongos_window/split_tests.rs:556`), `:1197 set_create_handler` (one caller `bongos_navigation/switcher.rs:154`; the "dropped" log `:1208`), `surface.rs:655 set_side_handler` (read in `show_buffer` `:796`; stub `surface_tests.rs:384`), `bongos_buffers/save.rs:91` (installer `bongos_save_flow`, which depends on `bongos_buffers`), `restore.rs:160` (installer `bongos_server`, which depends on `bongos_buffers`). `bongos_buffers` depends on `bongos_navigation` and `bongos_minibuffer`; `bongos_navigation` and `bongos_window` depend on `bongos_buffers_core` only. |
| Removal tests | `terminal_removal_tests.rs` (140 lines): `no_source_or_asset_names_a_removed_open_path_name` (`:58`, also counts the three `terminal::Open` aliases), `no_terminal_setting_names_a_working_directory` (`:91`), `the_status_bar_has_no_terminal_item` (`:115`). `dock_removal_tests.rs` (161 lines): 14 names (`:14`), `no_dock_action_registers` (`:56`), `no_default_keymap_names_a_dock_action` (`:71`), `no_loaded_profile_binds_a_dock_action` (`:89`), `the_app_menus_have_no_dock_entry` (`:111`), `a_user_keymap_naming_a_removed_dock_action_binds_nothing` (`:130`), `the_binding_page_is_current_without_the_dock_rows` (`:150`). |
| 120's generic test | `bongos_keymap_tests/src/link.rs:217` `every_shipped_binding_names_a_registered_action` (every `BaseKeymap`, vim, platform, meta, plus every file under `assets/keymaps`), app-only stand-ins listed in `bongos_keymap_tests/app_actions.txt`. |
| Other sizes | `kill_tests.rs` 638 lines, `preview_tests.rs` 1,302, `meanings_tests.rs` 320. |
| Users of the central constants and of moved paths | `meanings_tests.rs:10` and `bongos_review/src/actions_tests.rs:4` import `REDIRECTS`, `COUNT_FIELDS`, `COUNT_ONLY`, `IGNORED` (bodies iterate them at `meanings_tests.rs:29-37,174,187-199,211,239` and `actions_tests.rs:276,288,312-319`); `intercept_tests.rs:110` redirects to the unregistered `"intercept_tests::Missing"` for the failed-build path. `bongos_emacs::actions::{ForwardWord, KillWord, ZapToChar, GotoLine}` are named by `bongos/src/zed/bongos_tests.rs:1435-1451`, `menus/go.rs:19`, `menus/edit.rs:22` and `minibuffer_placement_tests.rs:129-131`. |
| Deprecated aliases | `cx.all_action_names()` lists each alias beside its canonical name (`gpui/src/action.rs:329-343`); `cx.deprecated_actions_to_preferred_actions()` (`gpui/src/app.rs:2168`) maps alias to canonical. Aliases in other namespaces: `zed_actions/src/lib.rs:42-56` (`zed_actions::OpenSettings*`, `OpenKeymap*`), `:213-218`, `branches::OpenRecent` (`:289`), `settings_profile_selector::Toggle` (`:490`), `debugger::RerunLastSession` (`debugger_ui.rs:76`). |
| The table, generated (step 1) | `crates/bongos/src/zed/meaning_table.txt`: 1,991 rows (2,052 lines with the 61-line header), 399 of them with a declared meaning and the rest `Repeat`. 56 of the 58 namespaces listed in D2 have a registered action in the test app (`image` and `text_input` have none); the header lists those 56. |

## Design decisions

**D1. Typed declaration form (PRD question 1).** `prefix_arg::declare::<A: Action>(cx, Meaning)`
records the meaning under `A::name_for_type()`. A typo or a removed action is a compile error. No
`#[action(...)]` attribute and no trait: `gpui`'s action macro stays untouched, and a crate that
declares five meanings writes five lines or one `prefix_meanings!(cx, Ignored => [A, B, C], Reads =>
[D])` (a `macro_rules!` in `bongos_emacs` that expands to `declare::<_>` calls). The registry stays
keyed by name (`HashMap<&'static str, Meaning>`), because the interceptor looks actions up by
`action.name()`, which already gives the canonical name for a deprecated alias. The string
`declare` stays beside the typed one until step 13 deletes it; a second declaration of the same
name keeps the last, as today.

**D2. Resolution order and namespace defaults (PRD question 4).** `prefix_arg::resolve(cx, name)
-> Meaning` is the one reader the interceptor uses (`intercept.rs:108` and `:268`); `meaning(cx,
name) -> Option<Meaning>` keeps returning only the declaration, so every test that asserts
`meaning(..) == Some(..)` is unchanged. `Meaning` gains `Repeat` (what `None` means today). Before the
flip, `resolve` is "declaration, else `Repeat`". The flip (step 12) makes it "declaration, else the
namespace default (`declare_namespace_default(cx, "editor", Meaning::Repeat)`), else `Ignored`".
The namespace of a name is the text before its last `::`.

Which namespaces keep `Repeat`: exactly the registered namespaces that no `bongos_*` crate or the
app crate defines an action in. From today's code (a scan of `actions!` and `#[action(namespace =
...)]` outside tests and examples) that is: `activity_indicator`, `app_menu`, `bedrock`,
`branch_picker`, `buffer_search`, `cli`, `command_palette`, `console`, `copilot`, `csv`,
`diagnostics`, `edit_prediction`, `editor`, `encoding_selector`, `file_finder`, `git_graph`,
`git_onboarding`, `git_panel`, `git_picker`, `go_to_line`, `highlights_tree_view`, `image`,
`image_viewer`, `keymap_editor`, `keystroke_input`, `language_selector`, `line_ending_selector`,
`lsp_tool`, `menu`, `minibuffer`, `multi_workspace`, `new_process_modal`, `outline_panel`, `pane`,
`picker`, `project_panel`, `project_symbols`, `projects`, `recent_projects`, `search`, `settings`,
`settings_editor`, `shell_environment`, `snippets`, `stash_picker`, `svg`, `syntax_tree_view`,
`text_finder`, `text_input`, `theme`, `theme_selector`, `toast`, `toolchain`, `variable_list`,
`vim`, `workspace`, `worktree_picker`, `zed`. Step 1 records the list the running app actually
registers in the table's header (56 of these: `image` and `text_input` have no registered action);
step 8 declares exactly that list. Every other namespace (the
bongos ones and the mixed ones `bongos`, `debugger`, `dev`, `git`, `markdown`, `outline`,
`project`, `project_search`, `task`, `terminal`, `window`, `workflow`, `supervision`) defaults to
`Ignored`, so a new bongos command needs nothing.

**D3. Who declares the kept repeats.** Every action that the table shows resolving through today's
fallback and that sits in a namespace defaulting to `Ignored` gets an explicit `Repeat` before the
flip (PRD requirement 8). A crate that already declares meanings (the 17 string callers and the
owners in D5) declares its own kept repeats in its typed step. All others, the inherited actions in
mixed namespaces (for example `task::Spawn`, `terminal::*` from `terminal_view`, `git::*` from
`git_ui`, `markdown::*` from `markdown_preview`) and the actions of bongos crates that declare
nothing today (most of them do not depend on `bongos_emacs`), are declared typed in one app-crate
module, `crates/bongos/src/zed/prefix_meanings.rs`, one block per defining crate, under the comment
"kept from the old repeat fallback". The app crate links every crate, so this adds no dependency
edge (feature 140 lays out crate layers; a `bongos_emacs` edge in 25 crates that need nothing else
from it would cut across them). Requirement 3 holds for every meaning that is a choice; the kept
block is a behavior-preserving list the owner can prune later (question 1).

**D4. Typed `Redirect` and `CountFieldSwap`.** `Meaning::Redirect(ActionName)` and
`Meaning::CountFieldSwap(ActionName)`, where `ActionName` is a `Copy` newtype with a private
`&'static str`, built only by `ActionName::of::<A>()` (and, until step 13 deletes it, a
`#[doc(hidden)] ActionName::named(&'static str)`, used by `meanings.rs` and by the tests that build a
meaning from a string, `intercept_tests.rs:103,110,122`; step 13 moves those to `ActionName::of` and
the `NeedsField` target of D15 so the tests keep compiling). It holds only the name and
compares and hashes by it (`PartialEq`, `Eq`, `Hash`, `Debug`), and has `as_str()`; it carries no
type id, so a `named` one equals `ActionName::of::<T>()` for the same action. That keeps the step-2
tests, which run only `bongos_emacs::init` and so see the `meanings.rs` (`named`) rows, comparing
equal (review fix 1). Whoever needs the target's type (the last-command record of D9) takes it
from the action the interceptor builds (`build_action`, `intercept.rs:288`) through
`action.as_any().type_id()`. The interceptor calls `cx.build_action(target.as_str(), None)` for a redirect and
`cx.build_action(target.as_str(), Some(count_input(input, |N|)))` for a negative swap: the same
calls as today, so the target receives the count (or none) exactly as before. The owner of both
actions declares the pair (D5). Tests that matched a literal target
(`bongos_review/actions_tests.rs:291,302`) compare with `ActionName::of::<Target>()` in a guard
instead; tests that compare inside a loop over a string table (`meanings_tests.rs:189,195`,
`bongos_review/actions_tests.rs:316`) write `t.as_str() == target`. Both are assertions of the same
strength.

**D5. Where the central names go.** `meanings.rs` empties into the owners: `bongos_review` (the 35
`review::` `Ignored` names, `ResolveThread` to `UnresolveThread`, the eight hunk/file/thread/note
swaps, `ExpandContext` `CountField`, `task::NewReview` if it is its type; step 3 checks),
`bongos_chat`, `bongos_work`, `bongos_builder`, `bongos_prompts`, `bongos_workflow_ui`
(`bongos_builder` and `bongos_prompts` gain a `bongos_emacs` dependency; `bongos_review`,
`bongos_chat` and `bongos_workflow_ui` move theirs from `[dev-dependencies]` to `[dependencies]`;
all reach `bongos_emacs` through `bongos_work` already, so no new transitive edge; `Cargo.lock`
lists dev-dependencies, so it changes only for the two new ones), `bongos_isearch`, `bongos_query_replace`,
and `bongos_emacs` itself for `emacs::ToggleMetaKey` and `emacs::PopGlobalMark`. A moving step adds
the typed declaration in the owner and leaves the `meanings.rs` row in place (the duplicate has the
same meaning and the same name, so nothing changes and no warning is logged); step 13 deletes
`meanings.rs` once every row has an owner. That keeps steps 3 to 7 off one shared file. New
declarations go in each crate's existing declaration block, or, where it has none, in one new
`declare_prefix_meanings(cx)` function in the crate's actions file called from its `init`; a test
that needs the declarations calls that function.

**D6. The meaning table: data format.** `crates/bongos/src/zed/meaning_table.txt`, read with
`include_str!`. A header of `#` lines (the base hash it was generated at, the regeneration command,
and the `Repeat` namespace list of D2), then one line per registered action, sorted by name:
`<name> <meaning>`, where meaning is `Reads`, `Ignored`, `Repeat`, `Adapter`, `CountField`,
`CountFieldSwap <target>` or `Redirect <target>`. Adapters are not compared by pointer (unstable
across builds); `count_adapters_tests.rs` pins them. The table holds only meanings, never bindings,
so a keymap edit (feature 123 generates the macOS Emacs keymap) never changes it; only adding or
removing an action does. `BONGOS_UPDATE_MEANING_TABLE=1` rewrites it; the failing test prints the
diff and that command. The test compares the rows only: a `#` line is never compared, so the header
changes only when the table is regenerated.

**D7. The meaning table: enumeration.** `meaning_table_tests.rs` in the app crate (the only crate
that links everything and owns the inits):
- builds the app as `init_test` does, then runs `bongos_emacs::init` and the `init` of every crate
  that declares a meaning or owns one by D5 (from step 1 on, including `bongos_review`,
  `bongos_chat`, `bongos_work`, `bongos_builder`, `bongos_prompts`, `bongos_workflow_ui`,
  `bongos_isearch` and `bongos_query_replace`), with test arguments (`FakeFs`, unique temp dirs)
  where an `init` takes them, and with `work.enabled` and `chats.enabled` off so that no init reads
  a real disk or probes an agent CLI (the chat engine's probe runs a real process off the test
  scheduler, which the scheduler reports as nondeterministic). A `declare_prefix_meanings` that
  steps 3 to 7 add is called from that `init`, so those steps never edit this test;
- opens a workspace window and an editor in it, so the declarations made by `observe_new` (the
  Emacs `register`) and by workspace observers run (the late-registered half);
- loads the Emacs profile, the default profile and vim, Linux and macOS, through
  `settings::profile_key_bindings`, and asserts every action a loaded binding names has a row (an
  action only one profile binds is still a registered action and so in the table);
- walks `cx.all_action_names()` (every action linked into the app, whatever registers its handler)
  minus the deprecated aliases (the keys of `cx.deprecated_actions_to_preferred_actions()`) and
  minus the `test_only` namespace, which the app crate's own tests define, and compares the
  declaration with the table row (`meaning(..)` until step 2, then `resolve`). The table lists
  canonical names only: the interceptor
  resolves `action.name()`, which is canonical, so an alias row (`zed_actions::OpenSettings`,
  `branches::OpenRecent`, `settings_profile_selector::Toggle`, `debugger::RerunLastSession`) is
  never consulted and would wrongly flip to `Ignored` in its namespace at the flip, while
  `declare::<A>` cannot declare it. A binding naming an alias is checked under its canonical name
  (review fix 4);
- for every loaded binding whose action resolves to `CountField` or `CountFieldSwap`, asserts that
  the counted build (`count_input` of the binding's input with 2, and with -2 for the swap target)
  builds, so count-field actions bound with arguments in a keymap stay covered.
A crate missing from the init list would show its actions as `Repeat`; step 1 guards that by
comparing the generated table, once, with a dump from the real app (D13).

**D8. One command table (PRD question 2).** `bongos_emacs/src/commands.rs` holds one
`emacs_commands!` invocation. Each entry is `<kind> <Type> => <handler> [, kill]`, with kinds
`count`, `count inserts`, `motion` (count and `select`), `zap` (count and `char`), and `plain` (a
type from `actions!` with `CountArg` defaults) and `builds` (the three prefix commands). The macro
folds `count_action!`, `motion_action!`, `zap_action!` and `no_count!`: it emits the struct with the
same derives, `#[action(namespace = emacs)]`, serde attributes and doc comments, the `CountArg`
impl, and `pub(crate) const COMMANDS: &[Command]`, where `Command { name: fn() -> &'static str,
type_id: fn() -> TypeId, meaning: Meaning, kill: bool, register: fn(&mut Editor,
&WeakEntity<Editor>, &mut App) }` (non-capturing closures over the generic `register::<A>`). `init`
declares every command's meaning once (eagerly, at the place of today's five-name list, which goes)
and the `observe_new` closure loops over `COMMANDS` to register. Declaring eagerly instead of per
editor changes no resolved meaning: the interceptor only runs with an argument pending in an
editor, and the table test checks after an editor exists. Actions in `actions.rs` with no handler
stay there. `actions.rs` re-exports every moved type (`pub use crate::commands::{...}`), so the
paths `bongos_emacs::actions::{ForwardWord, KillWord, ZapToChar, GotoLine, ...}` used by the app
crate keep compiling (review fix 7). Of the five-name list, the four `Symbol*` names are table
commands; `XrefHistoryList` is a workspace action (`xref_history::init`, `xref_history.rs:104-111`),
not in `COMMANDS`, so its `Ignored` moves to a typed `declare::<XrefHistoryList>` in that `init`
instead of being dropped (review fix 8). PRD 13's "a command missing from the table cannot be
bound without the registration test failing" is the app-crate test
`every_bound_emacs_command_is_handled_in_an_editor`: with the Emacs profile (Linux and macOS)
loaded and an editor focused in a workspace window, every binding naming an `emacs::` action whose
context matches the focused editor's context stack (so not the terminal, browse-kill-ring or
isearch view bindings), except the prefix actions the interceptor consumes, is available
(`window.is_action_available`).
An action left out of `COMMANDS` has no editor handler and fails it (review: PRD 13).

**D9. Type-based last-command and kill-command identity (PRD question 5).** `last_command` stores
`Option<CommandId>` with `CommandId { type_id: Option<TypeId>, name: &'static str }`, recorded from
`action.as_any().type_id()` and `action.name()` (the keystroke observer and the per-command record
in `register`), from the binding's action (the interceptor's `key_action`) and from the redirect
target the interceptor built (`build_action`, `intercept.rs:288`, then `as_any().type_id()`;
`ActionName` carries no type, D4). A redirect whose target fails to build records
`CommandId::named(target)`, the target's name with no type, exactly the name recorded today
(`intercept.rs:241`); no reader compares a redirect target, so a typeless record changes nothing.
`record` takes an `Option<CommandId>` (with `CommandId::of::<A>()`, `CommandId::from_action(&dyn
Action)` and `named`): a `Type` route, a key with no action and the observer for a key with no
action record `None`, as today (`intercept.rs:242`, `last_command.rs:16-20`). Every writer listed in
Today (the observer in `last_command.rs`, `browse_kill_ring.rs`, `goto_stack.rs`, `xref_history.rs`,
`global_mark.rs`, `quit.rs`, the record in `register` in `bongos_emacs.rs`, the interceptor and
`kill_ring_sink_tests.rs:139,417`) passes a type; the two test lines change from a literal name to
`Some(CommandId::of::<KillLine>())`, the same record (review fix 6). New readers:
`last_command_is::<A>(window, cx) -> bool` and `last_command_id`. `last_command(window, cx) ->
Option<&'static str>` stays as a view of the name, so `kill_ring_sink_tests.rs:137` and the
assertions of `last_command_tests.rs` are untouched. `is_prefix_action` compares type ids. `KILL_COMMANDS`
becomes `is_kill_command(TypeId)` over the table's `kill` flags (the test at
`kill_ring_sink_tests.rs:477-512` compares the names of the flagged `COMMANDS` instead of the
const, the same set), and `APPEND_NEXT_KILL` a
`last_command_is::<AppendNextKill>`. The comparison is unchanged: gpui maps a name to one type and
an action reports its canonical name, so name equality and type equality hold for the same pairs.
No enum: a new command needs no edit outside its table entry.

**D10. `PreviewSession` driver and `NavPrompt`.** `PreviewSession::driver(session: impl Fn(bool,
&mut App) -> Option<Entity<PreviewSession>> + 'static, map: impl Fn(&Value, &mut App) ->
Option<PreviewTarget> + 'static) -> impl Fn(SessionPreview, &mut Window, &mut App)`: `Highlight(v)`
maps through `map` into `Preview::Highlight` or `NoCandidate`, and `NoCandidate`, `Confirmed`,
`Cancelled` pass through in the order the adapters use today. The driver asks the session provider
with `create = true` for a `Highlight` and `false` otherwise, and does nothing when it returns
`None`, which is quick search's lazy session (`quick/session.rs:55,151-159,183-186`: made at the
first highlight because the workspace cannot be read while it opens the session; a later event
reuses it). Each prompt keeps its own mapping (switcher: `preview_target`; goto file: project paths
only; lines: a row and its range; quick: `preview_target` of the match). Quick search keeps its
`self.end(cx)` on confirm and cancel, called around the driver exactly where it is now.
`NavPrompt::new(workspace, host, prompt, source)` with `.preview(map)`, `.preview_session(provider)`
(an override; by default `.open` creates one `PreviewSession` eagerly, as the switcher, goto file
and lines do, and the provider returns it), `.pane_choices(uses_pane)` (`add_pane_choices_where`,
with `|_| true` the plain one), `.on_confirm(open)` and `.open(window, cx)` clones the workspace
handles the prompts clone, builds the `Session`, wires `on_preview` with the driver, `on_confirm`
and the pane choices in today's order, and opens it. Quick search passes `.preview_session(..)`
over its own `preview`/`preview_session` pair, so `open_query` creates no new session.

**D11. `BufferKind` defaults and `ReportKind`.** `kill_check` defaults to `KillCheck::Clean`, `kill`
to `Task::ready(Ok(()))`, `has_live_process` to `false`, `restore_record` to `None`. `ReportKind`
(in `bongos_buffers_core::live`) implements `BufferKind` from `ReportKind::new(kind_name: &'static
str, name: impl Fn(&App) -> SharedString, mode: ModeName, view: impl Fn(&Entity<Workspace>, &mut
Window, &mut App) -> Option<Box<dyn ItemHandle>>)`, with `.show_rule(rule)` (default: the rule the
help buffer uses today, which step 18 reads) and `.on_kill(f)` for a report whose kill drops its
model entry. Help uses `ReportKind`; runners and the two project-view kinds delete their three
trivial bodies and keep their own `kill`, and use `ReportKind` only if their kind holds nothing but
a name and a view (step 19 decides from the code; either way no body changes). Files, scratch,
item, surface, chat, terminal and the buffer list are not edited (the buffer list's bodies are
trivial but the brief keeps it out).

**D12. Seams, per handler (PRD question 3).**
- Isearch kill source: goes. `seams::kill_text(cx)` returns
  `editor::kill_ring::yank_text_unless_secret(cx)`; `KillSource`, `set_kill_source`, the app's
  `install_isearch_kill_source` and its `main.rs:1093` call go. With an empty ring and a clipboard
  text written by another app, `yank_text` returns the clipboard (`clipboard_candidate`), so the
  clipboard half of `isearch_c_y_appends_the_clipboard_or_the_installed_kill_source` holds; its stub
  half is rewritten (not deleted): it pushes `"xx"` to the kill ring and writes `"xx"` to the
  clipboard, as the `zz` block (`commands_tests.rs:117-119`) does, because the clipboard wins in
  `yank_text_unless_secret` (`editor/src/kill_ring.rs:239-246`) and still holds `"x\ny"` from
  `:101` (review fix 10). `bongos_tests.rs:1661` drops the install line.
- Kill handler: stays, with a comment. Its most-used caller, the switcher's kill
  (`bongos_navigation/switcher_kill.rs:112`), sits below `bongos_buffers` (which depends on
  `bongos_navigation`), and a parameter would have to come from `bongos_buffers` through another
  slot. The callers at or above `bongos_buffers` (`bongos_buffers/kill.rs:74`, `limit.rs:250`,
  `bongos_buffer_list/marks.rs:154,188`) call `bongos_buffers::kill::kill_many` directly, which is
  the function the slot holds.
- Empty-window fallback and side handler: stay, with a comment; their readers are in
  `bongos_buffers_core` itself (`run_empty_window_fallback`, `surface::show_buffer`), below the
  implementer.
- Create handler: stays, with a comment; its one caller is the switcher in `bongos_navigation`. The
  "no registry, dropped" log stays (tests rely on it on purpose, `live.rs:1206-1207`).
- Scratch-save handler and recovery link: stay, with a comment; their implementers
  (`bongos_save_flow`, `bongos_server`) depend on `bongos_buffers`, so the direction cannot be
  inverted without a cycle.
- Query replace starter: stays (the brief).
A slot comment names its implementer, its reader and the dependency that forbids the direct call,
so feature 140 can revisit it.

**D13. Generating the table from today's code.** Step 1 adds the test with an empty table, runs it
with `BONGOS_UPDATE_MEANING_TABLE=1`, and commits the result before any meaning changes. Once, it
also runs the real app (temporary `HOME`, never the real one) with an uncommitted local patch that
writes every registered action's resolved meaning after the first editor opens, and records in the
PR body that the two lists are equal (or adds the missing crate inits until they are). This is the
pattern of 120's census (D10 there). The unattended run of step 1 could not start the real app, so
the comparison with a dump from the app is left to the PR review. The test's own cross-check (every
loaded binding names a row) covers only bound actions, so the comparison is still owed.

**D14. One registration test (extends 120).** The app menus are built only in the app crate, which
has no library, so `bongos_keymap_tests` cannot call them. As 120 did for app-only actions
(`app_actions.txt`), `crates/bongos_keymap_tests/app_menu_actions.txt` lists every action name in
the app menus (Linux and macOS menus, sorted), `every_shipped_binding_names_a_registered_action`
also builds each listed name, and an app-crate test `app_menu_actions_txt_is_current` (in
`crates/bongos/src/zed/menus/`) walks `app_menus` (the walk of `dock_removal_tests.rs:42`) and
asserts the file equals the menus. App-only names the menus use get stand-ins in `link.rs` and
`app_actions.txt` the 120 way. One test thus covers every keymap action and every menu action.

**D15. Which tests go and which move.** Deleted (the compiler and D14 prove them):
`no_source_or_asset_names_a_removed_open_path_name`, `no_dock_action_registers`,
`no_default_keymap_names_a_dock_action`, `no_loaded_profile_binds_a_dock_action`,
`the_app_menus_have_no_dock_entry`; in step 13, `every_declared_name_is_a_registered_action` and
`the_declarations_are_made_when_the_emacs_commands_start` (`meanings_tests.rs`, typo tests of the
removed string tables). The stub half of the isearch C-y test is not deleted: step 20 rewrites it
to set the kill ring and the clipboard (D12). Moved, bodies unchanged:
`a_user_keymap_naming_a_removed_dock_action_binds_nothing` to `keybindings_tests.rs`,
`the_binding_page_is_current_without_the_dock_rows` to `keybinding_page_tests.rs`,
`the_status_bar_has_no_terminal_item` to a `status_bar_tests.rs` in the app crate (it needs
`init_test`), `no_terminal_setting_names_a_working_directory` to `crates/terminal/src/` beside
`terminal_settings.rs` (not `settings_content`, which 79 edits). The alias count in the source grep
becomes a behavior test in `bongos_terminal`: each of the three deprecated names builds
`terminal::Open`. The behavior tests of `meanings_tests.rs` stay with their bodies unchanged: the
file gets test-local `REDIRECTS`, `COUNT_FIELDS`, `COUNT_ONLY` and `IGNORED` constants with the same
names, types and rows as the deleted ones, so `all_names()` and the loops at `:174`, `:187-199`,
`:211` and `:239` compile as they are, and its `editor_with_keymap` calls the owners'
`declare_prefix_meanings` so those rows resolve as before (review fix 9). In
`bongos_review/src/actions_tests.rs` the `REDIRECTS.contains`/`COUNT_FIELDS.contains` lines (tests
of the removed list) go, the `IGNORED`/`COUNT_ONLY` loops iterate a test-local list of the same
`review::` rows, and each test calls the review crate's declaration function after
`bongos_emacs::init`; every `meaning(..)` assertion stays (review fix 2). `intercept_tests.rs:110`'s
broken redirect targets a test action `NeedsField { field: u32 }` (registered, no default, so
`build_action(name, None)` fails) through `ActionName::of::<NeedsField>()`, keeping the
failed-build path (review fix 3).

## PRD deviations

- **PRD 3 (a meaning is declared from the crate that defines the action).** The kept repeats of
  inherited actions in mixed namespaces and of bongos crates that declare nothing today are
  declared in the app crate's `prefix_meanings.rs` (D3), not in each defining crate, to avoid a
  `bongos_emacs` edge in about 25 crates (question 2). Every meaning that is a choice still comes
  from its owner (review fix 11).
- **PRD 4 (the Emacs crate declares no meaning for an action defined in another crate).** Not met
  for the 16 count adapters: `bongos_emacs/src/count_adapters.rs:26-73` declares `Adapter`
  meanings for `editor::` actions (`MoveRight`, `MoveDown`, `SelectPageUp`, `Delete`, `Newline`,
  `Undo` and the rest). Their owner `editor` cannot depend on `bongos_emacs` (a cycle: `bongos_emacs`
  depends on `editor`), and an adapter is Emacs behavior that reads the Emacs argument, so step 5
  only makes those declarations typed (`declare::<editor::actions::MoveRight>`) and they stay in
  `bongos_emacs`. Every other meaning `bongos_emacs` declares is for an `emacs::` action.
- **PRD 18 (the help, runners and project-view buffers use the report helper).** Help uses
  `ReportKind`; runners and the two project-view kinds use it only if their kind holds nothing but a
  name and a view, and otherwise only drop their trivial bodies and keep their own `kill` (D11,
  step 19), because they hold model state a closure-only `ReportKind` does not carry (question 4)
  (review fix 11).

## Risks

1. **A crate missing from the table's init list** reads as `Repeat` and hides a change. D13's
   one-time comparison with the real app catches it; a later step adding a declaring crate adds its
   init to the list in the same PR.
2. **Other features add or remove actions while this ships** (118, 139, any fix). Their branch
   fails the table test until they run the regeneration command; the failure message says so. A
   bongos action added after step 12 resolves to `Ignored`, which is the point; one added between
   steps 1 and 12 shows `Repeat` and step 8 or the owner's step declares it, or step 12's refresh
   adds it to the kept block.
3. **The kept-repeat block is large.** Most bongos crates never declared, so their actions repeat
   today and keep doing so. Step 1 measured it: 1,991 rows, 399 declared, so about 1,590 rows resolve
   by the fallback, most of them in the namespaces that keep `Repeat` (D2). Step 8 splits by crate
   if the block exceeds the caps.
4. **Eager Emacs declarations** (D8) could differ if another crate declares an `emacs::` name after
   `bongos_emacs::init`. The table test fails if so; none does today.
5. **One source for each shared file (`123-one-source-shared-files`) merged on 2026-12-29**, so its
   palette-gate and Emacs keymap edits in the crates of steps 3 to 7 are already on main; step 1's
   refresh reads those files as they are now, and no open feature edits the same blocks.
6. **Direct kill calls in `bongos_buffer_list`** skip the slot; a `bongos_buffer_list` test that
   never ran `bongos_buffers::init` would now kill for real instead of echoing "cannot kill here".
   Step 21 checks its tests' setup; the kill tests must pass unchanged.
7. **Deleting the source grep** drops the guard against re-adding the removed function names
   (`show_or_open` and two others), which the compiler does not see. Accepted by the brief; the
   behavior tests and the registration test still catch any re-added action or binding.
8. **The table test initializes `bongos_work`, `bongos_chat` and `bongos_builder`** with fakes and
   their settings off. A step that makes one of these inits start work with the setting off breaks
   the table test, not the app; the step fixes the test's setup, not the table.

## Questions (each with the default taken)

1. May the kept-repeat block (D3) later be pruned, so workflow commands that repeat today stop
   repeating? Default: not in this feature (PRD: no behavior change); the block is commented so a
   later fix can.
2. Should the kept repeats of bongos crates live in their own crates (adding a `bongos_emacs`
   dependency to about 25 crates)? Default: no, in the app crate's `prefix_meanings.rs` (D3).
3. Should the menu half of the registration test be a direct app-crate test instead of a listed
   file? Default: the listed file, so there is one test (D14), as the brief asks.
4. Should `ReportKind` take a model type parameter so runners and project view use it? Default: no;
   closures and `on_kill` (D11).
5. PRD open questions: 1 typed declaration form, D1; 2 command table form, D8; 3 buffer-core seams,
   D12; 4 namespace defaults list, D2; 5 last-command identity, D9.

## Test notes

- No test reads the wall clock or sleeps: gpui tests drive time with the test executor, and every
  wait is on an event (`run_until_parked`, a condition on the model).
- Temp dirs are unique per test (`tempfile::TempDir`), and fakes (`FakeFs`) stand in for the disk.
- Every new test is deterministic: the table is sorted, menus are sorted, and failure messages list
  every mismatch.
- No existing test is weakened: tests move with their bodies unchanged; the only deletions are the
  tests of removed code (D15).
- The 09 and 58 behavior tests (`repeat_tests.rs`, `intercept_tests.rs`, `meanings_tests.rs`), the
  preview tests and the kill tests pass unchanged at every step, apart from the edits D4 and D15
  name: a literal target compared as `ActionName` (step 2), and in step 13 the test-local constants,
  the owners' declaration calls and the `NeedsField` redirect target that replace what step 13
  deletes; no assertion is dropped except the membership checks of the removed central lists.

## Implementation steps

Every step is one PR, leaves main green (`script/bongos/check`, build, smoke, test), changes no
behavior and no keymap file, and keeps the meaning table unchanged unless it says so.

Steps 1 to 24 are unchanged from the design-ahead text, which the task documents of each step carry
in full; the only edit is in step 1, which is done (see Revisions). Step 1's text:

1. **EDD refresh against main, then the meaning table generated from today's code and its test** (promise, done). Re-read every line number and count in the brief and this EDD on main, record the base hash in the Revisions, and fix any drift. Then add `crates/bongos/src/zed/meaning_table_tests.rs` (D7) with `every_registered_action_resolves_as_the_table_says` and `count_field_bindings_build_with_a_count`, calling the init of every D5 owner so steps 3 to 7 never edit it, generate `meaning_table.txt` (D6, D13) with today's fallback recorded as `Repeat`, canonical names only (deprecated aliases skipped, D7), and list the inherited `Repeat` namespaces (D2) in its header. Production code is untouched. The table is generated data, one line per registered action (likely over 1,500 lines); it is exempt from the line cap, which the hand-written test file stays under (review fix 12). Hand-off: a table every later step must keep. Model: opus

## Revisions

- 2026-12-30: EDD written ahead against `c3788655b8` (design-ahead job).
- 2026-12-30: review fixes 1 to 12 and PRD 13, verified against the code: `ActionName` compares by
  name and the redirect's type comes from the built action (D4, D9); tests of the deleted constants
  and `named` are rewritten in step 13 (D15); the table lists canonical names only (D7); Cargo edges
  (D5, steps 3, 4); every `last_command::record` writer listed (D9), so old step 10 splits into
  step 10 (records) and step 11 (kill commands and readers), and old steps 11 to 23 become 12 to 24;
  moved types re-exported and `XrefHistoryList` kept `Ignored` (D8, step 9); the isearch C-y stub
  half rewritten with a clipboard write (D12, D15, step 20); PRD deviations recorded; the table's
  size reason stated (step 1); PRD 13's test named (D8, step 9).
- 2026-12-30: re-review fixes: the preview driver takes a session provider and `NavPrompt` a
  `.preview_session` override, keeping quick search's lazy session (D10, step 17); PRD 4 deviation
  for the `editor::` count adapters; `named` kept for tests until step 13, loop comparisons by
  `as_str` (D4, steps 2, 13); `record` takes `Option<CommandId>`, a failed redirect records the
  target's name with no type, the keystroke observer listed (D9, step 10); the table test calls
  every D5 owner's init from step 1 (D7); the editor-command test limited to editor contexts (D8);
  file overlaps ordered (20 after 8, 21 after 18) or narrowed (steps 5, 23); risk 5 updated.
- 2026-12-31: step 1 refresh against main `e077490d7`. The rows spot-checked against the code
  (`meanings.rs` constants and `declare_all`, `prefix_arg.rs` `declare`/`meaning`, the `intercept.rs`
  fallback at `:116` and redirect build at `:288`, the `actions.rs` macros, `bongos_emacs::init` at
  `:142`, `register` at `:295`, `APPEND_NEXT_KILL`) all match. Drift fixed: the isearch kill source
  installer is at `zed.rs:241` (was `:237`) and its `main.rs` call at `:1093` (was `:1094`) (D12).
  Added: the table's measured size and the 56 listed namespaces (Today, D2, risk 3); the test sets
  `work.enabled` and `chats.enabled` off and skips the `test_only` namespace (D7, risk 8); the
  header is not compared (D6); the comparison with a dump from the real app could not be run
  unattended (D13).
