# bongos

A fast IDE for Kotlin work with an Emacs-shaped UX, built as a fork of
[Zed](https://github.com/zed-industries/zed), with projects and tasks as a first-class
model, terminal-hosted Claude Code sessions, headless agent workflows, and a
native diagram canvas for reviewing and sketching systems.

Status: early development. The Zed v1.9.0 tree is imported; bongos-specific changes land feature by
feature.

## License

bongos is licensed under GPL-3.0-or-later. The crates that declare `Apache-2.0` in their
`Cargo.toml`, including `gpui`, remain Apache-2.0. See [LICENSE](LICENSE) for the notice and
full GPL text, and [ORIGIN.md](ORIGIN.md) for the Zed fork it is derived from.

## Why

- Fast: Rust and GPU rendering, nothing web.
- Kotlin: works with the open-source kotlin-lsp and with the proprietary IntelliJ language
  server, selected per machine.
- Emacs: every action is a command, any command takes a key, a minibuffer at the bottom,
  kill ring, mark ring, isearch, universal argument, window letters.
- Agents: Claude Code, the one agent runtime, runs in embedded terminals bound to the focused task, with
  sessions saved, archived and forkable. Headless workflows produce PRs, documents and
  tasks, or fail explicitly.
- Diagrams: clickable code-bound diagrams for review, and a freeform canvas for describing
  systems to agents.

## Projects and tasks

The Work view keeps projects and tasks as plain files under `~/.bongos`, so an agent, an editor and
the Work panel all work on the same tree. It is on by default; set `work.enabled` to `false` to
turn it off (bongos then neither reads nor watches `~/.bongos`, and the Work panel and commands
are hidden).

```text
~/.bongos/projects/<slug>/                 project.toml, task.toml, plan.md, prompts.txt, artifacts.toml, tasks/<slug>/...
~/.bongos/oneoffs/<activity>/<date>-<slug>/ task.toml, prompts.txt, artifacts.toml, tasks/<slug>/...
```

A project holds groups and tasks, nested through `tasks/<slug>/` directories; a one-off is a task
that belongs to no project. Every task directory has a `task.toml` (goal, kind, todos, worktree).
Any other file in a task directory is an artifact, described and made visible or human-only in
`artifacts.toml`. A new task starts with a `plan` todo; the task builder (below) lays out the tree.

- **Shared set.** What chat sessions learn about a task (its goal, paths and artifacts) is
  computed fresh from the files on every call, never from a cache, so the agent, the panel and the
  terminal see one set. Human-only artifacts are left out: their path and description are never
  told to a session. Locking is not file protection; if the manifest cannot be read, nothing is
  listed.
- **Reread, then rename.** bongos writes only after rereading each file it replaces and comparing
  it with what it loaded; if another writer changed it, the tree is reloaded and the command runs
  again on the fresh state. An agent that moves or renames task files should do the same: reread
  `task.toml` first, and never write from a stale copy.
- **Keys (Emacs keymap only).** `C-c w w` toggles the panel, `C-c w n` makes a task, `C-c w s`
  starts one, `C-c w a` advances, `C-c w c` completes (`task: complete`; `task: close` is its unbound alias), `C-c w G` opens the graph, and the `C-c w d ...`,
  `C-c w p ...`, `C-c w g ...` and artifact keys cover todos, projects, repositories and artifacts; the rest are in the command
  palette (`assets/keymaps/linux/emacs.json`). In the panel, `tab` expands a row inline and `^`
  goes up one level.

### Worktrees

`C-c w s` (`task: start`) makes a git worktree and a branch for a `pr-ship`, `pr-merge`, `spike` or
`babysit` leaf. Nothing is added to your checkout unless you ask for it.

- **Default location.** `<data dir>/worktrees/<repository>/<slug>`: on Linux
  `~/.local/share/bongos/worktrees/...` (or under `$XDG_DATA_HOME`), on macOS
  `~/Library/Application Support/bongos/worktrees/...`.
- **Choosing a root.** A repository's `worktree_root` in `work.repositories` and
  `work.default_worktree_root` (for repositories that name none) are path templates with two
  tokens: `{repo}`, the repository's name, and `{slug}`, the task's slug. `{slug}` is appended
  when missing, so a worktree never lands on the root itself. A leading `~` is your home directory;
  any other path that is not absolute is relative to the parent of the checkout, so `{repo}.worktrees`
  puts the worktrees of `~/src/api` in `~/src/api.worktrees/<slug>`. Unknown tokens, unbalanced braces and
  `..` are refused with the setting named. A root inside the checkout works too; its top directory
  is added to the repository's `.git/info/exclude`, never to `.gitignore`. A new root applies to
  tasks started from then on.
- **Fallback.** When the parent of the chosen path cannot be made or written, the worktree is made
  in the default location instead, once, and the toast and the task's history say which parent
  was not writable.
- **Limits.** A slug longer than 48 characters is cut at a dash and gets `-` and six hex digits of
  the task's id, so two long names with one prefix still get different folders; the task, its
  directory and its branch keep the full slug. A whole worktree path is limited to 200 characters:
  the slug is shortened further to find one that fits, and when none does the start is refused and
  names the setting to shorten.
- **Old worktrees stay.** Worktrees that older versions made under `<repository>/.bongos-worktrees/`
  are never moved, renamed or deleted, and a task that records a worktree is never given another.
  The `/.bongos-worktrees/` line stays in `info/exclude`.
- **Repositories page.** Settings, Work, Repositories lists each entry of `work.repositories` with
  where its new worktrees go, what is wrong with that (a bad template, a path over 200 characters,
  an unwritable parent, a root inside the checkout) and a notice while tasks still have a worktree
  under `.bongos-worktrees/`. `work: edit worktree root` writes the `worktree_root` of one
  repository.
- **Rebase needed.** A task stacked on a sibling reads "rebase needed" when the sibling's branch
  moves past what the task was cut from and the task's branch does not contain it. bongos watches
  the refs of repositories that have such a task, so the flag appears within a moment of a `git
  commit` in the parent's worktree and clears the same way after a `git rebase`; nothing runs on a
  timer. On a file system that delivers no change notifications (network mounts, most FUSE mounts)
  the refs cannot be watched, so the check runs every 5 minutes instead. Starting bongos with
  `ZED_FILE_WATCHER_MODE=poll` does the same for every repository.

## First run and general settings

The first time bongos starts on a machine with no configuration, it opens a setup tab in the center
pane. It asks three questions, one page at a time:

1. **Keybinding mode.** Emacs (the default), Vim or VS Code.
2. **Prompt style.** A modal dialog, or the minibuffer, the strip at the bottom of the window.
3. **Repositories.** The git repositories your tasks can name. Add a folder with the folder picker, or
   choose "Type a path" and type it.

The last page is a summary of your answers, with the settings file they are saved to. **Finish**
writes the answers, records the repositories and opens the Work panel. **Skip** keeps a page's
preselected answer and goes on, and **Skip setup** applies every preselected answer and ends the
flow. Nothing is written until you finish or skip, and the flow makes no network request.

General settings is a page in the center pane with the same three choices, for changing them later:
run `settings: open general` from the command palette, or choose Settings, then General Settings in
the bongos menu. Each repository row shows whether its folder was found and offers Locate and Remove.
The Settings page's General section has an "Open general settings" link to it too.

To run the first-run setup again, choose Settings, then Run First-Run Setup in the bongos menu (the
command is `setup: run first run setup`).

Setup is on by default. Set `setup.enabled` to `false` in your settings to turn it off: the flow
never shows, and the setup commands and General Settings say that setup is off.

```json
{ "setup": { "enabled": false } }
```

## Settings editor

The settings editor is the one settings screen: a page in the center pane that shows every setting
with its description, its default and a control to change it. There is no second settings window.
Open it with `ctrl-,` (`cmd-,` on macOS), from the bongos menu (Settings, then Settings Editor) or by running
`settings: open editor` from the command palette. The palette also has `settings: save`,
`settings: apply` and `settings: revert`. The editor is on by default; set `settings_editor.enabled`
to `false` to turn it off. The four commands leave the palette, and opening the editor shows a line
that says it is off and how to turn it on.

**Links.** `bongos://settings/<path>` opens the editor at one setting, for example
`bongos://settings/emacs.macos_meta_key`. A path that names no setting shows "No setting named" and
the path.

**Language Models.** This section lists the language model providers. Sign-in and keys here take
effect at once and are not staged. An API key, for an OpenAI-compatible provider or any other, is kept
in the system credentials store, never in your settings file. The edit prediction providers have
their key rows in the editor too, with the same storage. A provider's Configure sub page closes with `C-g`, and every key field and
Reset button on it is reachable with Tab.

**Save versus Apply.** Changes are staged in the editor until you save them. Save writes your
settings file and nothing else; the header then says "Saved, not yet applied". Apply writes the file
too and also makes the running app use the new values. A setting marked as needing a restart says so
on its row.

**Reset.** The reset button on a row removes the key from your settings file, so the setting goes
back to its default. Comments in the file stay where they are.

**Paths.** A setting that holds a file or a folder has a path picker. Browse opens the system file
dialog; it is absent when the system has no file dialog portal, and you type the path instead.

**Outside edits.** If the settings file changes on disk while you have staged changes, the editor
shows a notice instead of overwriting the file silently.

**Problems.** A value in the file that does not fit its setting (a wrong type, a number out of range,
an unknown key) is listed as a problem, and its row shows the raw value.

**Adding a setting.** The coverage tests in `bongos_settings_model` fail until every new setting has:

- a description (the doc comment of the field);
- a control: a setting that holds a path or a command names its `x-kind` (`file`, `folder`, `command`,
  `template` or `name`), or the row is unsupported;
- a default in `assets/settings/default.json`, and a `Default:` line in the description that agrees
  with it;
- `x-hidden` only with a non-empty reason, and the setting added to the pinned list in
  `coverage_tests.rs`.

A schema entry is all a setting needs: the settings page builds its row from it, with no page code to write.

## Importing settings

To move your setup to another machine or restore it, import it from a folder or a single file. Run
`bongos: import bongos settings` from M-x (the command palette), or choose Import bongos Settings in
the bongos menu. No key is bound to it. Pick a folder or a file in the path prompt.

What it imports, from the folder you pick:

- `settings.json`
- `keymap.json`
- every theme file in the folder's `themes/` folder

Each file is checked before anything is written, with the same loaders the app uses (an unknown
setting, an unknown action in the keymap or a missing comma is refused). If any file fails, nothing
is imported and the message names the file and the problem. Otherwise bongos lists the files it will
replace and add and asks you to confirm.

What it skips: every other file in the folder, so `credentials.json` and anything else that holds
secrets is never read or copied.

Backups: each file the import replaces is first copied beside it as `<name>.<date>-<time>.bak`, for
example `settings.json.20261214-103005.bak`, and the message after the import names the folder. An
import that adds a file makes no backup of it. Settings, keymap and themes take effect without a
restart. Only one import runs at a time.

If the path prompt in your build is the system chooser, it picks only folders. To import from a file
path, set `use_system_path_prompts` to `false` and type the path in bongos's own prompt.

## Shell environment

A program started from a desktop launcher gets a short environment, often without the folders your
shell puts on `PATH`. bongos reads the environment of your login shell instead, so the tools you
installed (`claude`, `node`, compilers, version managers) are found the way they are in a
terminal. At startup it runs your login shell (the `SHELL` variable, else the shell of your passwd
entry) once, in your home folder, and merges what it prints with the environment bongos was started
with. `PATH` is the part that matters most: the shell's folders come first, and the folders bongos
started with follow. Chat health, project environments, terminals and language servers all use the
merged environment. Chat health waits for the first read, so it does not report a CLI as missing
before the shell has answered.

Two settings change this (they are in the General section of the settings editor):

- `shell_environment.inherit` (default `true`) turns the login shell on or off. Off keeps exactly the
  environment bongos was started with, and no shell is run.
- `shell_environment.extra_paths` (default empty) lists folders put on `PATH` ahead of the shell's,
  in the order given. A folder that does not exist is skipped, and `~` stands for your home folder.

```json
{ "shell_environment": { "inherit": true, "extra_paths": ["~/.local/bin", "~/tools/bin"] } }
```

Changing either one takes effect on Apply (`settings: apply`, or the editor's Apply button): the shell
is read again and new terminals and project environments use the result. Saving alone changes
nothing until Apply or the next start.

If the shell cannot be read (it is missing, exits without printing an environment, or takes longer
than 30 seconds), bongos shows a notice once, says what went wrong, and keeps using the environment it
was started with. Chat health then says a CLI that is not on that `PATH` was not found, and names the
setting.

The command `shell environment: show` opens a read-only buffer with the shell in use, the inherit
setting, the status (waiting, ready, off or failed), the extra folders (one that is missing is marked)
and every folder of `PATH`, one per line. It has no key binding in any keymap.

## Terminal

A terminal is a buffer in the center, like a file. `terminal: open` starts a shell in the primary
repository of the focused task's project (else the first project folder of the window); the others
choose the folder:

| Command | Keys (Emacs) | Starts the shell in |
| --- | --- | --- |
| `terminal: open` | `C-c t t` | the project's primary repository |
| `terminal: open in worktree` | `C-c t w` | the focused task's worktree |
| `terminal: open in directory` | `C-c t d` | a folder read in the minibuffer |
| `terminal: open at home` | `C-c t ~` | the home directory (the buffer belongs to no project) |

With shell integration on, bongos keeps the commands a terminal ran and their output in memory, and
three sets of commands read them. Each works on the focused terminal, else the terminal focused most
recently (even if its pane is closed), else the first terminal of the active pane:

- `terminal: output to kill ring stdout`, `... stderr`, `... both` (`C-c t o`, `C-c t e`, `C-c t b`)
  push the last command's output onto the kill ring; yank it with `C-y`.
- `terminal: output to scratch stdout`, `... stderr`, `... both` (`C-c t O`, `C-c t E`, `C-c t B`)
  put it in a new scratch buffer.
- `terminal: history` (`C-c t h`) lists the commands, newest first. Pick one or more (`M-m` marks),
  then a stream, then a destination: a new scratch buffer, an open scratch buffer or the kill ring.
- `terminal: clear captured output` (`C-c t k`) forgets every captured command of the terminal.

Under Vim the same keys are `space t t` and so on; under VS Code they are `ctrl-k b t t` (`cmd-k b`
on macOS); see `docs/keybindings.md`. The terminal's own keys are unchanged: `C-c` inside a terminal
goes to the shell, and no key of the terminal context is bound to these commands. A prefix argument
on an open command asks for the position in the minibuffer, once.

Settings (`terminal` in `settings.json`):

| Setting | Default | Meaning |
| --- | --- | --- |
| `shell_integration` | `true` | Start bash, zsh and fish with a script that marks each prompt, command and result. Off starts shells untouched, and the output commands then find nothing. A change applies to terminals opened afterwards. |
| `default_position` | `"right_side_column"` | Where a new terminal opens: `bottom`, `right_side_column`, `left_side_column`, `right_side_full`, `left_side_full` or `full_screen`. |
| `home_directory` | `null` | The folder `terminal: open at home` starts in; unset uses the main shell's `HOME`, then the process `HOME`. It is only the start folder: the shell's own `$HOME` is not set. |

Supported shells are bash, zsh and fish. The stream commands differ by shell:

- bash 4.1 or newer keeps standard error apart, so `stdout` and `stderr` give each stream alone.
- zsh stays on the fallback: both streams arrive as one, so `stdout` and `stderr` are not offered and
  only `both` works (the history asks for `both` when any picked command is not separable).
- fish and bash before 4.1 are on the same fallback as zsh.

Limits are fixed, not settings: 10 MiB kept per command (the first 5 MiB and the last 5 MiB, with a
line `... output cut here, N lines omitted ...` between), 100 MiB across a terminal and 200 commands
(the oldest go first). A full-screen program (an editor, `less`) is not captured as text. Carriage
returns and backspaces are applied and escape sequences dropped, so a progress bar gives its last state.

Privacy: captured output lives in memory only. It is never written to disk, and it is never logged, the kill ring
entry is never saved with the session, and the scratch buffer is discardable, so no session stores
the text. A crash loses it. Each terminal's marks need a secret that is kept out of the
environment of the programs the shell runs, so an ordinary program cannot forge a command. In rare
cases a child process of the shell could still get the secret (the children of fish's
`config.fish`, or a program that reads `/proc/<pid>/environ`). Set `shell_integration` to
`false` to capture nothing.

## Project repositories

A project is a folder with four parts: `repository` (a git repository holding the definitions of
its tasks, which only a landing changes), `working-copies` (where changes are made before they
land), `state` (what stays on this machine: status, todos done, runs, history) and `files`.
Every change to the definitions, from a command or a working copy, goes through checks and lands
as one commit on `main` with trailers saying who made it; state changes never make a commit.

- **Keys (Emacs keymap).** `C-c w p n` makes a project in `<data dir>/projects/<name>`. `C-c w g e`
  makes a working copy and opens it, `C-c w g l` lands it, `C-c w g c` only checks it, `C-c w g
  v` shows the changes and `C-c w g h` the history. `C-c w G` shows the tasks of a group as a graph.
- **Setting.** `project_repository.enabled` turns this on (it is on by default); while it is off,
  projects keep the old format. The same page of the settings window has the folder, the limits
  and the backup intervals.
- **Backup and restore.** The state is snapshotted to a branch (`bongos/state`) of the repository
  and pushed to the project's backup remote when it has one. `C-c w g b` takes and pushes a
  snapshot now, `C-c w g s` shows the backup. On a new machine, `C-c w g a` (`project: add
  existing`) adds a project from a folder or a remote address and `C-c w g R` (`project: restore`)
  rebuilds its state from the newest snapshot; the state it replaces is kept in `state/replaced/`.
- **Old projects.** `C-c w g C` (`project: convert`) copies an old-format project into a project
  repository after showing what it will make. The old folder is only read.

### Approval integrity

Landing a change into a project's `main` needs an approval: a person's, signed by a key the
approver enrolled, or a rule's (automatic) approval, which lands with no person's signature.
Landing verifies each signature present, and `project: verify approvals` (`C-c w g V`, Emacs keymap) checks
every landing on `main` again. Enforcement is always on; there is no setting for it.

- **Approvals.** An approval is a statement about one change, signed with the approver's Ed25519
  key. Only a person at a window can approve; no headless or agent path can sign one. Approvers
  are the people whose keys are in the project's trusted approvers list.
- **Keys.** The key is made the first time it is needed and kept in the system keyring. Debug
  builds use a test key store (a directory named by `BONGOS_APPROVAL_TEST_KEY_DIR`) instead.
  `project: enroll approval key` trusts this machine's key. The first enrolled key is the root of
  the trusted approvers, and every later key is signed by one already trusted, so a hand-edited
  approvers file trusts nothing. The root is pinned on each machine. If the root changes, no key
  is trusted until `project: re-enroll approval root` accepts it. `project: retire approval key`
  retires a key; keys are never removed.
- **Pairing.** A machine with no key store shows a request line and a code. On a machine that has
  your key, `project: confirm pairing` signs it and shows a
  response to paste back (`project: show approval key` only prints this machine's key). An approval made this way counts as weaker verification.
- **Grants.** `project: grant approval` signs an advance approval of named open changes or of a
  class of changes, with an expiry (24 hours by default), and `project: revoke approval grant`
  picks a live grant from a list and revokes it. Grants are signed at a window like any
  approval, so no agent can create one.
- **Verify buffer.** `project: verify approvals` shows a read-only buffer with one row per
  landing and keeps the last result, which the landing view warns about after a failing run.
  `project: dump approvals` writes the evidence out. A failing row says why:
  - `evidence differs from the commit's record`: the approval stored for the landing is not the
    one the commit recorded.
  - `commit on main with no landing record or approval`: a commit reached `main` some other way.
  - `no verifiable approval (landed before approval integrity)`: an older landing; it is
    reported, not failed as forged.
- **Weaker verification.** A row is labeled weaker when the approval came through pairing or a
  debug build's test key store, or when the approving process could not keep the key from
  agents: `weaker (unconfined agents can reach the key)`.
- **Platform promise.** On Linux with Bubblewrap, confined jobs cannot write the run-state
  database, the master repository or the approval keys, and cannot reach the engine host or the
  keyring. On macOS confinement is best effort, and where jobs are not confined a job could read
  the approval key. Agent steps are confined only when `confinement.agent_steps` is on, and an
  agent in a chat is never confined, so today every approval row carries the weaker label
  `weaker (unconfined agents can reach the key)`. The Confinement section of the Work page in
  the settings window states which case applies on this machine.

## Checking a project's definitions

`bongos-headless project check [<checkout>] [--json] [--machine]` checks the `definitions/` folder
of a checkout on disk (the current folder when none is given) and prints every problem in one
run. It reads the checkout and writes nothing to it; it runs no program node, check, hook or git
command, and opens no network connection, so it needs no token and works offline. It makes an
empty home and data folder of its own in `TMPDIR`, reads nothing of the person's settings or
state, and removes the folder when it ends. The settings values are the shipped ones.
`--user-data-dir` is not supported for this command.

- **Groups.** Problems are listed in three groups. `definitions` holds what is wrong with the
  files themselves (an unknown file or folder under `definitions/`, a task, lane table, workflow,
  document or profile that does not parse or validate). `machine` holds what depends on this
  machine (an MCP server that is not installed, or a workflow name that no profile layer holds).
  `hosted-offline` holds the rules of the hosted set-up that can be checked without GitHub.
- **Output.** The text report lists each problem as `file:line: rule: message` under its group,
  then what was not checked, the machine checks that ran and did not run, and a last line:
  `definitions are clean` or `N problems (definitions A, machine B, hosted offline C)`.
- **JSON.** `--json` prints one document instead, with the keys `schema` (`"definitions-check 1"`),
  `checkout`, `clean`, `problems` (a list of `file`, `line` (a number or null), `rule`, `message`
  and `group`), `counts` (`definitions`, `machine`, `hosted_offline`), `machine_checks` (`ran` and
  `not_run`, each a list of check names) and `not_checked`. The problems are in the order of the
  text, and two runs on the same checkout print the same bytes.
- **Exit codes.** 0: no problem. 1: at least one problem. 2: the checkout cannot be checked (it is
  not an existing folder, its files cannot be read, `TMPDIR` is not writable) or the command line
  is wrong.
- **Not checked.** The report always says what it does not look at: token reach, secrets,
  repository settings, workflow files on the host, the project repository remote,
  change-relative landing checks, usage-dependent start rules and files outside `definitions/`.
- **`--machine`.** Also reads some facts of this machine, read-only, from its real folders: the
  workflow names of the profile layer, the protected locations
  and the MCP server names in the agent CLIs' configuration files (never their credentials).
  The checks that need settings (`mcp-exclude`, `spread-limit`, `open-projects` and the active
  profile) stay under "not run", because no settings are read. Without `--machine` every machine
  check is listed as not run.
- **In the editor.** `project: check definitions` runs the same check over the open project's
  repository and shows the report in a problems view; `project profile: validate` shows the
  same report for the focused working copy or master.
- **Refusing to open.** `project_check.refuse_at_start` is on by default. While it is on, a
  project whose definitions have a problem in the `definitions` group does not open; the message
  lists the first problems and names this command. A problem that depends on this machine, and
  one of the hosted offline rules, never refuses. Turn the setting off to open every project as
  always.
- **Settings drift.** The command and the open check use the shipped settings, so they agree with
  each other. Running a workflow for the first time and the landing checks use the person's
  settings, so someone who has turned `github_lanes.fan_out_checks` off may see a problem here that
  first use accepts. The check is the stricter side.

## Project view

A project has a buffer of its own, in `project-view-mode`, with a heading of three views over the
project: the graph of its tasks, its notes (one group per task, and a line saying new notes wait when
a change to the task is still landing) and its repositories (a row for each, with its path, branch and
worktrees, and the problem when the path is missing or is not a git repository). A project with no
tasks says "<name> has no tasks yet"; one with no repository says so; an id is never shown. The
projects list (`*Projects*`, in `projects-list-mode`) shows one row per project with its task rollup.
`project: open` picks a project among the open ones and shows its view, and `project: code` opens one
of the project's repositories in a workspace of its own (a repository with a problem only says why).

- **Keys.** `C-c w p a` shows the projects list, `C-c w p o` opens a project, `C-c w p e` opens its
  code, `C-c w p h` shows its view, `C-c w P` focuses a project and `C-c w p n` makes a new one. In
  the project view `1`, `2` and `3` show the graph, the notes and the repositories, `TAB` and `S-TAB`
  step through the views, `RET` switches to the task under the cursor, `n` asks for a new note, `a`
  adds a repository and `d` removes the one under the cursor. In the list `RET` opens the project,
  `n` makes a new one, `A` archives and `U` unarchives, `a` shows or hides the archived projects and
  `/` filters by name.
- **First run.** First-run setup still ends by focusing the Work panel; it does not open the projects
  list.

### Removing a project

Archiving and removing differ. `project: archive` keeps everything and only hides the project;
`project: unarchive` brings it back. `project: remove` forgets the project on this machine and deletes
its parts. It first shows what it deletes (the state folder, the working copies, the project's
approval and inbox records), what it keeps and what a discard would lose, and asks before it acts. It
has no key binding. By default it keeps the project's repository and its files folder. The same
remove runs without a window as `bongos-headless project remove <project id or folder>`:

- `--delete-repository` also deletes the repository, and `--delete-files` also deletes the files
  folder. With both, the project's folder is removed too, but only when nothing is left in it;
  otherwise it is kept.
- `--discard` goes ahead over working copies that are not landed, branches with commits not pushed
  (only checked with `--delete-repository`) and unsaved buffers, losing that work; the remove lists
  what is lost.
- `--yes` skips the `Remove? [y/N]` question; without a terminal and without `--yes` the command
  changes nothing.

A remove is refused, and nothing changes, while work is running in the project, while a bongos window
or an engine host holds the project open, when a path to delete is not safe to delete, or when a check
could not tell (for example a failed git command). Unlanded working copies, unpushed branches and
unsaved buffers also refuse unless `--discard` is given. A project that is already partly gone (a
working copy folder deleted by hand, say) is removed all the same: the missing parts are listed as
already missing, and when the repository is kept, its stale `git worktree` entries are pruned.

Exit codes: 0 removed, 1 refused or cancelled (also an unknown project, an unreadable record or
missing git), 2 usage, 3 a partial failure (the registration is
kept until everything else is deleted; run the remove again to finish).

Removing a project never touches its repository on GitHub: only folders on this machine are deleted,
and a project that has a GitHub remote can be added again from it.

## Chat sessions

Chats run Claude Code, the one agent runtime, in terminals bound to a task. They are on by default and need the
Work view; set `chats.enabled` to `false` to turn them off (no record is read, no session type is
seeded, and the `chat:` commands are hidden). `chats.agents.claude.command` names the program to
run, and `extra_args` adds arguments to every launch. A chat recorded with the retired `codex` agent
stays in the Chats list (labeled `retired agent: codex`) with its transcript readable, but opening,
resuming, sending to or forking it says Codex is no longer supported; start a new chat to continue.
A stray `chats.agents.codex` key in your settings is ignored.

```text
<task dir>/chats/<id>.toml                a chat on that task (name, agent, type, layout, session id, parent)
<project dir>/chats/<id>.toml             a project chat: one on the project's top task
~/.bongos/chat-types/<type>/              session types: type.toml, context.md, optional claude.toml
~/.bongos/chat-types/skills/<name>/       skills a type lists (then ~/.claude/skills/<name>/)
```

- **Session types.** `implement`, `review`, `plan`, `thinking` and `free` are seeded on first run
  and never overwritten: edit them, add your own directory, or run `chat: edit session type`. A
  type sets the layout (`dual` shows the terminal with the task's `prompts.txt` beside it,
  `chat-only` the terminal alone), the skills, and which of the task file, notes directory,
  worktree, PR links and artifact list the session is told about. An implement chat runs in the
  task's worktree (start the task first); a chat on a group, document or project runs in the task
  directory, or in the project's repository. Put skills in `~/.bongos/chat-types/skills/<name>/SKILL.md`
  and list the name in a type's `skills`; a skill that cannot be found is labeled on the chat's
  row as `missing skill`. A type is read at every start, so an edit applies to the next chat.
- **What the session is told.** Each start writes its own launch files under the data directory
  (`chats/<id>/`, readable by you only): `context.md` with the goal, paths and the shared
  artifact list, which Claude prints through a `SessionStart` hook (or gets appended to its system
  prompt when its CLI has no hooks). The list is computed from the task's files at the start. The
  Chats list says when it has changed since a running chat began; the next resume gets the new one.
- **Human-only is a guarantee.** An artifact marked human-only (`C-c w h`) is never told to a
  session: its path, name and description appear in no generated file, no command line argument and
  no environment variable. Hide one and resume the chat, and the regenerated list no longer has it.
  This is not file protection: a CLI can still read any file it can reach, and a manifest that
  cannot be parsed lists nothing.
- **Chat state.** Each chat shows `running`, `waiting` or `idle`. A Claude chat's state is exact:
  Claude's own hooks (session start, prompt submitted, turn done, notification, tool done) run
  `bongos --chat-report`, which tells bongos the event and nothing else, never the prompt, message,
  tool data, transcript path or directory. Without reports, a chat's state is estimated from the
  bell, terminal output and an idle timer. An estimated state carries a muted "estimated" tag in the
  chat's header and its list row, whose tooltip says why: reports are off (`chats.channels`), the
  report socket is unavailable, the Claude version is older than the first with hooks bongos knows,
  no report has come yet, a turn ended without a report (interrupted or denied), the agent does not
  report its state yet, the CLI exited when given the hooks (it is then started once more without
  them), or the bongos path cannot be quoted. `chats.channels` (default `true`) turns reports on for
  new launches; turning it off stops them at once and running chats go back to estimates.
  `chats.idle_after_secs` and `chats.submit_delay_ms` apply only to the fallback: a chat without
  reports, or a turn that ended without one. Reports arrive on one socket per bongos process,
  `$XDG_RUNTIME_DIR/bongos/chat-<pid>.sock`, else `<temp dir>/bongos-<uid>/chat-<pid>.sock`: the
  directory is yours alone (mode `0700`, refused if it is a symlink or open to others), the socket
  is mode `0600`, a connection from another user is dropped, and a report must name a running chat
  and carry that launch's token, which lives only in bongos's memory and the chat's environment.
  This keeps out other users and accidental cross-talk (a stale process, a copied environment, a
  nested CLI). It does not stop a hostile program running as you, which could read a chat's
  environment from `/proc`; such a program can already do anything you can.
- **Fallbacks are labeled.** bongos checks each Claude version against a table of the versions it
  has verified (flags, the login probe and hooks), instead of parsing `--help`: a newer version is
  assumed to keep everything, and an older or unreadable one gets the fallbacks. When a feature is missing, the chat still starts and its row in the Chats list
  says what changed (`labels:`), for example "session id read from the CLI's files", "name not
  passed to the CLI", "context appended to the system prompt (no hooks)", or "started a new session
  (no session to resume)". A fork when the CLI has no fork command is a fresh session that starts
  from a note naming the chat it continues, and is labeled `handoff`; nothing passes one off as a
  native fork.
- **Keys (Emacs keymap only).** `C-c c n` starts a chat on the focused task, `C-c c o` opens one
  (resuming it when closed), `C-c c ]` and `C-c c [` cycle, `C-c c k` closes, `C-c c a` archives and
  `C-c c u` restores, `C-c c l` lists the archive, `C-c c r` renames, `C-c c f` forks into another
  task and `C-c c F` forks in place, `C-c c p` shows or hides the prompts pane, `C-c c t` and
  `C-c c e` focus the terminal and the prompts pane, `C-c c v` shows what the chat was given, and
  `C-c c P` toggles the panel. The rest, such as `chat: send region` (sends the selection, or the
  whole prompts buffer, as one paste and one Enter), are in the command palette. In a chat terminal
  `C-c` starts a prefix, so `C-c C-c` sends the interrupt to the CLI at once, and a lone `C-c` reaches
  it after the one-second prefix timeout.
- **Closing and quitting.** Closing keeps the record; a chat that was never prompted is deleted
  only when bongos is sure nothing was said in it. Quitting asks while chats are running, naming
  them, then ends them; each resumes from the Chats panel with the CLI's own resume
  (`claude --resume <id>`) in its recorded directory. Archiving moves a record to
  the archive and keeps it. Only `chat: delete` removes a record, and the CLIs' own transcripts are
  never touched.
- **Zed's agent.** Zed's own agent is removed: its panel, buttons, sidebar, inline assist and the UI
  for its MCP context servers. Chats are the way to work with an agent. What stays: the Chats panel,
  the LLM provider settings, edit prediction, commit message generation and review. Five `agent`
  settings keys remain: `enabled`, `default_model`, `commit_message_model`,
  `commit_message_instructions` and `model_parameters`. Other keys in an old `agent` block, and
  `agent_servers`, `context_servers` and the old keymap rows for the agent, are ignored without an
  error (a keymap row for a removed action is listed in the keymap notice). Context servers that
  extensions declare are ignored. The agent font size settings (`agent_ui_font_size`,
  `agent_buffer_font_size`) are gone; review descriptions use the editor font.

## IDE MCP server

bongos runs an MCP server that lets agent sessions call back into the IDE: eleven tools to read the
session's context, list and create tasks, move a task's stage, add and read notes, list chats,
read and annotate diagrams, propose tasks (`propose_tasks`), and (workflow steps only) report a
step's outcome. It is on by default;
set `mcp.enabled` to `false` to turn it off (no socket is opened, and agent sessions get no IDE
tools).

- **Local only.** Each bongos process listens on one Unix socket and never on TCP:
  `$XDG_RUNTIME_DIR/bongos/mcp-<pid>.sock`, else `<data dir>/run/mcp-<pid>.sock` (always the
  latter with `--user-data-dir`). The directory is mode `0700` (refused if it is a symlink or open
  to others), the socket is mode `0600`, a connection from another user is dropped, and every
  connection must present a session token. Two instances never share a socket, a log or a token.
- **Sessions get it for free.** A chat is launched with `--mcp-config` naming a `bongos-mcp.json`
  in its launch directory, and a workflow agent node gets the same, each with its own token, so
  writes are attributed to that chat or step.
- **Attaching another client.** `mcp: show setup` prints the command, for example
  `claude mcp add bongos -- <path to bongos> --mcp-bridge`. The bridge relays MCP over stdio to the
  socket: it takes the single running instance's socket and the manual token from
  `<data dir>/mcp/manual-token` (mode `0600`, made by the first `mcp: show setup`), or
  `BONGOS_MCP_SOCKET` and `BONGOS_MCP_TOKEN` when set; with several instances running, set those
  or add `--user-data-dir <dir>` before `--mcp-bridge`. A wrong token is refused and logged. A task
  such a client creates in a project repository is a proposed change until you approve it with
  `project: approve`.
- **Call log and toggles.** Every call, refusal and refused connection is logged, in memory and in
  `<data dir>/mcp/log.jsonl` (mode `0600`, the last 1000 entries). `C-c m l` (`mcp: show log`)
  opens it, as does the `MCP <clients>` item in the status bar. `C-c m t` (`mcp: show tools`)
  lists each tool, read or write, and what it does. In the command palette only,
  `mcp: toggle write tools` refuses or allows the write tools until the next start, and
  `mcp: restart server` restarts the server, keeping the socket path so bridges reconnect. The
  `C-c m` keys are in the Emacs keymap; other profiles have their own (see `docs/keybindings.md`).

## Agent attach

An agent can drive a running bongos: look at its windows and use its tools. Register the bridge
with the agent once:

    claude mcp add bongos-app -- bongos --attach-bridge

Start bongos with `bongos --agent-attach`, or with `BONGOS_AGENT_ATTACH=1` set (only the value `1`
counts). A second instance needs its own `--user-data-dir`.

- **Everything on screen reaches the agent.** That includes secrets, and through the agent the
  model provider.
- **What the agent cannot do.** The agent's keys, commands and clicks never count as a person's:
  through them it cannot approve a change, approve a workflow gate or allow a run without a
  sandbox (each is refused with "... needs a person at a bongos window"), and a forbidden command
  is refused by name. A person's own key or click ends that, until the agent sends input again.
  Terminals and tasks started after attach do not inherit the variable.
- **Approving in an attachable app.** An app started attachable keeps no approval key and signs
  nothing, so a person's approval of a signed change there also needs a signature from elsewhere;
  approve such changes in a bongos started without `--agent-attach`.
- **No per-call approval.** Once attached, the agent's calls need no approval; `C-c m a l`
  (`attach: show log`) lists every call it made, and `C-c m a s` (`attach: show setup`) prints the
  setup line.
- **Stopping.** `C-c m a d` (`attach: detach agents`) stops the server for good until bongos is
  restarted.

## Prompt editor

`prompts.txt`, the file beside a task or project that its chat reads prompts from, gets an editing
mode: each prompt is a block, and the mode sends a block to the chat. It is on by default;
`prompts.enabled` set to `false` turns it off (no rules or mode line, and the commands are hidden).
The file stays plain text: the mode never writes anything you did not type or send, and it saves
exactly what is in the buffer (no trailing-whitespace trim, no final newline added, no formatting).

```text
=== prompt 2026-11-05 13:40 ===
Add proration to the invoice lines.

- cover credits
- cover refunds
=== prompt 2026-11-05 13:52 | sent 2026-11-05 14:02 ===
Finish with unit tests.
```

- **Markers.** A block starts at a marker line, `=== prompt <created> ===`, and runs to the next
  marker. The stamps are `YYYY-MM-DD HH:MM`; once the block is sent the marker reads
  `=== prompt <created> | sent <sent> ===`, and a later send updates the sent stamp. Text before the
  first marker is a block without one, and a send inserts the marker above it. Only a line that is
  exactly a marker counts; anything else is prompt text. `prompts.marker_open` and `prompts.marker_close` change the marker text (the default syntax is always recognized too). The editor draws each marker as a rule
  with its stamps, dims the bodies of sent blocks and brightens the current one; the mode line
  shows `prompt 3/7 · pending · auto-submit on` (or `sent 14:02`).
- **Keys (Emacs keymap only, in the prompts editor).** `C-c C-c` sends the prompt at point (it asks
  first when the block was sent before), `C-c C-r` sends the selection exactly and marks nothing (with no selection it is `C-c C-c`),
  `C-c C-n` starts a new prompt, `C-c C-p` and `C-c C-f` go to the previous and next prompt,
  `C-c C-j` to the next one not sent yet, `C-c C-w` copies the prompt (or the selection) and
  `C-c C-a` turns auto-submit on or off for the chat. `C-c C-u` and `C-c C-d` choose the file
  and go back to the default. `C-c c e` focuses the prompts pane of the shown chat. In the
  command palette, `prompts: send without marking` sends the block and leaves its marker alone,
  `prompts: open` and `prompts: mode` open the prompts and turn the mode on for the current file.
  In a chat terminal these keys are not bound: `C-c C-c` and the rest reach the CLI as typed.
- **A send is one paste.** The text of the block (without blank lines at its edges, and without the
  marker) reaches the CLI as one bracketed paste, then Enter when auto-submit is on. After it
  arrives the marker is stamped sent and point moves to the next block, or to a new one after the
  last. Nothing is marked when the text could not be delivered.
- **Auto-submit.** `prompts.auto_submit` (default `true`) says whether a send presses Enter. `C-c C-a`
  writes an override into the chat's own record (`auto_submit = false` or `true`), so one chat can
  paste without submitting while the others follow the setting; toggling back to the setting
  removes the override. The mode line shows the value in effect.
- **Use file.** A chat reads the `prompts.txt` of its task or project. `C-c C-u` picks another one,
  among the project's and its tasks' or by a path you type, and records it as `prompts_file` in
  the chat's record; the pane follows it, and it survives a restart. A file that is not there is
  created empty. `C-c C-d` removes the field, back to the default. Both refuse while the buffer has
  unsaved changes ("Save the prompts file first"), so no text is dropped.
- **Save on send.** `prompts.save_on_send` (default `true`) saves the file right after a send has
  stamped it, unless it changed on disk meanwhile; then a toast says so and the buffer is left as
  it is. Typing is never saved on its own: use `C-x C-s`.
- **Not there yet.** Spell check.

## Task builder

A new task starts with one todo, `plan`. A plan chat looks at the task and writes a proposal, a plain
text file that lays out the tasks below it; you read it one level at a time, edit it, preview it and
apply it. It is on by default; `task_builder.enabled` set to `false` turns it off (new tasks get their
kind's todos as before, nothing is added to a chat's context, nothing applies on its own, and the
commands are hidden). Proposals are plain files, so they can still be written and edited. The
agent in a chat or workflow step proposes through the `propose_tasks` tool, which takes the task
tree as JSON and saves it as the next proposal; a cycle or other error comes back as the tool's
error, naming the tasks, and nothing is saved. A chat can still write a proposal as a text file; see
`task_builder.chat_text_proposals` below.

```text
<task dir>/proposals/<n>.proposal.txt     proposal n for that task (the root), numbered from 1, never overwritten
~/.bongos/task-builder/format.txt         the format, written by bongos for editing a proposal by hand
```

```text
proposal 1
for 0196f1c2-7c1e-7a8b-9d55-2f6c0e1a4b33
by chat 0196f2aa-1d3e-7f00-8c11-0a9b8c7d6e5f
why one PR per layer

task billing: implement proration for billing | id 0196f1c2-7c1e-7a8b-9d55-2f6c0e1a4b33
  task schema: add proration columns to plans
    result a PR adding proration columns
    todo implement | role produces-branch
    todo ship | role ships
  task engine: proration engine
    stacked on schema
    result a PR with the proration engine
```

- **The proposal.** Two-space indentation. A line with an `id` is an existing task (its goal may be
  renamed); a line without one is new. `after` and `stacked on` join siblings only, so a cycle or an
  edge across levels is an error that names the edge. The files are ordinary artifacts, so they
  follow the task's visibility (`artifact: hide`). `proposals/` never becomes a child task.
- **The splitting test.** Anything with its own result, a PR, a document or a spike's findings, is a
  task; anything on the way to that result (implement, review, tests, CI) is a todo of that task. A
  leaf names one result, so two `result` lines on a leaf are an error, a group has no todos, and
  more than `task_builder.todo_warning` (default 8) todos on a leaf is a warning. A plan chat is
  told the test, the rules, to use `propose_tasks` and the task's tree; any other chat gets a short
  note that it can propose.
- **Keys (Emacs keymap only).** `C-c w b` plans the task at point (starts its plan chat, or shows
  the one it has, and pastes "Plan this task and propose it with the propose_tasks tool"), `C-c w B` proposes: with a chat
  shown (it also works in a chat terminal) it pastes a line telling the chat to use `propose_tasks`
  and writes no file; without one it writes the next proposal for the task at point, pre-filled
  with the task's tree, to edit by hand, `C-c w v` shows the proposal
  one level at a time (`enter` goes into a task, `^` goes up), `C-c w V` opens the file, `C-c w A`
  previews and applies it and `C-c w X` rejects it. `task: new without plan` and `task: toggle auto
  apply` have no key; find them in the command palette.
- **Apply.** The preview lists what is created, changed, cancelled, kept, split and left alone,
  then asks before anything is written. The apply is one journaled step, so it finishes or leaves
  the tree as it was; a tree or file that changed since the preview refuses it. Done tasks,
  tasks with a worktree, branch or open PR, running chats and started todos are never disturbed: a
  line that would do so is kept, with its reason, and the rest applies. A task the proposal does not
  mention is untouched. A `drop` line cancels a task (it can be reopened); nothing is ever deleted.
  Splitting a leaf that has work asks which new child keeps its worktree and branch (`keeps work`
  marks it), and is kept while a chat runs on that leaf.
- **Safe re-apply.** A proposal applied as it is cannot be applied twice. Edit the file and it is
  pending again. Tasks are matched by `id` (a line without one is new), so edit the tree `C-c w B` prints, which carries every `id`, rather than a copy that lacks them.
  Reject keeps the file and records it, so it stops waiting; an applied proposal cannot be rejected.
- **Text proposals.** `task_builder.chat_text_proposals` is what happens to a proposal a chat
  writes as a text file instead of calling the tool: `refuse` (the default) rejects it with an
  error, and `accept` reads it, shows it and waits for you to apply it. A text file never applies on
  its own, whatever its `by` header says: the header grants nothing.
- **Auto-apply.** A proposal made with `propose_tasks` applies on its own, and is logged in
  the root's history and a toast, when the root lies in the calling chat's own subtree (the chat's
  task is the root or an ancestor of it), the root's plan is done, it has no error, and it only adds or edits: no `drop`, move, kept line, rename of
  the root or split without a marked keeper. Anything else, and every proposal by you or a
  workflow, waits and shows as "needs you" on the root and its ancestors. `task_builder.auto_apply`
  (default `true`) is the switch, and `task: toggle auto apply` sets `auto_apply_proposals` in the
  project's `project.toml` to override it for that project. A proposal that is already there when
  bongos starts is classified only; it never applies on its own.
- **Not there yet.** Named workflows are not checked (a warning), because there is no workflow
  engine yet.

## Linear sync

Link tasks to Linear tickets, import a ticket with its subtickets, and let a few writes go back.
It is on by default and does nothing until you link or import a ticket and set a token: a task that
is not linked is never touched or requested. `linear.enabled` set to `false` hides the commands and
stops every request. The keys are for the Emacs keymap; every command is also in the palette.

- **Linking.** `C-c w L l` links the task at point to a ticket (the subtickets of the nearest
  linked group first, then your recent tickets, or type an identifier or URL) after a question,
  `C-c w L u` removes the link and `C-c w L o` opens the ticket in the browser. A linked task shows
  its identifier on its row. Unlinking and opening send nothing.
- **Import.** `C-c w L L` (`task: new from linear`) picks a ticket, then where it goes, and
  shows a preview: a ticket with subtickets becomes a group and each one a leaf with one `plan`
  todo, down four levels (a ticket with more than 200 subtickets imports as a leaf). Nothing is
  written before you confirm, and a ticket a task already links focuses that task instead.
  Relations (`blocks`) show as hints and never become edges.
- **Ownership.** Linear owns the title and the description: a linked task takes them from Linear
  and its goal cannot be edited here (a rename in a proposal is kept, not applied), and an edit
  made outside bongos is overwritten by the next refresh. Bongos owns the structure, todos,
  artifacts, edges, chats and workflows, and never edits a ticket's title or description.
- **Refresh.** Linear is read when the Work view opens, when you focus a linked task (not again
  within a minute) and on `C-c w L R`. There is no polling. A failed read shows `linear
  unreachable`, `linear rate limited` or `linear: not found` on the row and never blocks work.
- **Suggestions.** A ticket under a linked group's ticket that no task links is a suggestion.
  `C-c w L s` lists them: `enter` makes a linked leaf (or links a leaf of the same title), `d`
  dismisses one for good. A suggestion never becomes a task on its own, and accepting writes
  nothing to Linear.
- **Three writes.** Bongos writes to Linear in three cases only, never a status that a pull request
  sets (opened, review, merged) and never completed. Moving a ticket to the team's first `started`
  state, once, when its leaf's plan todo starts, only from backlog, unstarted or triage (a group's
  ticket moves when its first leaf does). Creating subtickets: after you apply a proposal under a
  linked group, and on `C-c w L C`, a preview, a checklist and a question come first; a proposal an
  agent applied only marks the group `N need tickets` until you run it. Cancelling a ticket when you
  drop its task and answer yes (a group asks: leave all, cancel leaves only, cancel all).
- **Branches and pull requests.** A linked leaf's branch carries the lowercase identifier
  (`seq-121-proration-engine` from `{slug}`; `{linear}` in a branch template places it yourself) and
  its PR title starts with `SEQ-121 ` so Linear's GitHub integration links the PR with no magic
  words. A chat on a linked leaf is told both in its context, and `task: copy pr title` copies the
  title. Bongos opens no PRs.
- **Stacked leaves.** Linear may mark a ticket Done when its PR merges into the parent's branch,
  which is not the default branch. Bongos writes no status for a stacked leaf, tells you once, and
  marks the row `stacked: check Linear rule`: add a 'no action' rule for target branches matching
  `^[a-z]+-[0-9]+-` in Linear's GitHub settings. When a stack ships as one PR, add `Closes <id>` to its
  description for each stacked ticket (the chat's context says so). The result of a real stacked
  pair against a team's rules is not recorded yet; until it is, treat the rule as a recommendation.
- **Token.** `linear: set token` asks for a Linear personal API key in a masked box, checks it with
  one request and keeps it in the system credential store; `linear: clear token` removes it. The
  `LINEAR_API_KEY` environment variable is the fallback when the store has none (bongos neither adds
  it to nor removes it from what a terminal inherits). The token is never written to a task file,
  proposal, log, dump, toast or clipboard, and bongos does not hand it to chats. With none set, the link and
  import commands say how to add one and everything else works.
- **Not there yet.** Todos are not synced, a ticket's status is not mirrored back, and there are no
  webhooks.

## Workflow documents and queue pushes

A workflow may write documents into the project repository and push items onto a queue of the
project. It is on by default: `workflows.project_writes` (default `true`) set to `false` turns
every such write off, and a write then fails "project writes are off".

- **`document-write`** is a built-in step that lands one document in the run's task folder or its
  group folder. Its `with` keys are `path` (relative to the folder's `documents/`), `folder`
  (`task`, the default, or `group`) and exactly one of `text` or `from` (a file of the run's
  tree). It answers `document.path`, `document.commit` and `document.replaced`. A write to
  `definitions/` is refused.
- **`queue-push`** is a built-in step that pushes one item onto a queue of the project. Its `with`
  keys are `queue`, `fields` and the optional lists `before` and `after`. It answers `item` and
  `duplicate`, which is true when the push folded into an item already queued.
- **`documents.task`** is a read source: the path of the task's documents folder, readable in a
  step's templates as `{{documents.task}}` (with `documents.group`, `documents.task_path` and
  `documents.group_path`).
- **Agent tools.** A workflow agent step is offered the `document_write` and `queue_push` tools,
  and only while `workflows.project_writes` is on.
- **Failing trigger runs.** A trigger run that ends failed files one fix item, and repeat
  failures of the same cause fold into it. It needs `workflows.project_writes` on and the
  project's self-healing on.

## Workflow records

A workflow may keep record logs in the project repository: append-only logs of small JSON records,
such as the timings of a test suite. They are on by default: `workflows.records` (default `true`)
set to `false` turns every append and read off, and a record append then fails "records are off".

- **`record-append`** is a built-in step that appends one record to a log. Its `with` keys are
  `name` (the log: 1 to 64 characters of `a-z`, `0-9` and `-`, starting with a letter) and exactly
  one of `fields` (a table) or `json` (a template that renders to a JSON object). The fields may
  hold at most `workflows.record_limit_bytes` bytes (65536 by default; 1024 to 1048576); a larger record is refused, and the failure names the log. It answers
  `record`, the `seq` and `at` of the line that landed.
- **`record-read`** is a built-in step that reads a log back. Its `with` keys are `name` and at
  most one of `last` (the newest n records) or `since` (an RFC 3339 time). It answers `records`,
  oldest first, and their `count`.
- **`bongos records list <name>`** (also `bongos-headless records list`) prints the records of a log from the command line, oldest
  first, one line each: `seq`, time and fields. `--last N` keeps the newest N (20 by default, at
  most 200), `--since` takes an RFC 3339 time or an age such as `7d`, and `--json` prints an
  array. It needs no running window.
- **Retention.** A record is kept 90 days. `[records]` in `project.toml` sets `retention_days` for
  the project and `[records.retention]` sets the days of one log (1 to 365); a record past its
  retention is no longer listed or read.
- **Agent tools.** A workflow agent step is offered the record tools only while
  `workflows.records` is on.

## Slack

Read Slack conversations in a buffer, post from the editor, and let workflows and chat agents read
and post under rules. It is on by default, and until you connect a token bongos makes no request
to Slack: `slack.enabled` (user settings only) set to `false` hides the commands. Every command
is in the palette and bound to no key.

- **Connecting.** `slack: connect` offers three choices: paste a token (in a masked box that
  blocks copy, cut and kill), how to make the Slack app (the manifest below, in a read-only
  buffer), or a ready-made request text to send a workspace admin who must approve apps. The token
  is checked with one `auth.test` request and its scopes are compared with the list below before
  anything is stored. `slack: disconnect` deletes the token and the allowed list. `slack: status`
  shows the connection. A token of the `xoxp-` (user) or `xoxb-` (bot) kind is accepted; there is no
  environment-variable fallback.
- **Reading.** `slack: read channel` picks a conversation and opens a read-only `Slack: <label>`
  buffer with its newest messages. `slack: load older messages` reads the page before the oldest
  one shown, and `slack: read thread` opens the thread of the message at point (anywhere else, of
  a message link you type).
- **Posting.** `slack: post` sends the selected region (else a text you type) to a conversation
  or to a thread shown in an open read buffer, and `slack: reply` posts in the thread at point.
  Every post shows its first lines and asks yes or no before anything is sent. The text is sent
  as typed with only `&`, `<` and `>` escaped, and a failed post is never resent.
- **Allowed channels.** `slack: allow channel` and `slack: disallow channel` edit, for the
  project of the active task, the conversations that unattended workflows and chat agents may post
  to without asking. The list is kept in `allowed.toml` in bongos's `slack` data directory, and it
  starts empty. `slack: review pending posts` lists the posts waiting for you and approves or
  rejects each one.
- **Workflow steps.** `slack-read` (`with`: `channel` as `#name`, `@user` or a conversation id;
  `count` from 1 to 200, default 50; `thread` as a timestamp or a message link) answers
  `messages`, `quoted`, `count` and `has_older`. `slack-post` (`with`: `channel`, `text`,
  `thread`) posts once and answers `link`, `channel` and `ts`. `channel` and `text` are templates
  over the run's inputs and earlier results. A failed post is never retried, and a post that a
  crash or a quit interrupted asks again before it is tried.
- **Chat agents.** A chat in a connected workspace is told, in its context, to use `bongos
  --slack`: `channels` lists the conversation names, `read <channel> [--count N] [--thread TS]`
  prints the newest messages (default 20, at most 100) quoted as data, `post <channel> [--thread
  TS] (--text-file <path> | --text <text>)` asks to post, and `post-status <id>` says whether a
  post is pending, posted, rejected, failed or unknown. No operation connects, disconnects, allows
  a channel or touches the token.
- **Approval.** You are always asked before your own post. An attended workflow run posts at
  once. An unattended workflow run or a chat agent posts at once only to a conversation on its
  project's allowed list, and otherwise the post waits, with its exact text, for your answer. An
  unattended workflow waits at its start gate and the run shows the needs-you reason `slack:
  post to #name waits for you`; run `slack: allow channel` for the destination, or approve the
  post with `workflow: approve` or in the run view. `slack: review pending posts` handles the
  posts of chat agents. A chat agent's waiting post shows the same reason and
  is held in memory only: a restart drops it unposted, and `post-status` then says so. A run with
  no project is allowed nothing.
- **Scopes.** Bongos asks for no admin scope: `channels:history`, `groups:history`,
  `im:history`, `mpim:history`, `channels:read`, `groups:read`, `im:read`, `mpim:read`,
  `users:read` and `chat:write`. They cover the calls bongos makes: `auth.test`,
  `conversations.list`, `conversations.history`, `conversations.replies`, `users.info`,
  `users.list` and `chat.postMessage`.
- **Slack app manifest.** In https://api.slack.com/apps choose Create New App, From a manifest,
  paste this, install it to your workspace and copy the User OAuth Token (it starts with `xoxp-`):

  ```yaml
  display_information:
    name: bongos
    description: Read and post Slack messages from the bongos editor.
  oauth_config:
    scopes:
      user:
        - channels:history
        - groups:history
        - im:history
        - mpim:history
        - channels:read
        - groups:read
        - im:read
        - mpim:read
        - users:read
        - chat:write
  settings:
    token_rotation_enabled: false
  ```

- **Token.** The token is kept in the system credential store and is never written to a log, a
  toast, the clipboard or a chat's context; `connection.toml` and `allowed.toml` hold no secret.
  A process of the same user can edit `allowed.toml`, so it can allow itself to post without asking.
  A debug build (the Dev release channel) stores it instead in a plain file, `development_credentials`
  in the config directory, unless `ZED_DEVELOPMENT_USE_KEYCHAIN` is set. Another process running
  as the same user can read the token.

## Workflows

A workflow is a graph of steps that carries a task's todo from its goal toward a pull request: an
agent plans, agents implement the work items in parallel, a program runs the tests, an agent
reviews, and the run stops at a gate to ask you before it merges. It is on by default, and it starts
nothing by itself: no run, no process and nothing under a task's `runs/` directory until you run a
workflow. `workflows.enabled` set to `false` hides the commands and the Runs panel and loads no
definition. The keys are for the Emacs keymap; every command is also in the palette.

- **Definitions and layers.** A definition is a directory holding `workflow.toml` (with its prompts
  and scripts beside it). Three layers are read, and the one with the highest precedence wins per
  `name` (the key in the file, not the directory name): the project's
  (`~/.bongos/projects/<project>/workflows`) over yours (`~/.bongos/workflows`) over the ones bongos
  ships (`implement PR`, `implement tasks`, `ship PR` and `babysit PR`, written to the data directory
  under `workflows/shipped/<version>/` and never edited). `workflow: new` makes a definition in your
  layer, from a minimal one-agent template or as a copy of a shipped one to edit; `workflow: edit
  definition` opens one; `workflow: validate` checks them all and lists each finding with its line in
  a read-only buffer. A key bongos does not know is a warning, not an error.
- **The graph.** One TOML file with `schema = 1`, a `name`, a `start` node, typed `[inputs]` (from
  the task: its goal, plan, artifacts or pull request), optional `[defaults]` for the settings every
  node shares, `[nodes.<name>]` and `[ends.<name>]`. A node declares typed `output` fields and
  `routes` that pick the next node from them (`when`, a `default`, a bounded `max_passes` for a loop
  back, and `fan_out` to run a branch per item with a `join` that waits for `all` or `any`; a
  `fan_out` with `spread = true` may run its branches in GitHub-hosted jobs, and `over_limit =
  "inside"` lets one wider than the spread limit validate, see "Spreading a fan-out"). An end
  is a `success` or a `failure` and may report outcomes (`pr`, `document` or `tasks`) that the task
  takes as its own. A node can set `gate = { when = "before" | "after", question = "..." }` to stop
  for you, and `polls` to run again after an interval until its result changes.
- **Agent and program nodes.** An `agent` node runs one headless `claude` process per
  try (Claude is the one agent runtime: `agent = "codex"` on a node or in `[defaults]` fails
  validation with `the codex agent kind was retired; use claude`) with the rendered prompt, in the run's worktree, with `model`, `permission_mode`,
  `allowed_tools`, `max_turns`, `max_cost_usd`, `max_minutes` and `retries` taken from the node or
  `[defaults]`. Its result is only the typed output the CLI returns, checked against the declared
  fields; the free text is never parsed. A `program` node runs a Python 3.8 or newer script, or one
  of the shipped `use` nodes (`merge` and `wait`), with no model and no cost, and writes its typed
  result to a file. Both stop at the caps they declare and fail with a named reason (`turn cap
  hit`, `time cap hit`, `output cap hit`, `permission denied: <tool>`, `node output invalid`).
- **Permissions and the sandbox.** A program node declares `permissions = { commands, network, mcp }`
  and gets nothing else: it may run only the listed commands and reach only the listed hosts, and MCP
  is refused. The boundary is an operating-system sandbox (Bubblewrap on Linux) that allows writes
  only in the node's worktree and scratch directory, the shared git directory's `objects/`, `refs/`
  and `logs/` and the worktree's own git directory, with the network blocked unless declared. An
  audit hook inside the Python process (the shim) adds a second check, but it is defense in depth and
  not a security boundary: code in the same process can always get around an audit hook, so a program
  that runs without the OS sandbox is not confined at all. The sandbox does not hide the D-Bus session
  bus (`/run/user/<uid>/bus`), so a sandboxed program such as `gh` can read credentials through the
  desktop keyring over it, and a program that talks to the bus can get around the filesystem and
  network limits; the sandbox does not isolate every credential. Known caveat: the shared git paths
  are writable by design, so a program can write objects and refs to the repository's git directory
  that every worktree uses, and a git run by you or by another run can then read them. bongos keeps
  the dangerous parts read-only (`config`, `hooks/`, `packed-refs`, replace refs and alternates, other
  worktrees' directories), removes planted symlinks after each pass and fails the node if git metadata
  changed, but it cannot protect the integrity of loose objects and packs while `objects/` is
  writable; a stricter allowlist for these paths is a later feature. Treat a definition from another
  source as code.
- **No working sandbox.** Without a working OS sandbox a program node (and a `wait`) never runs
  silently: it asks or it refuses. By default it asks you, once per run: the answer covers that run
  only and is kept in memory, so a later run, or the same run after a restart of bongos, asks again,
  and no grant is written to the run record. A run nobody is there to answer (an unattended run, or
  one started by a healer) is refused and fails with "refused: no OS sandbox"; it is not retried. A
  program that runs after your answer runs with the cleared environment and scratch directory it
  would have in the sandbox, and the try's summary says `unsandboxed (approved <time>)`, or that the setting allowed it, not who. Two
  settings decide: the user setting `workflows.programs.unsandboxed` is `ask` (the default),
  `refuse` (never run without the sandbox) or `allow` (run without asking; set it by hand, since an
  unattended run is refused even then), and the project key `[runs] unsandboxed = "refuse"` in the
  project file, which can only tighten the user setting. A change to that key, or to the `with.env` of
  a `wait` node (the writer's variables the wait receives; it gets no others), is held for you to
  approve, whoever wrote it. An unknown value of the setting, a leftover `fallback` included, reads as
  `ask` and logs a warning.
- **Result validation.** Every node's result is checked against its declared output, and a bad one
  fails the node with one message that lists each problem by path, the same for an agent's
  structured output and for a script's result file. A node declares `output` fields, or an
  `output_schema` file in the definition directory: a JSON Schema (draft 2020-12) of an object with
  the keywords `type` (`string`, `number`, `integer`, `boolean`, `array`, `object`, `null`),
  `properties`, `required`, `items`, `enum`, `additionalProperties`, `title`, `description` and
  `$schema`. `additionalProperties` may only be `false`, and `$schema` must be the JSON Schema
  2020-12 URL (`https://json-schema.org/draft/2020-12/schema`). A schema that uses any other keyword
  is refused when the definition loads.
- **Worktrees and merge.** A run works in its own worktree on its own branch, made from the head of
  the task's branch, and each fan-out branch gets one from the run's branch. They live under
  `<repository>/.bongos-worktrees/.runs/` unless `workflows.worktrees_dir` says otherwise. Nothing
  writes your checkout or the task's worktree except the shipped `merge` node, which brings the run's
  branch into the task's: it refuses a task worktree with uncommitted changes, never rebases (the
  style is `ff-or-merge`, `ff-only` or `merge-commit`), and on a conflict it aborts and leaves both
  branches as they were. A run does not start with less than `workflows.min_free_disk_mb` free.
- **Lifecycle and keys.** `C-c f r` runs a workflow on the task at point (you pick the definition and
  see what it needs first), `C-c f p` pauses (running steps finish first), `C-c f h` halts now and
  opens the worktree, `C-c f c` resumes, `C-c f t` retries the failed step, `C-c f R` restarts,
  `C-c f k` cancels, `C-c f a` approves a gate and `C-c f v` sends it back with notes. `C-c f w`
  shows the Runs panel (the runs of every task, filtered with `t`, `p` and `s`; `enter` and `l` open the
  selected run's logs); `C-c f l` opens a run's logs, `C-c f s` its run view, `C-c f
  o` its worktree, `C-c f d` its diff and `C-c f x` clears finished runs (the
  worktrees of those older than `workflows.keep_finished_days`). `C-c f n`, `C-c f e` and `C-c f V`
  are `workflow: new`, `edit definition` and `validate`. A run waiting at a gate or failed marks its
  task as needing you. A run survives a restart of bongos; a run that was running comes back
  interrupted and waits for `resume`. With `unattended_runs.enabled` (on by default), a step that
  fails because of the machine (an agent CLI logged out, a missing interpreter, a full disk) is not
  retried and does not fail the run; the run shows Waiting on environment: no session, no tokens,
  the reason and what it waits for, and its other steps finish and start nothing new. A step only you
  can fix waits on you; `C-c f c` clears the wait and the step reruns, every finished step kept.
  Runs execute: `workflow: run` starts the agent, program and
  built-in nodes of the definition you pick, in the run's own worktree.
- **Settings.** All under `workflows`, the main ones also on the Work page of the settings window:
  `enabled` (true), `worktrees_dir` (null), `min_free_disk_mb` (2048), `keep_finished_days` (14),
  `max_concurrent_runs` (3), `max_concurrent_sessions` (null, twice the runs), `max_parallel_branches`
  (3), `fan_out_width` (8), `retries` (2), `poll_interval_minutes` (5), `wait_give_up_days` (7) and
  `programs` with `python` (null, `python3` then `python` on `PATH`), `max_minutes` (10),
  `max_output_mb` (10) and `unsandboxed` (`ask`; `refuse` or `allow` by hand).
- **Confinement.** Jobs (workflow programs, agent steps and task checks) can write only to their
  job tree, their scratch directory and the directories they declare (agent steps may also write
  the agent CLI's own state directories, `~/.claude` by default), and the
  Confinement section of the Work page shows what that means on your machine. On Linux with Bubblewrap, jobs are
  confined: they never get your repository's shared git data, bongos brings back their commits and
  branches after each run and checks them, and git run by bongos and by the editor never uses
  configuration or pointers a job wrote. On macOS jobs are confined by path through Seatbelt: reads
  are not restricted, and a process a job leaves running may outlive it. With no sandbox available,
  jobs are not confined; install Bubblewrap (Linux) to get it. Without a usable sandbox, agent
  steps run unsandboxed (and the log says so) and program steps ask or refuse as `No working
  sandbox` above says, except in a main worktree, where both are refused, and task checks refuse to start until Bubblewrap is installed or
  `confinement.task_checks` is set to false. Two switches turn it on per kind of
  job: `confinement.task_checks` (on by default) and `confinement.agent_steps` (off by
  default until the confined Claude Code CLI is verified with a logged-in session and user-scoped
  MCP servers; a confined Claude Code CLI runs with `CLAUDE_CONFIG_DIR` set to `~/.claude`). Each switch that is off adds a line to the section, for example `Agent steps are
  not confined (confinement.agent_steps is off)`. `confinement.agent_state_paths` names the paths
  each agent CLI must write to keep its session and login, `~` being the job's HOME; its default
  is `claude` with `["~/.claude"]` (a stray `codex` key is ignored). To add a
  path, list it under the CLI's key with the whole list, for example `"agent_state_paths": {
  "claude": ["~/.claude", "~/.config/claude"] }`.
- **Privacy.** Workflows run only the local CLIs and scripts a definition names. bongos itself
  contacts no host for them; what leaves the machine is what those programs do themselves: the model
  provider of the `claude` you run, and `gh` or the network hosts a program node declares
  (the shipped `wait` and `merge` programs use `gh` and git). A program node with no declared hosts
  has no network under the sandbox.

## Task checks

A check is a script or command that bongos starts, watches and judges by its exit status, its output
and an optional result file, so a task is done because a check passed and not because someone
wrote that it did. It is on by default; `task_checks.enabled` set to `false` runs no check, writes no
record and hides every task check command (a key still says "Task checks are off
(task_checks.enabled)"). A check never runs by itself, except as a retry of its own no-verdict result and
at a landing; a person runs it, or a workflow step does.

```toml
# definitions/tasks/<task>/task.toml
[checks]
inherit = "parent"                 # or "none"; the default is "parent"
use = ["standard"]                 # named sets, in order
drop = ["format"]                  # remove an inherited check

[[checks.check]]
name = "tests"                     # unique in its set
run = "checks/run-tests"           # a script in definitions/, or: command = ["make", "test"]
scope = { script = "checks/scope" }   # or scope = "all"
parts = 8                          # or { plan = "checks/plan-parts" }; default one part
required = true                    # false: shown, never counted
or_accepted = "flake-verdict"      # another check's pass on the same tree also satisfies this one
pinned = ["checks/registry/flaky-tests.md"]   # definitions files the script reads from the pin
environment = [3]                  # exit codes that mean "environment"; pass defaults to [0], fail to [1]

[[checks.closing]]                 # on a group: checked once, on its last open child
name = "tests-full"
run = "checks/tests-full"
scope = "all"
```

- **Declaration.** A task's `checks` table lives in its `task.toml` in the project repository.
  Other keys of a check: `repos`, `pass`, `fail`, `summary` (a regex a passing run needs a matching
  output line for), `result_file`, `needs` (pool names), `parallel`, `stop_at_first_failure`,
  `unset`, `key_inputs`, `params` and `budget_minutes`. Exactly one of `run` and `command`. A path
  in `run`, `scope.script`, `parts.plan` or `pinned` is relative to `definitions/` and cannot leave
  it. A broken declaration is refused at landing by the check `checks-valid`.
- **Sets and inheritance.** A task's effective set starts from its parent's (`inherit = "none"`
  starts empty), adds each `use` set (`definitions/checks/sets/<name>.toml`, holding `[[check]]`
  and `[[closing]]` entries), then its own entries; a name that is already there is replaced and
  `drop` removes one. A group's ordinary checks pass down to its children and are judged there. A
  document or spike task has no checks to apply. A task with no tree to check (it was never started)
  is held: "not done: no tree to check".
- **Closing checks.** A group's closing checks are added to the last open child, whose section shows
  them as "closing check of <group>". If a sibling is still held when that child finishes, the group
  judges them itself, on that child's tree.
- **Scope scripts.** A check with a `scope` script is asked first what is in scope. The script gets
  `BONGOS_CHANGED_FILES` (the changed files of the task against its base branch) and writes JSON to
  `BONGOS_SCOPE_RESULT`: `{"scope": "items", "items": [...], "reason": "..."}`, or `"all"`, or
  `"none"`; `reason` is required. The check then gets `BONGOS_CHECK_SCOPE` (`all` or `items`) and
  `BONGOS_CHECK_ITEMS` (a file). A run on `items` or `none` satisfies the check; `scope = "all"`
  needs a run on everything.
- **Parts.** A check with `parts = N` runs its processes one after another (`parallel = true` also
  uses free pool slots, up to `task_checks.parallel_parts_max`), each with `BONGOS_CHECK_PART` and
  `BONGOS_CHECK_PARTS`. A run stopped halfway keeps the parts that ended; the next run of the same
  check on the same tree and scope shows "running part 5 of 8, 4 kept". Any difference (an edit,
  another scope, a changed script) starts again. Any failing part fails the check; else any no
  verdict is the check's.
- **Evidence and the tree key.** Every run is a record in the project's state store: the check's
  digest (its declaration and the bytes of every definitions file it names), the tree key, the
  scope, the parts, the verdict, the output file. The tree key is the git tree id of every tracked
  and untracked file `.gitignore` does not exclude, taken in a private index, so it does not depend
  on the commit or on your real index; a check with `key_inputs` also keys on those files. A record
  counts only while its key and digest are the current ones. Scripts are read from a pin: the last
  verified commit of the definitions (`BONGOS_CHECK_PINNED`), so an edit in a working copy is not
  seen by a run, and an agent cannot loosen a check by editing its script. The scripts' own channels
  are the exit status, the output and `BONGOS_CHECK_RESULT` (JSON: `summary`, and optionally
  `failing` and `counts`; at most `task_checks.result_file_limit_kb`). Nothing else writes records.
- **No verdict.** A run that does not end as a pass or a fail gives no verdict, with its reason:
  an environment exit code (`no verdict: environment (exit 3)`), an undeclared exit code, a signal,
  a missing summary line, an invalid result file, a tool not found, a time budget, a wait for a pool
  that ran out, a cancel. A no-verdict run is run again after `task_checks.no_verdict_rerun_minutes`,
  at most `task_checks.no_verdict_reruns` times, keeping parts that ended; then it is reported. It
  never counts as a pass.
- **Landing checks.** A project's `[[landing.checks]]` entry whose `run` is a `check` table runs
  one check on the tree a change would land, with the scripts of master's copy (never the
  change's own):

  ```toml
  [[landing.checks]]
  name = "guard"
  phase = "before-queue"
  applies = "always"
  run = { check = { name = "guard", run = "checks/guard", result_file = true } }
  ```

  A fail refuses the landing and keeps its summary, failing items and output with the change; a
  no verdict keeps it waiting. A change that loosens a required check of a task that has started
  (a removed check, wider pass codes, a narrower scope) needs a person's approval.
- **The detail view.** `C-c w i` opens a task's details: goal, kind, state, documents, todos,
  children and edges, then the Checks section: a header ("all required checks pass", "not done: 2
  checks missing", "checks waiting") and one row per check with where it came from (own,
  `from set <name>`, `inherited from ...`, `overrides ...`, `closing check of ...`), whether it is
  required, its result (`not run`, `pass`, `fail (1 item)`, `no verdict: ...`, `stale: ...`,
  `accepted by <check>`, or what it is doing now), scope, tree key, time and output. Failing items
  and the output file are listed under a row. In the view, `x` runs the checks, `r` runs one, `k`
  cancels, `c` completes the task, `s` shows where each row is declared and `g` refreshes.
- **`task: complete`.** `C-c w c` marks the task done, unless a required check of it is unmet: then
  a message names the checks and nothing changes. A task whose last todo closed with required
  checks is held out of Done until its checks pass; the pass writes a done record (the tree key and
  the evidence it rests on), and reopening the task removes it. `task: close` is the same command
  with no key.
- **Keys (Emacs keymap only).** `C-c w x x` runs the task's checks, `C-c w x r` runs one check
  (you pick it), `C-c w x k` cancels the running checks, `C-c w x s` shows the Checks section,
  `C-c w x o` shows the output of a check in a read-only buffer that follows a running one,
  `C-c w x e` edits the task's checks in a new working copy, `C-c w i` shows the details and
  `C-c w c` completes. The command acts on the task at point (the details tab, the selected Work
  row or the focused task), else asks. `task: run checks clean` (ignore kept parts) and `task:
  show check sources` have no key; find them in the command palette.
- **Settings.** All under `task_checks`, on the Work page of the settings window as "Task Checks":
  `enabled` (true), `output_dir` (null, the task's files folder `checks/`), `output_retention_days`
  (30; the record stays after its output file is deleted), `output_limit_mb` (256),
  `result_file_limit_kb` (256), `default_budget_minutes` (null, no budget), `no_verdict_reruns` (2),
  `no_verdict_rerun_minutes` (5), `pool_wait_limit_hours` (4), `kill_grace_seconds` (5),
  `parallel_parts_max` (4), `scratch_dir` (null, `<data dir>/checks-scratch`), `tree_key_debounce_ms`
  (2000) and `live_write_ms` (1000).
- **Detached processes.** A check's process runs in its own session. Stopping a check (a cancel,
  a time budget, quitting) sends a stop signal to that process group and to every process of yours
  that carries the part's `BONGOS_CHECK_TOKEN` in its environment, then kills what is left after
  `task_checks.kill_grace_seconds`. On Linux that finds a process that detached from the check
  (a daemon it started). On macOS bongos cannot read another process's environment, so a process
  that detached and was reparented is not found; only the group and its live descendants stop.
  After a crash, the next start stops the processes it finds through the unfinished records.
- **Not there yet.** The Checks section is computed when a check ends, not when a file changes, so
  a row does not turn `stale` while you edit; the done decision recomputes the tree key, so
  `task: complete` still refuses a tree edited after its pass. The `task_checks.tree_key_debounce_ms`
  setting is not used yet.

### Flaky test registry

A test that fails a check run but passes when run again alone is a flake. The registry lists the
known ones in `definitions/checks/flaky.toml`; bongos reruns each failing test itself and never
takes a script's word for it. A project without the file behaves as if the feature were off.

```toml
# definitions/checks/flaky.toml
version = 1

[registry]
queue = "fixes"            # the fix queue; it must declare dedupe = "signature"

[[test]]
check = "tests"            # the check whose result file names the test
key = "billing::retry"     # exactly as in the result file's `failing` list
group = "billing"          # optional, shown only
first_seen = "2026-12-20T10:31:00Z"
evidence = ["0193f0c1-..."]   # the engine's records that added it
item = "fixes#12"          # the fix-queue item that tracks it
```

- **The items-list rule.** Only a check with `result_file = true` is classified, and it must honor
  `BONGOS_CHECK_ITEMS`: a rerun "alone" runs the check with `BONGOS_CHECK_SCOPE=items` and the one
  key in that file. A check that ignores it runs every test, another test's failure makes the rerun
  inconclusive, and the check fails.
- **Policy.** On the check, in a `flaky` table (`flaky = { tip_reruns = 5 }`): `enabled` (true),
  `tip_reruns` (3, reruns alone on the task's tree), `base_reruns` (3, reruns alone at the base
  commit for a test not in the registry), `rerun_registered` (true; false counts a registered test
  flaky without a rerun), `first_time_cap` (2, first-time flakes one run may accept),
  `rate_percent` (50) and `rate_window` (20) (a registered test flaking in more than that share of
  its last runs stops counting), `close_repeats` (10) and `hosted_base_budget_minutes` (10, the
  bound on base reruns on a hosted runner). Lowering a rerun count or raising a cap is a loosening
  and needs a person's approval.
- **Outcomes.** Each failing test is rerun alone, and the row reads by the worst one. A registered
  test whose tip reruns all pass is a known flake: the row passes as "pass, 1 flaky (rerun and
  passed)". A test not in the registry that passes alone at the tip and at the base commit is a
  first-time flake: "pass, 1 flaky (first time)". A tip rerun that fails is a regression, registered
  or not; anything mixed or inconclusive is unclassified; a first-time flake past the cap or a
  registered test over the rate is not accepted. Any of those three fails the row, whatever an
  `or_accepted` check says, and the detail view names each test with its reason and rerun records.
  The registry is read from the pin, so an edit of `flaky.toml` in a working copy changes nothing.
- **Filing.** Every flake files a sighting on the registry's queue, folded into the one item of its
  signature. A first-time flake files its item first, then lands its entry naming that item; two
  lanes that see the same flake end with one item and one entry. Only the engine writes the file
  for a job, and the `flaky-registry` landing check refuses a job's edit of it without the engine's
  rerun evidence; a person may edit it freely. Regressions file nothing.
- **Closing.** When a test's item is `Done` (its fix job succeeded), bongos runs the test alone
  `close_repeats` times at the head of the task's base branch, in a temporary tree. All pass: the
  entry is removed and the item closed ("flaky test passed 10 repeat runs"). A repeat that fails
  reopens the item with an attempt counted and keeps the entry; a sighting meanwhile keeps it open.
- **Commands.** `checks: flaky tests` (`C-c w x f`; `space w x f` under vim, `ctrl-k b w x f` under
  VS Code) lists every entry: key, check, first seen, recent flakes ("1 of 20"), item and state;
  `RET` opens the item in its queue, `e` the latest evidence, `g` refreshes, `n`/`p` move.
  `bongos checks flaky [--json]` prints the same rows from a shell.
- **Settings.** `task_checks.flaky_registry` (true) turns it all off: no rerun, filing, landing or
  closing, and the commands are hidden. `task_checks.flaky_land_retries` (3) is how often a landing
  of the file is retried after master moved.

### Checks in runs without a task

A workflow run that works on the project and not on a task (a fix run, a rebalance) can run
checks too. Its `checks` node names a set in `with.set`; the set is read at the project's master,
never from the run's tree, and its checks run in the run's worktree (or in a fan branch's).

```toml
# definitions/checks/sets/merge.toml (whole-suite.toml is the same shape)
[[check]]
name = "unit"
run = "checks/run-unit"
result_file = true
flaky = { tip_reruns = 3 }

[[closing]]
name = "integration"
run = "checks/run-integration"
scope = "all"
```

```toml
# a workflow definition, fix-run.toml
schema = 1
name = "fix-run"
start = "fix"

[nodes.fix]
kind = "agent"
output = { summary = { type = "text" } }
routes = [{ to = "merge_checks" }]

[nodes.merge_checks]
kind = "program"
use = "checks"
with = { set = "merge" }
routes = [
  { when = { verdict = "pass" }, to = "suite_checks" },
  { when = { verdict = "fail" }, to = "broken" },
]

[nodes.suite_checks]
kind = "program"
use = "checks"
with = { set = "whole-suite" }
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "broken" },
]

[ends.done]
kind = "success"

[ends.broken]
kind = "failure"
reason = "checks failed"
```

- **Sets.** `with.set` names a set in `definitions/checks/sets/<name>.toml`; both its `check` and
  its `closing` entries count. A missing set
  fails the node, and so does `with.set` on a run that has a task. `with.checks` and the other
  `with` keys work as in a task run.
- **The subject.** Evidence is recorded under the subject `run-<run id>` in the project's state,
  each record naming the run, and is found by run. It satisfies no task row and ticks no task.
- **The run page.** A run with finished checks shows a Checks section, one line per check and node:
  the verdict, the node key, a flake note, the failing tests, and the output path or `output
  deleted`, for example `totals: fail (node merge_checks#1); flaky: known cart::totals_round;
  failing: cart::totals_tax; output /files/run-0193/totals.out`. A flaky test's reruns are not
  lines of their own, and a fail whose every failing test was cleared as a flake reads `pass`, as
  its node passed.
- **Flakes.** The rate history is the one task runs use, so a test that flakes in project runs
  counts toward the same `rate_percent` threshold. A sighting from a run names the run (`run <id>
  of workflow fix-run`) where a task's names the task. A project run's sighting never verifies a
  task's fix: the closer cannot rerun it on a task's tree. An item whose latest sighting is a
  project run's closes by watching later project runs instead (see Closing a flake seen only in
  project runs); with `task_checks.flaky_project_close` off it is left `Done` with a note that this
  engine holds no evidence of a sighting.
- **Spread branches.** A taskless fan that spreads its checks runs in hosted jobs as a task's
  does. The branch clones the project's declared code repository whose path is the run's tree (the
  only one when the project declares one), with that repository's token and the same reach as a
  task branch's. With no match the fan stays inside the run.
- **Give the run a repository.** Start the run on a `Repository` tree so it has a base branch. A
  run without a base cannot rerun a test at the base commit, so a first-time flake is classified
  unclassified and fails the row.
- **Setting.** `task_checks.project_runs` is on by default. Set it to `false` to restore the old
  behavior: a checks node of a run with no task gives no verdict ("the run's task is not known"),
  and the run page shows no Checks section.

### Flakes in slices

A slice is one branch of a fan that runs a check on its own items, such as `with = { set =
"slices", item = "{{item}}" }` over a list of shards. A test that fails in a slice is judged like
one that fails in a whole run, so a slice can pass with a flake note instead of failing its fan.
`task_checks.flaky_slices` is on by default.

- **Test keys as items.** A first-time flake (a test not in the registry) is rerun alone at the tip
  and at the base commit, as `items: [<test key>]`. That rerun only counts when the slice's own
  items name the key: a record lists no tests that ran, so a check whose items are shard names
  could run nothing for `items: [<key>]` and still pass. **Check authors: accept test keys as
  items.** Make the key one of the slice's items (the fan lists test keys, or a slice's items are
  test keys), and have the check run just the keys in `BONGOS_CHECK_ITEMS`. Then the rerun can
  pass, and the slice ends green with one flaky entry and one item in the fix queue. If the slice
  does not name the key, the rerun is inconclusive, the test is unclassified and the slice keeps
  failing.
- **Registered tests.** A registered test that fails in a slice reruns the whole slice (its items
  unchanged), and only the registered test is judged, as before.
- **The cap and the clock.** The first-time cap (`first_time_cap`, 2) counts per slice. A slice
  that has a time limit (a branch job's cut) reruns its first-time flakes only when every rerun
  fits before the limit with a grace to spare, each taken to last as long as the failed run;
  otherwise none is rerun and each is not accepted ("the slice's time limit is near; the rerun was
  skipped").
- **Setting.** With `task_checks.flaky_slices` off, a slice judges only registered tests; an
  unregistered failing test is not accepted ("not in the registry; a parameterized run accepts
  only registered tests") and the slice fails. `task_checks.flaky_parameterized` must be on too,
  as it classifies parameterized runs at all.

### Closing a flake seen only in project runs

A flaky test whose latest sighting was in a project run (a run with no task) has no task tree to
rerun on. With `task_checks.flaky_project_close` on (the default), its item is closed by watching
instead: when the item is `Done`, the closer starts a watch row for it, notes the item "waiting
for N passing project runs of <check> (<key>)", and counts the project runs of the same check on
the tip tree that pass the test after the watch began, each record once. For a test seen in a
slice, only a later slice of the same fan whose items hold the test counts (its other items are
free); for a test seen in a whole run, a whole run counts. A watched run that fails the test
restarts the count. At `close_repeats` passes (the check's flaky policy, 10) the closing record
names them, the registry entry is removed and the item closes, "flaky test passed N repeat runs in
project runs". With the setting off, such an item stays `Done` with a note that this engine holds
no evidence of a sighting.

## Lanes

A lane is a worker that takes one job at a time from a project's tasks and runs a workflow on it, so
several tasks move forward together without you starting each run. It is on by default;
`lanes.enabled` set to `false` starts no host, takes no work and hides every lane command and
the `bongos lanes` words (they say "lanes are off (lanes.enabled)"). Lanes need a project repository
(`project_repository.enabled`) and the Work view (`work.enabled`). A lane never starts by itself:
you start them, and they stop at a job boundary, never in the middle of a job.

- **The lane table.** `definitions/lanes/lanes.toml` in the project repository, with `schema = 1`.
  Each `[[kind]]` is a kind of lane with a `name`, a `count` (lanes `build-1`, `build-2`), the
  `rules` it may take, `areas` (true unless the kind sets it false), `unattended`, an optional
  `ahead = { cap = N }` (a free lane of the kind prepares tasks no lane owns yet, at most `cap`
  at a time, and the area rule does not apply to it) and an optional `binding`. A `[rules.<name>]`
  says what a lane may take: `work_kind`, `state` (`ready`, `in-progress`, ...), `todo`, and the
  `workflow` to run (or `use_todo_workflow = true`), with `inputs`, a `staleness` script and a
  `refresh` workflow. `[[pin]]` sends a `task` to a `lane` or a `kind`. Two tasks whose `areas`
  tags overlap are not worked on together unless an `[[exempt]]` entry lists the tag in `tags` (or
  the tasks in `tasks`). `owner = "top"` (default) makes a task's top-level task its owner, `"self"`
  makes every leaf its own; `on_interruption` is `ask` or `resume`; `dispatcher` names the
  dispatcher workflow (default `lanes`); `[locations]` sets `worktree_root` and `dirs_root`. An
  unknown key or a bad value is refused, with its line, when the table lands. A project with no
  table has one kind `default` with one lane. The table is read at the project's verified commit.
- **Bindings and tokens.** A kind's `binding` gives its lanes `env` values, named `dirs` (below
  `<project folder>/lanes/<lane>/<name>` unless `[locations]` or the profile say otherwise),
  `trees` (`repo`, `mode` of `fresh` or `persistent`, `location`, a `base_tree` with `dirs`) and
  `floors`. Values in `env` may use these tokens: `{lane}`, `{kind}`, `{lane_index}`, `{project}`
  (the first 12 hex digits of the project id), `{repo}`, `{live_lanes}`, `{cpus}`, `{dir.<name>}`,
  and one floored integer division of two numeric tokens or integers, such as `{cpus/live_lanes}`,
  which is at least 1. An unknown token is refused when the table lands.
- **Window mode and host mode.** One process holds a project's writer. A window that opens the
  project first holds it (window mode); `bongos lanes start` from a shell, with or without a
  display, starts an engine host, a headless process that holds the writer and runs the lanes
  (host mode; its log is `engine-host-<id>.log` in the logs folder). A window opened while a host
  runs attaches to it as a client and shows the same lanes at once; closing it leaves the lanes
  running. `lanes: start` in a window that holds the writer shows a summary of what will run, asks
  you to confirm, and then hands the writer to a new host; the window becomes a client. Closing the
  last window while lanes run in it does what `lanes.on_last_window_close` says (`ask`, `keep` or
  `stop`). A host exits once it has had no client, no active run and no lanes' run for
  `lanes.host.idle_exit_seconds` (300). The lanes' run lasts until the lanes are stopped or reach
  their bound; with `lanes.exit_when_idle` true it also ends once every lane is idle and nothing
  is left to take (no task that could still become ready), so the host then exits. A killed host's
  runs come back interrupted and wait on you (`lanes.on_interruption` or the table's), or are
  resumed once with `resume`; no run is resumed twice.
- **Keys.** `C-c f L` is the prefix: `L` shows the Lanes view, `s` starts, `S` stops, `p`
  pauses a lane, `c` resumes, `d` shows a dry run (what each lane would take next, and why the rest
  wait), `j` shows what a lane would take next (it only prints; it changes nothing), `o` adopts a halted or stopped task for a free lane (you
  pick the task, the lane and give a reason, which goes in the task's history) and `a` accepts the
  current task graph as the recorded one. Every command is also in the palette (`lanes: ...`). The
  keys are for the Emacs keymap. A lane whose run fails is halted until you adopt its task, resume or
  stop it.
- **The command line.** `bongos lanes start [--within <task>]`,
  `bongos lanes stop [<lane>]`, `bongos lanes pause <lane>`, `bongos lanes resume <lane>`,
  `bongos lanes status [--json]`, `bongos lanes dry-run [--json] [--lane <lane>]`,
  `bongos lanes pick --lane <lane> [--json]`, `bongos run <workflow> --task <id|path>
  [--queue]`, `bongos host status` and `bongos host stop [--now]`. `--project <name|id|path>` picks the
  project; without it the project whose folder holds the current directory, else the only one.
  Each command goes to whichever process holds the writer. With no writer, `lanes start` and `run`
  start a host; `status`, `dry-run` and `pick` read the project's state without one; the others say
  nothing is running. `bongos run` starts a hand-started run, never a lane run, in a window or a
  host. `trigger`, `queue` and `pool` are described under "Pools, queues and triggers"; `profile` is described under "Project profiles".
- **`status --json`.** A document with `schema` (`"lanes-status 1"`), `project`, `header` and
  `lanes`. `header` has `dispatcher` (`not started`, `running`, `pausing` or `ended`), `lanes`,
  `running`, `idle`, `waiting`, `paused`, `stopped`, `halted`, `table_commit` and `table_wait`. Each
  lane has `id`, `kind`, `state` (`running`, `idle`, `paused`, `stopped`, `halted` or `waiting`),
  `reason`, `task`, `goal`, `run`, `workflow`, `run_lifecycle`, `job_started` and `jobs_done`; a field
  with no value is `null`. `master_split` appears only while master is split. New fields may be
  added without a new schema name.
- **Exit codes.** 0 done; 1 refused (the message is on stderr); 2 usage error or project not
  found; 3 the host could not start (the path of its log is printed); 4 protocol or version
  mismatch (stop the host with `bongos host stop` when its jobs end, then run the command again).
- **Settings.** All under `lanes`, user level: `enabled` (true), `reevaluate_interval` (60
  seconds between looks for work), `exit_when_idle` (false), `on_interruption` (`ask`),
  `on_last_window_close` (`ask`), `dry_run_limit` (12),
  `staleness_timeout_seconds` (60), `save_max_file_bytes` (10485760), `pipelining` (true; while off a project's `[pipeline]` table is read and ignored) and `host` with
  `idle_exit_seconds` (300), `start_timeout_seconds` (15), `handover_timeout_seconds` (1800) and
  `log_max_bytes` (1048576). A lane run waiting on a person shows a desktop notification only
  while `notifications.enabled` (false) and `notifications.lane_gates` (true) are both on. The
  old `lanes.desktop_notifications` setting migrates to the notifications settings: true turns
  `notifications.enabled` and `notifications.lane_gates` on, false turns `lane_gates` off.
- **In the Lanes view.** On the row at point: `enter` opens the run's record (`run.toml`), `t`
  focuses the task, `p` pauses, `c` resumes, `S` stops the lane, `o` adopts, `d` shows a dry run
  and `g` refreshes. A lane job runs in the lane's own trees. `dry-run` and `pick` are served by
  whichever process holds the writer (a running host answers them), and `lanes start` carries
  `--until`, `--max-jobs` and `--unattended` to the host.

## Step pipelining

Step pipelining lets lanes work one step ahead along a chain of tasks that wait on each other. With
`a -> b -> c`, a free lane starts `b` on top of `a`'s unmerged code once `a` is in review, merges
`a`'s review fixes forward into `b` while it works, and starts `c` only once `a` is done and `b` is
in review. It is the same on a developer's machine and on a hosted runner.

- **The switches.** Two things must be on. `lanes.pipelining` is a user setting, on by default;
  while it is off a project's `[pipeline]` table is read and ignored. The project's
  `definitions/lanes/lanes.toml` has a `[pipeline]` table with `enabled` (false when the table is
  absent), `safe_point_wait_seconds` (120: how long a merge waits for a running node before the
  agent is asked to stop at a safe point) and `remote_poll_seconds` (60: how often a runner looks
  at its parent's pushed branch). The Work settings page has a switch for the project that flips
  `[pipeline] enabled` and lands the edit as you (`lanes: toggle pipelining`; no key is bound to
  it). A task or a group opts out with `pipeline = false` in its `task.toml`.
- **What works ahead.** Normal work always comes first: only a lane with nothing else to take
  works a leaf ahead. The leaf waits on an `after` or `stacked_on` edge to one sibling that is in
  review and has a branch; the sibling is not itself worked ahead and its own edges are done; the
  area rule and the workflow limit apply as for any job of the leaf. The lane starts the leaf
  itself, on a branch cut from the parent's branch, and records the parent in the leaf's
  `work_ahead_parent`; it does not take the owner of the leaf's top-level task. A rule that lists
  `ready` or `in-progress` still matches the leaf, though it is blocked. A task you started by
  hand keeps the normal rules, and the ship todo of a worked-ahead leaf waits until its parent is
  done.
- **Forward merges.** Whenever the parent's branch moves (a review fix, say) its new commits are
  merged into the leaf's branch: merges only, never a rebase or a forced update. With no run on
  the leaf the merge goes into its branch; between two nodes, into the run's tree, with a notice
  for the next node; while a node runs, the node is handed a notice and a marker and the agent's
  hook merges at its next stop (a node with no hook gets the notice at the start of its prompt).
  The agent is told the parent's new commits, the files they changed and any conflicts, without
  being restarted. A conflict is left for the agent to resolve; a run whose node ended without
  resolving it halts with "forward merge conflict unresolved: <files>". A merge that changed
  files after the leaf's review ran reopens the review, with the files in the task's history.
- **The parent changes.** If the parent is halted, cancelled, split or rewritten, the leaf's
  record becomes "parent changed": nothing is merged, the live run pauses at its next node
  boundary and no new job of the leaf starts. `lanes: resolve parent change` asks for the leaf and
  then to continue, rebase onto the default branch, or park it.
- **Landing.** When the parent is done the lane makes the last merge from the branch the parent
  landed on (the default branch, or the group's), the leaf is based on it, `work_ahead_parent`
  clears, its pull request is retargeted to that branch (`gh pr edit --base`), its record is
  deleted and its history says "its parent landed: now based on <branch>".
- **In the Lanes view and the dry run.** A lane row working ahead says "working ahead: <task> on
  <parent>, up to date" (or how many parent commits are not merged yet), or "parent changed: <why>"
  with a button for `lanes: resolve parent change`; the header counts "N working ahead, M parent
  changed". `lanes: dry run` says under each waiting task "work ahead: yes on build-1" or "work
  ahead: no (the parent is not in review)", and `bongos lanes dry-run --json` has them as
  `work_ahead`.

## Graph edits and the rebalancer

A workflow can change the task graph of a project: create, change, move and remove tasks, and add
or remove the edges between them. Everything here is on by default; set `graph_edits.enabled` to
false in user settings to turn it off.

- **The declaration.** A workflow that edits the graph says so in its `workflow.toml`, in a
  `[graph_edits]` table with `scope`, `land_at` and `projects`. `scope` is `none` (the default when
  the table is absent), `own-subtree` (the run's task and what is under it), `own-project` or
  `projects`. `land_at` is `step` (the default: each edit lands when its node ends) or `run-end` (the
  edits are staged and land as one change when the run succeeds). `projects = ["website"]` is
  allowed only with `scope = "projects"`. A node that returns an edit has an output field of type
  `graph_edits`; a workflow with no declared scope that has such a field is refused when it loads,
  and an edit returned without a declaration fails the node with "graph edits not declared".
- **A scope that reaches another project** shows `<workflow>: <scope>` and one line per project
  (`can edit the task graph of: <name> (<why>)`) in the summary before the run starts; Enter
  confirms, and the confirmation is kept for that definition.
- **The operation format.** A `graph_edits` value is `{ "project": <id>, "ops": [ ... ] }`
  (`project` is optional). Each op has an `op` of `create` (`parent`, `goal`, and optionally `ref`,
  `work_kind`, `areas`, `size`, `repositories`, `todos`), `set` (`task` and any of `goal`,
  `work_kind`, `size`, `areas`), `move` (`task`, `parent`), `remove` (`task`, with its subtree),
  `add_edge` or `remove_edge` (`from`, `to`, `kind` of `after` or `stacked_on`; `add_edge` also takes
  `unblock`). A task is named by its id or by `"@<ref>"`, the `ref` of an earlier `create`. Edges
  join siblings only. An edit that is refused (outside the declared scope, a cycle, a task that has
  runs, an unknown task) writes nothing and fails the node, and the failure is not retried; a cycle
  names its chain (`cycle: a -> b -> a`). An accepted edit is made in a working copy and landed
  like any project change.
- **The rebalancer.** When a change lands in a project that has a lane table, a `rebalance` check
  compares the graph with `definitions/lanes/stamp.toml`. A graph with nothing to fix takes the
  fast path: no agent runs, and the stamp is refreshed in the same change. Untagged tasks (no area,
  own or inherited, while a lane kind uses areas), leaf tasks with no size and leaves above
  `max_size` run the `rebalance` workflow instead: it analyzes, proposes through an agent node and
  checks the proposal with the `rebalance-verify` node, which answers `ok` or `revise` (every
  problem listed; at most two passes). `bongos lanes dry-run` says "graph changed since the stamp:
  ..." (naming what was added, changed or removed) while the stamp is stale.
- **The override.** `project.toml` has a `[rebalance]` table: `max_size` (unset), `report_top_tags`
  (5), `on_landing` (true; false turns the check off) and `workflow` (`rebalance`; name another
  workflow, which must have a `rebalance-verify` node, and which needs `workflows.enabled`).
- **Several repositories.** A task lists its `repositories`. A run's node sees each tree as
  `BONGOS_WORKTREE_<REPO>` (the name upper-cased, other characters `_`; two names that give the same
  variable are refused). The `merge` node merges the task's repositories, or those in `with.repos`.
  When one fails after another has merged, the node takes its `partial` route (`result = "partial"`,
  with `merged` and `failed` when the node declares them) or else fails as "partly landed" (for
  example "app merged, docs failed"). `repository: show trees` shows each tree of the task.
- **Keys.** `C-c f L b` `graph: rebalance` runs the rebalancer now; `C-c f L e` `graph: show edits`
  lists pending and landed edits, newest first (`enter` opens the run, `g` refreshes, `l` the landing
  view); `C-c f L r` `repository: show trees`. `graph: dump` is a debug command with no key.

## Dependencies across tasks

A task can wait on a leaf or a step of another task, not only on a sibling.

- **Adding an edge.** `task: add edge` (`C-c w e`) picks the task to wait on, and a step of it if
  you want one. The waiting task shows `needs <task> / step N`. `task: remove edge` (`C-c w E`)
  takes it away.
- **Blockers.** `task: show blockers` (`C-c w W`) lists what a task is waiting on.
- **Lanes.** The lane picker holds a leaf behind its blockers and reports the reason, a
  dependency or a shared area, so you can see why it has not started.
- **Landings.** A landing that would remove a blocker is refused.
- **Cycles.** An edge that would close a cycle is refused, and the message names the chain.
- **Setting.** `work.cross_task_edges` is on by default. Set it to `false` to allow edges between
  siblings only.

## Task group branches

A group of tasks can own a git branch. Every step under it is cut from that branch and lands back
into it, so the group's work stays together until one pull request takes all of it into the default
branch.

- **Declaring it.** `task: own branch` (`C-c w g B o`) gives a group its branch: it asks for the
  branch name (the repository's branch template on the group's name) and for how steps land,
  `direct` (a merge commit pushed to the group branch) or `pull-request`. It refuses a name the
  remote already has. A group's `task.toml` can also name a design workflow, which creates the
  group's steps and their edges in one change, and a finish workflow.
- **Updating.** `task: update group branch` (`C-c w g B u`) asks a lane to merge the default branch
  into the group branch. A merge commit does it, so no step's branch is ever rewritten, and a
  conflict goes to the update workflow's agent.
- **Finishing.** `task: ship group` (`C-c w g B s`) runs the group's finish once every step has landed
  or been cancelled: it updates the group branch, checks that each step is in it and opens the one
  pull request into the default branch. It names a step that is still open. When no lanes run in
  this window and the group's records are local, it starts the finish itself; otherwise it leaves
  the request and the next free lane takes it.
- **Landing checks.** A step's landing into the group branch runs the `run = { check = ... }`
  entries of the project's `[[landing.checks]]` only. Other kinds (a script, a schema) are skipped,
  and the log names them.
- **The pull request.** `task: open group pull request` (`C-c w g B p`) opens the group's pull
  request, or says why there is none yet.
- **Setting.** `task_groups.branches` is on by default; `false` turns every one of these commands
  off. `task_groups.landing`, `landing_retries`, `update_when_behind` and `refresh_interval_seconds`
  set the defaults that a project's `[task_groups]` table and a group's own `[group_branch]` table
  can override.

## Pools, queues and triggers

Pools make jobs and runs wait for a shared thing (the build tree, one compile slot, a GPU), queues
hand lanes work that is not a task, and triggers start runs or push queue items when a time comes
or something happens. All three are declared by a project and are on by default
(`pools.enabled`; set it to `false` and nothing waits on a pool, the folders are not read, and
`bongos trigger`, `queue` and `pool` say "pools are off (pools.enabled)"). A project that declares
nothing has no pool, queue, trigger or hook, and nothing waits. The words need `lanes.enabled` too.

- **Declarations.** Three files of the project repository, each with `schema = 1`; a missing file
  declares nothing, an unknown key or a bad value is refused with its line when the change lands, and
  a name matches `[a-z][a-z0-9-]*` and is unique within its file.
  - `definitions/pools/pools.toml`, one `[[pool]]` each: `name`, `title`, `kind` (`slots`, `rw`,
    `mutex` or `guard`), `scope` (`project`, the default, or `machine`: one pool shared by every
    project on the machine), `size` (`slots` only, at least 1; a `mutex` is a pool of 1), `guard`,
    `settle_seconds` (how long a guard must keep passing; else `pools.guard_settle_seconds`),
    `hold_while_waiting` (a run keeps the pool across a gate or question), `max_hold` (such as
    `4h`; a longer hold is flagged in the Lanes view; else `pools.max_hold`) and `releasable`. A
    `rw` pool is held shared by many readers or exclusively by one writer, and a waiting writer
    blocks new readers. A `guard` is exactly one of `{ free_memory_gb = 4 }`,
    `{ free_disk_gb = 20, path = "<path>" }` and `{ script = "pools/scripts/check" }` (a script of
    the project's definitions: exit 0 passes, the first line it prints is its reading); a `guard`
    pool is only that condition. A machine pool takes a memory or disk guard with a literal path.
  - `definitions/queues/queues.toml`, one `[[queue]]` each: `name`, `title`, `item` (the fields,
    `{ test = { type = "text" }, task = { type = "task", optional = true } }`, with the types `text`,
    `number`, `bool` and `task`), `task_field` (the `task` field: an item that sets it runs on that
    task), `max_attempts` (else `queues.max_attempts`, 3), `on_exhausted` (`notify`, the default, or
    `stop`, which stops the lane) and `unattended`. Items are pushed (by a person, `bongos queue push`,
    a program step or a trigger) and are `open`, `claimed`, `done`, `exhausted` (every attempt failed)
    or `closed`. A failed attempt is counted and the item opens again until it is exhausted;
    `queue: requeue` opens an exhausted or closed item again with its attempts at 0.
  - `definitions/triggers/triggers.toml`, one `[[trigger]]` each: `name`, `title`, `on`, `action`,
    `catch_up` and `unattended`. `on` is exactly one of `{ timer = { at = ["03:00"], days = ["mon"] } }`
    (local times, every day without `days`) or `{ timer = { every = "15m" } }` (`m`, `h` or `d`,
    at least a minute), `{ queue = "fixes", consume = true }`, `{ all_done = { work_kind = "feature" } }`
    or `{ all_done = { under = "<task id>" } }` (fires when the last matching task is done, and again
    only after one is not), `{ task_done = "<task id>" }` and `{ run_ended = { workflow = "release
    check", result = "failed" } }` (`succeeded` or `failed`). `action` is exactly one of
    `{ workflow = "name", task = "<id>", repo = "app", base = "main", merge_into = "release", inputs = {
    ... } }` (with `task` the run is on that task; with `repo` it runs on a run branch of that
    repository; with neither it has no code tree), `{ push = { queue = "fixes", fields = { test =
    "literal:text" } } }` and `{ dispatcher = {} }` (start the lanes). A timer's slot that passed
    while no process wrote the project fires once when it is within
    `triggers.scheduled_tolerance_minutes` (30) of now, and is otherwise recorded as missed, unless
    `catch_up` is true.
- **In the lane table.** `pulls` on a `[[kind]]` makes its idle lanes take queue items:
  `pulls = [{ queue = "fixes", priority = "before_picker", workflow = "fix release", repo = "app",
  base = "main", merge_into = "queue/fixes", inputs = { failing = "item.test" }, unattended =
  false }]`. `priority` is `before_picker` (at each pick of a lane, an open item is checked before the picker; a lane that already picked a task keeps it, and an item pushed meanwhile is taken at its next pick) or `after_picker` (only
  when the picker has nothing); `inputs` map workflow inputs to `item.<field>`; an item with no task
  needs `repo`, or the binding needs `trees`. `[kind.binding] pools = ["jobs"]` holds those pools for
  the whole of each job of the kind (a lane that waits for one is `waiting`, its reason names the pool
  and what holds it). `[kind.binding.hooks]` runs scripts at `before_job`, `after_job`, `during_job`
  (with `every`) and `tree_created`: `before_job = { run = "lanes/hooks/pre.py", needs = ["disk"],
  timeout = "10m" }`; the script is a Python file of the project's definitions run as a program step
  with `BONGOS_LANE`, `BONGOS_LANE_KIND` and `BONGOS_LANE_DIR_<NAME>` in its environment, working in the
  lane's tree (else its first named directory); a failing `before_job` keeps the job from starting. A
  hook runs only where a program may run (an OS sandbox, or `workflows.programs.unsandboxed` set to
  `allow`).
- **`needs`.** One grammar wherever a pool is named: in a lane binding's `pools`, a workflow node
  (`needs = ["compile"]`), a task check and a hook. An entry is a pool name or `{ pool = "jobs",
  mode = "exclusive" }` (`mode` is `shared`, the default, or `exclusive`, for `rw` pools only) or `{ pool =
  "compile", count = 2 }` (`count` for `slots` pools only, at most the pool's size). A node waits for
  its pools before its process starts; the wait costs no time cap and holds no session. A hold is
  tied to the node's process: when that process dies the next waiter is granted within one poll
  (`pools.poll_interval_ms`, 1000).
- **The command line.** `bongos pool status [--json]`; `bongos queue push <queue> --field
  name=value ... [--unattended on|off]`, `bongos queue list [<queue>] [--state open|claimed|done|
  exhausted|closed] [--json]`, `bongos queue requeue <queue>#<n>` and `bongos queue close <queue>#<n>
  --reason <text>`; `bongos trigger fire <name> [--scheduled]` and `bongos trigger list [--json]`.
  `--project` and the exit codes are those of `bongos lanes`. Each command goes to the process that
  holds the writer, so a push shows in `queue list` at once. With no writer, `trigger fire` and
  `queue push` start an engine host; `list` and `status` read the project's state and start nothing;
  `requeue` and `close` change nothing and say so. `trigger fire` fires by hand and writes neither the
  slot nor the last firing; with `--scheduled` (what an operating system timer calls) it fires the
  latest slot within the tolerance, and outside every slot it only records the call. A project that
  is not on this machine is recorded in `scheduled-misses.jsonl` in the state folder.
- **`pool status --json`.** `schema` is `"pools-status 1"`, with `project` and `pools`. Each pool has
  `name`, `scope`, `kind`, `size`, `guard`, `holds` and `waiters`. A hold has `id` (`pool#ticket`),
  `holder`, `owner` (the run), `level`, `project`, `since` (milliseconds), `need` and `process` (the
  pid, or `null`); a waiter has `position` (1 is next), `ticket`, `holder`, `owner`, `project`,
  `since` and `need`.
- **`queue list --json`.** `schema` is `"queue-items 1"`, with `project`, `queue`, `state` (the filters
  asked for) and `items`. An item has `id`, `queue`, `seq`, `ref` (`fixes#3`, which `requeue` and
  `close` take), `fields`, `state`, `attempts`, `claim` (`by`, `run`, `since`), `failures` (`attempt`,
  `run`, `reason`, `at`; the last `queues.failures_kept`), `pushed`, `ended` (`by`, `at`, `why`),
  `unattended` and `refused`; a field with no value is left out.
- **`trigger list --json`.** `schema` is `"triggers 1"`, with `project` and `triggers`. A trigger
  has `name`, `title`, `on` (`kind` and its details), `action` (`kind` and its details), `unattended`,
  `next_slot` (null from a read of the state with no writer), `last_slot`, `last_fired`, `last_run`,
  `last_result`, `firing` and `history` (the last five: `at`, `firing` of `scheduled`, `event`,
  `manual` or `missed`, `slot`, `by`, `run`, `result`, `note`). New fields may be added without a
  new schema name.
- **Keys and settings.** In the Lanes view the Pools, Queues and Triggers sections list the holds
  and waiters in order with their times (a hold past its `max_hold` is flagged), the queues' items
  and the triggers' next slots; `enter` on a row does its section's action. With the Emacs keymap,
  `C-c f L q` shows a queue (in it `enter` expands an item's failures, `a` pushes, `Q` requeues
  and `k` closes the item at point, `o` opens its run and `g` reads the queue again), `C-c f L Q`
  requeues an item, `t` shows the triggers, `f` fires one, `z` releases a hold by hand (after asking, and the holder keeps
  running) and `h` shows the hooks; every one is also in the palette (`queue: ...`, `trigger: ...`,
  `pool: release`, `pool: dump`, `hook: show`). Settings, user level: `pools` (`enabled` true,
  `machine_store_dir`, `poll_interval_ms` 1000, `lock_timeout_seconds` 10, `mixed_head_seconds` 60,
  `guard_interval_seconds` 5, `guard_settle_seconds` 5, `guard_script_timeout_seconds` 30, `max_hold`
  none), `queues` (`max_attempts` 3, `failures_kept` 10, `links` true, `fix_scope` true, see Fix item
  areas), `triggers` (`keep_host_alive` false,
  `scheduled_tolerance_minutes` 30, `history_limit` 50, `preflight_timeout_seconds` 120) and `hooks`
  (`timeout_seconds` 900, `output_tail_kb` 16).
- **Fix queue links.** A queue item (a fix) can be linked to tasks and to other items of its own
  queue, so a fix runs in order with the work around it. `bongos queue push <queue> --field name=value
  [--after <ref>]... [--before <ref>]...` pushes an item with its links, and `bongos queue link
  [<item>] [--own] [--after <ref>]... [--before <ref>]...` adds links to an open or claimed item
  (`--own` names the item of the run that calls it, through `BONGOS_RUN_ID`). A link names an item of
  the same queue (`fixes#3` or `#3`), or a task by id or by a folder name that matches one task. There
  is no command to remove a link; `queue close` ends the item and with it its links. `--after X` means
  the fix waits until X is done (or closed); `--before X` means X waits until the fix is done. A
  fix that comes before a task holds that task: no lane starts it while the fix is open, claimed or
  exhausted. Lanes take fixes before the picker, oldest first, so three fixes with no links run on three
  free lanes at once. `queue list --json` shows each item's `before` and `after` links (`kind` of
  `task` or `item`, `id`, `name`) and, with a task graph, `waits` (why it waits, like `after fixes#2`),
  `holds` (the tasks it holds), `notes` and a one-line `text`. `bongos lanes dry-run` shows the pick as
  the lanes would make it; the editor's dry-run buffer also lists each waiting fix and each held task.
  A push or link is refused (exit 1, the reason on stderr, nothing written) when `queues.links` is off,
  the queue is not declared, an item or task named does not exist or names several, a link points at
  the fix itself, or the links make a cycle (`A` after `B` and `B` after `A`), or the item is done or
  closed. A fix that fails `max_attempts` times is exhausted: it keeps holding the tasks and fixes
  linked to it, and the engine host (or an attached window) shows a notice that it was exhausted and
  what it holds. `queue requeue` gives it new attempts; `queue close <item> --reason <text>` releases
  everything that waited on it. With `queues.links` off no fix holds a task and a push or link with
  links is refused. Known limit: under a remote (hosted) authority an `after` link to an item that is
  in no declared queue is never satisfied, so that item waits forever (a local project treats a
  missing item as done); a push cannot make such a link, so it arises only when a queue is removed
  from the declarations after the link was made. Close the item to release it. Update warning: old
  versions ignore links, so a rolling update across machines or lanes that run different versions
  runs linked fixes out of order. Stop and restart every lane and host together (a full restart).

### Fix item areas

A fix item carries the area tags and path globs it touches, so it waits for the work in flight
that it would collide with and for nothing else. The user setting `queues.fix_scope` (on by
default) turns this on; with it off no area is derived from a task or changed files, pulls take fixes oldest
first, no path waits apply and hosted jobs record no changed files. A push still stores a note (the
areas given, or `none were given`). The push fields and the scrub below work either way.

- **The rule.** One rule places every fix, whoever files it. Areas or paths given by the filer win
  whole: `bongos queue push fixes --field reason=... --areas billing --paths 'crates/billing/**'`,
  `with = { areas = [...], paths = [...] }` on a `queue-push` node, or `areas` and `paths` in the
  agent tool's push. Nothing is derived or merged with them. When none are given, they are derived:
  the areas are those of the task the failure belongs to (its own and its parents'), and the paths
  are the `key_inputs` of the failing check. A self-healing stop names its task, a flaky-test
  sighting its task and check, and a failed trigger run its task (most have none). When neither is
  known the fix carries no areas. At most 64 areas and 256 paths are kept; the note counts the
  rest.
- **The note.** The fix keeps a note of where its lists came from, shown on its queue row: `areas
  given`, `areas derived from task Invoice export; paths from the inputs of check unit-tests`, or
  `no areas: ` and why (`the filer did not know them`, `none were given`, `the task graph could not
  be read`). Two pushes that fold into one item (`dedupe`) keep the first note.
- **Unplaced fixes.** A fix with neither areas nor paths is unplaced. It never waits for a task
  group, and it does not start ahead of a fix that has areas or paths until it has waited one aging
  period (`caps.aging_minutes` of `github.toml` on a hosted pass, 60 minutes for local lanes); then
  it goes by age. With every fix unplaced the order is oldest first, as before.
- **Waiting for a group.** A fix waits while a started task group that is not finished has a leaf
  in one of its areas, and says so (`fixes#3 waits: waits for task group Invoice export (area
  billing)`). `bongos lanes status` lists these lines under `fix`, and `fix_waits` in `--json`
  (for a project run on GitHub it does not list waits caused by other jobs' groups);
  `github status` shows the last pass's, and `fix_waits` in `--json`.
- **Path waits.** After a hosted job pushes a task's branch it records the files the branch changed
  since its merge base with the default branch (`hosted/changed-<task>`, at most 2000 names; a
  longer list meets every path). A fix with paths waits for a started group whose leaves' records
  name a file one of its globs matches (`(path crates/billing/**)`); until a group has a record the
  line says `paths not checked against task group <name>: no changed files recorded yet`. The
  dispatcher's pass deletes the records of tasks that finished or left the graph. Local lanes do not
  check paths.
- **Parked groups.** A group whose every open leaf is parked or halted holds no fix, however wide
  the fix's areas. A fix whose areas were derived from a task never waits for a group that shares a
  leaf with that task: it is the fix of that task. A fix with given areas waits for any group they
  meet.
- **Secrets.** On a hosted job every field, area, path and note of a queue item is scrubbed of the
  job's secrets before it is written, so a pushed path that holds a token is stored with `<secret>`
  in its place. Repository names stay.

## Unattended runs

Unattended runs carry workflow runs on when nobody is there to answer. A run stopped by the machine or
the account waits instead of failing; a question with a default is answered with that default and
recorded as a decision; and a step that meets the stop list ends blocked. `unattended_runs.enabled`
(on by default) turns this on; while it is off, runs behave as before and `wait` and `decision` are
refused.

### Failure classes

Every failed node or run has one reason from a closed list, and each reason belongs to a class:
`definition` (the definition's text is the likely cause, such as an invalid output or a pool that can
never be granted), `task` (the task or its content, such as a merge conflict or unmet checks) or
`environment` (the machine or a service around it). The run view shows the class as a word.

Only environment failures become waits:

- a usage limit, the network, an MCP server or a pool that never frees waits and is rechecked;
- a disk below its floor is cleaned up, up to `wait.cleanup_tries` (3) times, then asks a person;
- a reason the workflow declares in `[failure_reasons]` waits, cleans up or asks, as declared;
- every other environment reason (an agent CLI logged out, a missing interpreter, a policy hook that
  did not run) asks a person.

### Waits

A waiting run appears in the Ledger's Waits tab, under "Waiting on environment", with its reason, its
age and the time of its next check. Rechecks run every `wait.recheck_seconds` (60).

- **Usage limits.** The limit belongs to the runner's account, so one record per runner holds it, and
  no agent step starts on that runner, in any project, while it is in the future. The time is the
  reset the agent stated plus `wait.usage_margin_seconds` (60), or `wait.usage_retry_minutes` (15) when
  none is stated. The wait is checked every `wait.usage_chunk_minutes` (5); once the time has passed,
  one probe per runner clears the record for every waiting run. A wait asks a person when the reset is
  more than `wait.usage_ceiling_hours` (24) away or the node has resumed `wait.max_resumes` (12) times.
- **Long waits** (older than `wait.long_hours`, 6) are marked only; they never fail or heal.
- **Holds.** A waiting run releases its pools declared releasable at once, and every hold after
  `wait.hold_limit_minutes` (30).
- **Cleanup** runs the `cleanup` hook of the lane binding. Without one, a disk wait asks a person.
- **Probes.** A probe rechecks a wait now instead of at its next check. Probe a run, a lane or a trigger
  from a shell with `bongos wait probe <run>`, `bongos wait probe --lane <id>` or
  `bongos wait probe --trigger <name>`. In the Ledger, `e` probes the selected row, and `C-c f S e`
  rechecks now (`wait::ProbeNow`).

### Tool-call policy

Each agent step runs under a `PreToolUse` hook (`bongos --policy-hook`) that decides every tool call
against the step's rules. `policy.mode` is `enforce` (the default: a refused call is refused and a
stop ends the session) or `audit` (the hook logs what it would do and allows every call, stops
included). Each rule's action is `count`, `ask_once`, `refuse` or `stop`; when several rules match a
call the strongest wins, in that order.

Rules come from the project's `policy/default.toml`, a workflow's `[policy]` table and a node's
`policy` key, and nothing in a lower layer removes a rule from a higher one. Every agent step also gets
built-in rules. A command rule checks each simple command of a Bash command line; a line that does not
parse, or whose program is a variable, is refused under any command rule. `C-c f S o` opens the policy.

### Stop list

The stop list (`unattended.stop_list`) names what an unattended run never decides alone. A step that
meets an item ends blocked, not failed, and waits for a person. Three items are always on: a secret
(`secret`), a third fix round (`fix-rounds`, after `unattended.max_fix_rounds`, 2) and deleting more
files than the task plans (`deletions`, up to `unattended.max_deletions`, 20). Two shipped items may be
dropped in `unattended.stop_list.drop`: `merge-unresolved` and `permission-no-route`. A project adds
its own items to `unattended.stop_list.items`, each with an `id` and a `text`.

### Model routing

The routing table is `routing/routing.toml` in the project (`unattended_runs.routing.table`). It is read
from the project's verified commit, so a new commit gives the next try the new table without a restart.
A table declares its tiers, `[tiers.<name>]`, lightest first, each with a runner, model and effort, and
its `[[rules]]`, which pick a tier by `step_kind`, `risk`, `task_kind`, `areas` or `pass_rate_below`
(the first-try pass rate of the lightest tier for the step's kind; with no history a rule never
matches). A node's explicit tier wins over the rules. A step no rule matches runs on the node's own
runner and model.

- `ceiling` (`unattended_runs.routing.ceiling`) holds any tier above it down to the ceiling; `null`
  means the heaviest declared tier.
- `escalate` (`unattended_runs.routing.escalate`, on by default) lets a failed step retry on a heavier
  tier.

### Decisions

When an unattended run would have asked a question that has a default, it takes the default and records
a decision with the step and the alternatives it rejected. It also posts a `decision-default` item to
the inbox. `bongos ledger decisions` lists them, pending first.

- **Accept** (`y` in the Ledger's Decisions tab, `C-c f S y`, `bongos decision accept <id>`) agrees with
  the default.
- **Overturn** (`Y`, `C-c f S Y`, `bongos decision overturn <id> <option>`) says another option should
  have been taken. It makes a rework change under the decision's task. That change lands only through
  your own landing or `project: approve`; it is never landed by the run.

### Ledger

`C-c f S g` opens the Ledger, which reads the project's state and works without a running host. It has
four tabs:

- **Jobs**: one row per job, newest first. `enter` expands a job to its steps, its judge and its probes.
- **Waits**: three groups, "Waiting on you", "Waiting on environment" and "Waiting on work". An item in
  two groups is listed in both.
- **Decisions**: pending decisions first, then the reviewed ones.
- **Samples**: the latest machine samples (load, memory, swap, I/O, free space) with a sparkline of the
  last hour. Samples are written every `ledger.sample_seconds` while a lane runs, and deleted after
  `ledger.sample_retention_days`.

From the command line, `bongos ledger jobs [--since <time>] [--json]`, `bongos ledger waits [--json]`,
`bongos ledger decisions [--json]` and `bongos ledger throughput [--hours <n>] [--json]` print the same
rows. `throughput` counts finished work items per hour per lane, each lane's idle gaps with their
reasons, and routing suggestions; `C-c f S T` opens it.

`C-c f S i` runs the progress report: a summary of the ledger, answered in at most ten lines by an
agent that has no tools. The summary is built from ledger rows only, so no log or transcript reaches it.

### Keys

Commands under `C-c f S`, in the Emacs keymap:

| Key | Command |
|---|---|
| `C-c f S e` | Recheck the waits now (`wait::ProbeNow`) |
| `C-c f S o` | Open the tool-call policy (`workflow::ToolPolicy`) |
| `C-c f S g` | Open the Ledger (`ledger::Show`) |
| `C-c f S T` | Open the throughput report (`ledger::ThroughputReport`) |
| `C-c f S y` | Accept a decision (`decision::Accept`) |
| `C-c f S Y` | Overturn a decision (`decision::Overturn`) |
| `C-c f S i` | Run the progress report (`supervision::ProgressReport`) |
| `C-c f S b` | Explain why an item waits (`wait::Explain`) |

Keys in the Ledger view: `tab` and `shift-tab` move between tabs, `enter` opens a row (expands a job),
`e` probes the wait now, `a` answers the question the run waits on, `y` accepts a decision, `Y`
overturns it, and `g` refreshes.

## Wait graph and starvation

The wait graph records what every waiting thing waits on: tasks, runs, lanes, pool holds and requests,
and queue items. It reads the lane picker, the pools and the runs, and says for each waiting item
whether what it waits for will arrive:

- **will arrive**: it waits for running work, a timer or a run that can still finish.
- **needs you**: the chain ends at a person, such as a gate, a question or a halted task.
- **cannot arrive**: nothing can finish it, for example a cycle of waits, a pin to a lane that is not in
  the lane table, or a task no dispatch rule gives a workflow. The row says why and names the chain.

The verdict shows beside the wait text in the Blockers buffer, the Lanes view, the Runs panel and
`bongos lanes status`. `C-c f S b` (`wait: explain`) opens the full chain of one item in a read-only
buffer, and `bongos wait explain <item>` prints the same (`--json` for data). In the Blockers buffer it
explains the blocker at point. A cycle lists the commands that break it, such as `task: drop` on the
holder, an `[[exempt]]` entry in the lane table, or `pool: release`; bongos only names them and never
runs one.

The `starved` watcher (see "Watchers") raises one alert for a cycle, and one for an item that cannot
arrive for over `supervision.watch.starved_minutes` (60 by default) or that needs you for longer than
its run should. The alert names the item, its chain and its age, and comes again after
`supervision.watch.repeat_minutes` while it holds. An item that will arrive never raises it.

`wait_graph.enabled` turns the graph on. It is on by default; with `"wait_graph": { "enabled": false }`
nothing is collected, the rows keep their plain wait text and `wait: explain` says the graph is off.

## Supervision

`supervision.enabled` is on by default. It enables the supervision commands, settings and checks,
including the roll marks. It does not start the watchers by itself (see "Watchers"). Healing has its own
switch, `supervision.heal.enabled`, and it is off. While `supervision.enabled` is false, the supervision
commands are hidden from the command palette and nothing is healed or rolled.

### Watchers

A watcher is a short rule that looks at a snapshot of the lanes and raises an alert. Ten ship with the
app: `stall`, `dead-process`, `heartbeat`, `halt`, `low-disk`, `missing-drive`, `overrun`,
`queue-exhausted`, `stuck-holder` and `waiting-too-long`. They cover jobs that stall, processes that
died, runs that go silent or overrun, and disks and drives. A project adds or replaces one with
`definitions/watchers/<name>.toml`; `enabled = false` turns one off. `watch.*` holds the thresholds
(`stall_minutes`, `overrun_silence_minutes`, `disk_floor` and the rest).

The watcher host is a process with no window that runs the watchers of one project, so they keep
running when every window is closed. It is a separate process (`bongos --watcher-host <project id>`,
a hidden flag). The process that writes a project's snapshot (a window, or the engine host once the
windows are closed) adopts a live watcher host, and starts one only while a run or lane of the project
is live. A host that dies while work is live is restarted at most `watch.host_restarts_per_hour` times
an hour; each restart adds a `watcher-host:restarted` alert, and past the bound one alert says so and
the host stays down until a restart of the last hour ages out. The host only reads the project; it
never writes run state. Its files are in `<project folder>/state/watchers/`, and its
log is `<logs dir>/watcher-host-<project 12 hex>.log`.

### Healing

A heal looks into a failed run and, when the cause is the definition's text, fixes the definition.
Healing is off until `supervision.heal.enabled` is true. A workflow definition opts in or out with
`[heal] enabled`, and `heal: toggle` flips it for a definition, or for one run.

- **Classes.** Healing starts on a `definition` failure (see Failure classes). A person can allow edits
  for another class with `heal: now`, and the heal log records who.
- **Tries.** A job gets at most `heal.max_per_job` (3) heals, at most `heal.same_key_limit` (2) for the
  same failure key. A fix gets `heal.fix_rounds` (2) rounds, a heal `heal.timeout_minutes` (60) minutes,
  and it may fill `heal.context_limit_percent` (60) of the context window before it hands off to a new
  healer. After a fix lands, `heal.rerun` (true) runs the failed job again.
- **Test mode.** A fix is checked in test mode: the healed workflow's tests run on the fix with live
  cases skipped, and a test run pushes nothing, opens and merges no pull request, makes no release and
  writes nothing through the GitHub API. A project adds rules in `policy/test-mode.toml`.
- **Review.** A fix is reviewed for up to `heal.review.rounds` (2) rounds, by the tier
  `heal.review.tier`; a change that needs more care is reviewed one tier up.
- **Landing.** A reviewed fix lands as a healer change, and only the review hook approves it. A fix
  that cannot land, is refused, conflicts or runs out of rounds ends as a proposal: its working copy is
  kept for a person and the failed run stays failed.
- **Overruns.** `heal.overrun_cancel` (false) lets the coordinator stop a try that overran; off, an
  overrun is only reported and healed.

### The protected section

A heal may not change what bounds it. These stay with a person, and a change that touches one goes to a
proposal instead of review: a workflow's node bounds, gates, permissions, routes' pass limits, instances,
dispatcher, `defaults`, `verify`, `judge`, `failure_reasons`, `heal`, `graph_edits` and the variables
a wait receives (`nodes.*.with.env`); a route that
skips a gate or the merge node; `runs.unsandboxed`, the `heal`, `watch`, `roll`, `runs`, `unattended`,
`approval` and `landing.checks` tables and the model ceiling and escalation of `project.toml` and
`routing/`; everything under `policy/` and `supervision/`; and the healer's own `workflows/heal/`. Keys
are compared as parsed values, so reformatting does not count. A project adds rules in
`supervision/protected.toml`.

### The notes file

Each healed workflow has a notes file, `healing/<workflow>.md` (`heal.notes_path`), kept to
`heal.notes_max_lines` (200) lines. A heal appends an entry when it ends, and no model writes the file.
It has these sections: `State of the running instance`, `Keys` (how often each failure key came back),
`Entries` (what was seen, tried and worked, and suspicions) and `Lessons` (the oldest entries, one line
each, after compaction). Text a person adds is kept. The next heal reads the file from the main branch,
so a person's edit is what it sees.

A healer keeps a line per workflow with a generation number. When a heal fills `heal.context_limit_percent`
of its context window it files its notes so far and hands off, and the next healer is the next
generation.

### The compatibility declaration

A landed change can reach lanes that are running. Every changed file has a class: outside the roll,
live (read at a lane's next job boundary), stop-first (applies only once the lane has stopped), or never
safe (lane, queue and pool files, the dispatcher's workflow and the paths the project shares). A file
nobody declared is stop-first. A project declares its own in `supervision/compatibility.toml`, with
`live` and `stop_first` lists of path globs. `roll: mark safe` marks a change as safe to run beside the
old version, and then it rolls without stopping the lanes; a never-safe file is not made safe by the
mark. `roll.canary_jobs` (1) jobs run on the new version before the rest follow, and `roll.automatic`
(true) rolls an update without asking.

### Formats

- **`watch-snapshot 1`.** `state/watchers/snapshot.json` is one JSON object that the writer (a
  window, or the engine host while the windows are closed) rewrites every `watch.interval_seconds`
  for the host to read, atomically, so a reader never sees a torn one. Its first field is `"schema": "watch-snapshot 1"`, then `at` (Unix
  milliseconds), `writer`, `live`, `runs`, `lanes`, `waits`, `locations`, `drives` and more. Unknown
  fields are ignored and a missing field takes its default. A snapshot with another schema is
  rejected. The full field list is in `crates/bongos_supervision/README.md`.
- **`watch-alert 1`.** `state/watchers/alerts.jsonl` has one JSON object per line, appended by the
  host: `schema` (`"watch-alert 1"`), `seq`, `at`, `watcher`, `kind` (`report` or `alert`), `key`,
  `target` (`"project"`, `{ "run": id }`, `{ "lane": id }` or `{ "location": name }`), `severity`, `to`,
  `text`, `late` and `again`. Alerts are kept `watch.alert_retention_days` (30) days.
- **`notices.md`.** `<project folder>/state/supervision/notices.md` is rewritten as alerts arrive. It
  starts with the line `# bongos notices`, then a blank line, then the newest 200 alerts that woke a
  person, newest first, one per line: `- YYYY-MM-DD HH:MM <report|alert>: <text> (<key>)`, in UTC.
  Heartbeats, repeats and muted alerts are not listed.
- **The heal log export.** A state snapshot holds the heal log in `heal/log-<YYYY-MM>.tsv`, one file per
  month of the row's time (UTC), and the healer lines in `heal/lines.tsv`. Both are tab-separated with a
  header line; backslash, tab, newline and carriage return in a field are written `\\`, `\t`, `\n` and
  `\r`. The log header is `key at run workflow failure_key action class cause cost_usd outcome
  change_id commit untested fix_rounds review_rounds recurring`; the lines header is `workflow
  generation assigned_at notes_lines context_peak last_heal`. Nothing is exported while
  `supervision.enabled` is false, and an import restores what a snapshot holds.

## Project profiles

A project profile says what one machine needs for a project: where its drives are mounted, where its
lane directories and worktrees live, how many lanes of each kind it runs, its pools and timers, the
variables, tools and checks a run needs, and the steps that set the machine up. The project's
repository holds the profiles; nothing about a machine is in the app. A project can have several
(one per machine), and this machine runs one of them, the active profile. Turn the feature off with
`project_profile.enabled` (true by default).

- **Format.** `definitions/profiles/<name>/profile.toml` on master, with its scripts, templates and
  optional scheduler adapters beside it. Sections: `[expects]` (host pattern, `os`, drive labels,
  `scheduler`), `[drives.<name>]` (`mount`, `label`, `role`, `floor_gb`, `hint`), `[links.<name>]`,
  `[locations]` (named paths, `drive`, `max_bytes`, `separate` groups), `[lanes.<kind>]` (`count` and
  `[[lanes.<kind>.lane]]` rows with `match`, `drive`, `dirs`, `trees`, `floors_gb` and `env`),
  `[pools.<name>]` (`size`, `guard`), `[timers.<name>]` (`at`, `days`, `every`, `catch_up`,
  `logged_out`), `[[variable]]` (`scope`, then one of `value`, `path_add`, `unset` or `secret`),
  `[secrets.<name>]` (`from` the environment, the keychain or a `file:` path), `[tools.<name>]`
  (`version` command, `pattern`, `hint`), `[values]`, `[hooks]`, `[settings]` (only the project
  settings that may be overridden), `[[requirement]]` (a `probe` script, `advisory`, `deep`,
  `timeout_seconds`) and `[[install]]`. The file names its own schema (`schema = 1`); an unknown key
  is an error that names the file and line.
- **Tokens.** Paths, commands and values may hold `{home}`, `{project}`, `{profile}`, `{host}`,
  `{lane}`, `{lane_index}`, `{drive.<name>}`, `{loc.<name>}` and `{value.<name>}`. A token that
  does not exist in its place is an error with its line. Scheduler adapters also see `{unit}`,
  `{trigger}`, `{project_name}`, `{xdg_config_home}` and the slots of a timer.
- **Install actions.** Six kinds: `make_directory`, `make_link`, `set_variable` (writes an
  environment file for a scope, never a secret value), `install_timer`, `run_command` (a script from
  the profile's folder, with `skip_if` and `undo` scripts; on a runner a command is stopped after
  10 minutes unless its `timeout_minutes` says 1 to 120) and `write_file` (from a template). An
  install shows every line, command, path and variable name first, runs only after you confirm, and
  records what it made. Uninstall reverses only what the record says bongos made, lists what it
  keeps and what it cannot reverse, and refuses while the project's lanes run. What you confirmed is
  copied: probes, tool checks and scripts run from that copy, never from a later edit on master, and
  the settings view says how many scripts changed since.
- **Commands.** All are in the palette as `project profile: ...`: `install` (with a prefix argument:
  show only), `uninstall`, `verify`, `deep verify`, `show`, `new` (a working copy, from the active
  profile or an empty skeleton), `switch`, `validate`, `show changes`, `show installed`, `status`
  and `dump`. With the Emacs keymap they are `C-c w p i`, `u`, `v`, `V`, `s`, `c`, `w`, `d`, `r`, `l`
  and `t`; `dump` has no key. In the install view `y` confirms, `A` installs although the machine
  check failed, `q` closes, and `r`, `b` and `l` choose, on the line at point, to replace a different
  file, to record items that exist as made by bongos and to leave a timer's logged-out running off.
  In the status view `v` verifies again. A start of lanes, a hand-started run or a trigger firing is
  refused, with the problem and its hint, when the active profile's drives or locations are not
  there.
- **Adapters.** A timer is installed through a scheduler adapter, a small TOML file with the files
  to write, the slot syntax and the commands to activate, deactivate, query and (for running while
  logged out) enable it. `systemd-user` (Linux) and `launchd-agent` (macOS) ship with the app; a
  profile may carry its own in `schedulers/<name>.toml` and name it in `[expects]`. The timer runs
  `bongos trigger fire <name> --scheduled`.
- **`bongos profile`.** `install [--profile <name>]`, `uninstall [--confirm <code>]` and `verify
  [--deep] [--json]`, each with `--project <name|id|path>`, read the project's state with no host
  and no window. `install` installs only a profile identical to the copy you confirmed in a window,
  with nothing to review, and otherwise says to run `project profile: install` in a window; it
  never offers to replace or adopt anything. `uninstall` prints the lines it would run and "run
  again with --confirm 3f9a2c to remove these" (the code is the first six hex digits of the sha256 of
  the printed list); it removes only when given the matching code. `verify` prints the report.
  Exit codes: 0 done (for `verify`, every required requirement is ok; a failed advisory one still
  exits 0), 1 refused or failed (for `verify`, a required requirement failed), 2 usage error.
- **`verify --json`.** `schema` is `"project-profile-verify 1"`, with `project`, `profile` (the
  active profile's folder name, null with none), `scope` (`fast` or `deep`), `at` (RFC 3339, null when no
  check ran), `note` (a line about the whole run, such as that no profile is active), `passed`
  (true when no required requirement failed), `counts` (`ok`, `failed`, `skipped`) and `results`.
  A result has `id` (`drive:fast`, `secret:API_TOKEN` and so on), `status` (`ok`, `failed` or
  `skipped`), `advisory`, `message` (the note of an ok, the failure, or why it was skipped) and
  `hint`. A report never holds a secret value. New fields may be added without a new schema name.
- **Settings.** User level `project_profile`: `enabled` true, `confirm_unchanged` true (a profile
  identical to the confirmed copy still asks again; false installs it without asking), `preflight_budget_ms` 2000,
  `probe_timeout_seconds` 5, `deep_probe_timeout_seconds` 300, `command_timeout_seconds` 3600,
  `output_tail_kb` 16 and `secret_name_patterns` (`token`, `secret`, `password`, `key`). The
  local record of what is active, confirmed and installed lives in the app's state folder, never in
  a repository.

## Project authority

Project authority says who may write a project's state (its tasks, lane claims, queues, pools,
triggers and ledger). Turn the feature off with `project_authority.enabled` (true by default); while
it is off nothing here is used and the four commands refuse.

- **Systems.** The authority is named in the `[authority]` table of the project's
  `definitions/project.toml`, which changes only by a person's handoff. `local` (the default) keeps
  the state in the project's state store on one machine. `github` keeps it as refs under
  `refs/bongos/` on the project's one git remote, so more than one machine can work on the project:
  each engine keeps a cache of the refs, refreshes it, and writes with compare-and-swap pushes. Under
  `github` the backup snapshot and push do not run (the remote refs are the state).
- **Claims.** Under `github` a lane claims a task on the remote before it starts it. Of two engines
  that want the same task exactly one owns the task ref, and the other lane picks another task. A
  claim an engine holds is given up when its lane stops. Nothing is released by age: a task whose
  owner is set stays that owner's until it releases it or a person breaks the claim.
- **Where the state comes from.** The lanes, ledger, inbox and pools views and a status item show
  where run state comes from ("remote, 4 s ago", "cache, 4 min ago", "remote unreachable, showing
  cache from 3m ago"). While the remote cannot be reached the cache is shown, errors are reported,
  and no new work starts.
- **Headless engines.** `bongos --engine-host --checkout <path>` starts an engine with no window from
  a checkout of the project's repository. The checkout's `main` names the authority; no flag can.
  It exits with code 3 and one line per missing thing on standard error when the project cannot run
  under that authority (an unreachable remote, a missing credential, a missing location record
  under `local`). A second engine on the same checkout is refused by the cache's `host.lock`. The
  engine id can be set with `BONGOS_ENGINE_ID` and the runner label (matched against the project
  profile's `[runner] labels`) with `BONGOS_RUNNER_LABEL`.
- **Commands.** `project: authority` shows the system, the handoff number, the remote, the engines
  with a ledger on it and when each last wrote. `project: hand over authority` moves the authority
  to the other system (`local` to `github` and back): it shows the plan, asks to confirm, then runs
  the steps; with a prefix argument (`C-u`) it is a dry run that writes nothing. `project: refresh
  from remote` reads the remote state again and says what changed. `project: break lock` lists the
  locks other engines hold on the remote and breaks the one you choose; it offers expired locks, and
  with `C-u` every lock.
- **Headless hand over.** `bongos project hand-over [--to local|github] [--dry-run] [--yes]` (also
  written `project hand over`) does the same from a terminal. It asks the engine host of the
  project (started when none runs) for the plan and its statement, asks `[y/N]` (`--yes` skips
  only the question), gets your proof as `github set-up` does (a paired proof from a key listed in
  `[approval] paired_key_ids`; a job's attempt is refused) and hands the authority over; it
  prints `handed over to github: handoff 1, remote <url>, landed as <commit>`. Without `--to` it
  hands over to the system the project is not under; `--to` naming the system the project is under
  exits 2. The landed definitions change audits as your paired approval. Exit codes: 0 handed over
  or planned; 1 refused, declined, no proof, or the result unknown; 2 `--to` names the current
  system; 3 the host did not start; 4 the host's answer is not as expected.
- **Keys.** Under Emacs: `C-c w g p` authority, `C-c w g H` hand over, `C-c w g f` refresh from
  remote, `C-c w g u` break lock. The vim and VS Code profiles derive the same chords
  (`space w g p`, `ctrl-k b w g p`, and so on); see `docs/keybindings.md`.
- **Settings.** User level `project_authority`: `enabled` true; `retry_max` 12, `retry_base_delay_ms`
  200 and `retry_max_delay_ms` 20000 (a refused write is retried this way; a project's
  `state.retry_max`, `state.retry_base_delay_ms` and `state.retry_max_delay_ms` win);
  `fresh_seconds` 10 (a value fetched within this is shown as remote, an older one as cache);
  `refresh_interval_seconds` 60 (how often the cache is refreshed from the remote);
  `max_writes_per_minute` 6 (at most this many remote writes start in a minute, since GitHub
  recommends at most six pushes a minute per repository; a write over it waits).
- **Limits.** The limits are the settings above: the retry bound, the freshness and refresh times and
  the write budget. A supported failure is a lost compare-and-swap (read again, retried within
  `retry_max`), an unreachable remote (reported as an error, the cache shown) and a clean shutdown
  (claims and locks released). A killed engine or lane, a dead claimer, a push that lands but
  reports failure, and refs moved by another actor between two reads inside one operation are not
  handled: the person fixes them by hand (break the lock, release the claim, run the command again).

## GitHub-hosted lanes

A lane kind can run as a GitHub Actions job instead of on your machine. A dispatcher workflow starts
one job per planned lane; each job installs `bongos-headless`, clones the project, claims a task and
works it under the project's GitHub authority. The feature is on by default; set the user setting
`github_lanes.enabled` to false to hide it (`pr_poll_seconds` 120 and `status_refresh_seconds` 60
are the polling intervals). While it is off the `github` actions are hidden and every `github` word
says so. Every verb also refuses under local authority: run `project: hand over authority` first.

- **Declarations.** Four files hold everything; no name is defaulted.
  - `definitions/lanes.toml`: a `[[kind]]` with `runner = "<label>"` is hosted, for example
    `runner = "ubuntu-24.04"`. A label ending in `-latest` is a moving alias and the requirements
    list warns about it.
  - A project profile: `[runner] labels = ["ubuntu-24.04"]` says which profile a runner with that
    label uses. `[runner.settings]` is the user-settings layer of such a runner (`github_lanes`
    among the sections it may hold); no settings file of the runner is read. `[[variable]]` and
    `[[cache]]` bind secrets and caches to kinds.
  - `definitions/project.toml`: `[code_repository.<name>]` with `url`, `token`, optional
    `read_token`, `default_branch` and `merge_method`, and optional `[[gates]]` rules.
  - `definitions/github/github.toml`: `schema = 1`, `workflow_host` (a code repository name; leave it
    out to host in the project repository), `release_source` (where hosted jobs download
    `bongos-headless`: a GitHub releases address, `https://<host>/<owner>/<repo>/releases`, also
    with `/latest` or `/latest/download`, or one tag's `.../releases/download/v<version>`; a job
    resolves the release once, to its tag `v<X.Y.Z>`, and downloads `SHA256SUMS` and the archive
    from `<releases>/download/<tag>/`. A release pin in `project.toml` needs such an address, and
    the definitions check refuses a pin that a plain directory source cannot serve), `trigger_kind`, `[switches]`, `[caps]` (`account_jobs` 20, `reserve_jobs` 4,
    `total` 16, `kind = { implement = 4 }`, 1 per kind otherwise), `[tokens]` (secret names only:
    `project`, `project_repository`, `actions`, `wake`, `agent`) and `[timing]` (`job_minutes` 330,
    `verify_minutes` 60, the length of the verify job, at least 1 and within
    `provider_job_limit_minutes`; `dispatch_job_minutes` 15, the length of the dispatcher job
    (its install and clone steps get at most 5 of them), same bounds; `stop_new_work_minutes` 210, `max_pause_minutes` 360, and more). In a hosted lane job every node
    of the lane's runs (program, agent and built-in, so a `checks` node's checks too) gets
    `BONGOS_JOB_DEADLINE`, the job's hard cut (`job_minutes` less 20 minutes after the job started)
    in seconds since the Unix epoch; outside a hosted job it is never set, and no run edit can set
    it. Watchers
    (`definitions/watchers/*.toml`, the `stall` and `overrun` built-ins) judge hosted runs from the
    progress they publish.
- **Set up.** `github: requirements` lists what must exist outside bongos (secret names, the
  repositories, merge methods, workflow files, the `bongos-timer` environment) and whether each is
  present, missing or unknown; no secret value is ever read. `github: set up` shows the files it will
  write, asks, then writes `bongos-dispatch.yml`, `bongos-timer.yml`, `bongos-verify.yml` and one
  `bongos-lane-<kind>.yml` into the host under `.github/workflows/`, and `bongos-wake.yml` into the
  project repository when another repository hosts the workflows. A separate host gets them on the
  branch `bongos/workflows` with one pull request; the project repository itself gets a push to its
  default branch. A rerun changes nothing that is already right, leaves files you edited by hand
  alone, and finishes the steps a first run left pending after the pull request merges. Set up never
  turns a switch on. `github: regenerate workflows` opens a pull request with the changes after you
  edit the definitions.
- **Switches.** `[switches]` in `github.toml` has `dispatch` (the dispatcher starts jobs),
  `health_actions` (give back dead jobs' claims, inbox items for stalled runs), `two_lanes`,
  `stacking` and `cancel` (a watcher may cancel a run that is waiting or silent). All start off.
  `github: switch` flips one after confirmation as your own commit; a job's same change is refused,
  and `dispatch` stays off until a verify passed. While `dispatch` or `health_actions` is on the
  workflows are enabled; with both off they are disabled. A usage limit makes a job record
  `hosted/pause`, and the dispatcher starts nothing until it passes. `github: cancel run` asks one
  live run to stop. Also: `github: requirements`, `github: status` (caps, switches, limits),
  `github: sync`.
- **Headless set up.** With `github_lanes.setup.headless` on (the default) the same steps run
  from a terminal, with no window. `bongos github set-up [--yes] [--dry-run] [--no-wait]`
  (also written `github set up`) shows the files and the steps still pending, asks `[y/N]`, gets
  your proof, then writes as the window does. `--dry-run` stops after the listing and `--yes` skips
  only the question; the proof is always acquired. A host repository of its own gets a pull
  request: the word exits 5 while it is open, and after you merge it a rerun disables the
  dispatcher and the timer, runs the verify and exits 0. `--no-wait` dispatches the verify and
  returns. Example: `bongos github set-up --project ~/work/example-repo`.
  - **Regenerate.** `bongos github regenerate [--yes] [--dry-run]` prints `Nothing to change.` when
    the definitions give the files that are there, and otherwise lists each file that would
    change; a file you edited by hand is kept.
  - **Requirements.** `bongos github requirements [--json]` exits 1 while a secret, repository,
    workflow file or merge method it lists is missing and 0 once none is. It reads no secret value.
  - **Switch.** `bongos github switch <name> on|off [--yes]` changes one switch of `github.toml` as
    one commit made on your proof (`dispatch` needs a passed verify first).
  - **Proof.** Your own key signs only where agents are confined. Under the shipped defaults
    (`[approval] require_confined_agents` on) the word prints a pairing request: confirm it on the
    machine that holds your key (`project: confirm pairing`) and paste the response back. The key
    must be listed in `[approval] paired_key_ids`; the mode line says `proof: weaker (paired from
    another machine)`. A process inside a job (it carries `BONGOS_RUN_ID`), a key a job minted into
    the approvers chain, and an apply started with no person's command in front of it are all
    refused, naming the missing proof, and change nothing. No word prints a token's value or the
    project repository's name.
  - **Exit codes.** 0 done; 1 refused, declined, a step failed or a requirement is missing; 2
    usage or project not found; 3 the read mode or the proof's process did not start; 4 the
    read mode's plan is not JSON (a different bongos version) or the host's hand-over answer is
    not as expected; 5 nothing failed but something waits (the open pull request, a pending step, a verify that has not
    answered).
- **Words.** `bongos-headless github requirements|status [--json]` answer anywhere. The workflows
  run `github dispatch --project <checkout> [--report]`, `github job --project <checkout> --kind
  <kind>`, `github finish`, `github verify-job --nonce <nonce>` and `github prepare` (clones the
  declared repositories with a credential helper that reads each token from the environment).
- **Window commands.** `github: release task` (`C-c f G l`) lists the tasks kept halted and
  releases the one you pick, after confirmation and with a reason. `github: clear pause`
  (`C-c f G p`) clears the recorded pause, after confirmation. `github: show evidence` shows the
  evidence record of a run, picked from the tasks kept halted. In the `github: status` buffer
  `enter` on a held task's line releases it, and `enter` on the pause line clears the pause. The
  alerts of held tasks and pauses name these commands before the command line. Each `bongos github`
  word and where to find it:

  | Word | In the window |
  | --- | --- |
  | `requirements`, `status`, `set-up`, `regenerate`, `switch` | in the window already |
  | `sync`, `cancel run` | window only |
  | `release`, `clear-pause`, `evidence <run>` | window commands `github: release task`, `github: clear pause`, `github: show evidence` |
  | `dispatch`, `job`, `finish`, `prepare`, `verify-job`, `branch`, `warm`, `cache-key`, `cache-budget`, `cache-prune`, `cache-place`, `cache-fit` | command line only: they run inside hosted jobs or timer workflows |
  | `generate-files` | command line only: it writes the workflow files of an example project in another repository |

- **Tokens.** Create one fine-grained token per row, limited to the repositories named, and store it
  as a secret under the name `github.toml` gives it. The generated files never put a token in a
  URL. Minimum scopes:
  - `tokens.project`: contents and pull requests of the project repository, read and write.
  - `tokens.project_repository`: not a credential; it holds the project's clone URL.
  - `tokens.actions`: `job` uses the workflow's own token (the files then ask for `actions: write`).
    Another name is a token with Actions write on the workflow host, to start and cancel runs.
  - `tokens.wake` (only with a separate host, stored in the project repository): permission to send
    a repository dispatch to the host, nothing else.
  - each `code_repository` `token`: contents, pull requests and commit statuses of that repository,
    read and write; changing workflow files needs the workflows permission, which a project may
    leave out. The verify job probes that the token can write and fails `push <name>` with the
    missing permission when it cannot.
    `read_token`: contents of it, read only. Give each repository its own token, not the project's.
  - `tokens.agent`: whatever the agent's provider issues. Profile secrets: what their tools need.
- **Worked example.** The project `acme/atlas-app` is private. Its jobs run in the public repository
  `acme/atlas-lanes`, where standard runners are free (a private host bills its owner's minutes,
  and a wait timer needs a paid plan; bongos cannot see either and reports them as unknown).

  ```toml
  # atlas-app: definitions/project.toml
  [code_repository.app]
  url = "https://github.com/acme/atlas-app.git"
  token = "APP_TOKEN"
  [code_repository.lanes]
  url = "https://github.com/acme/atlas-lanes.git"
  token = "LANES_TOKEN"

  # atlas-app: definitions/lanes.toml
  [[kind]]
  name = "implement"
  runner = "ubuntu-24.04"

  # atlas-app: definitions/github/github.toml
  schema = 1
  workflow_host = "lanes"
  release_source = "https://github.com/acme/atlas-app/releases"
  trigger_kind = "implement"
  [caps]
  kind = { implement = 3 }
  [tokens]
  project = "PROJECT_TOKEN"
  project_repository = "PROJECT_REPOSITORY"
  actions = "ACTIONS_TOKEN"
  wake = "WAKE_TOKEN"
  ```

  Steps: run `project: hand over authority`; run `github:
  requirements`; add the secrets it lists to `acme/atlas-lanes` (all but `WAKE_TOKEN`, which goes to
  `acme/atlas-app`); run `github: set up` and merge the pull request in `acme/atlas-lanes`; run it
  again to disable the timer and dispatcher; run the verify job (`github verify-job`) and, once it
  passes, `github: switch` `dispatch` on. Each repository's `merge_method` must be one its settings
  allow.

### Spreading a fan-out

A hosted lane job can run the branches of a per-item fan-out in hosted jobs of their own, one job
per item, instead of one after another inside its run. The join then takes the branches' results
as if they had run in the run.

- **The route.** Set `spread = true` on the `fan_out` of a route:

  ```toml
  [nodes.list_pages]
  kind = "agent"
  prompt = "list_pages.md"
  output = { pages = { type = "list", of = "text" } }
  routes = [{ fan_out = { over = "pages", to = "render_page", width = 6, spread = true } }]

  [nodes.render_page]
  kind = "agent"
  prompt = "render_page.md"
  output = { summary = { type = "text" } }
  routes = [{ to = "collect" }]

  [nodes.collect]
  kind = "agent"
  prompt = "collect.md"
  join = { wait = "all" }
  output = { report = { type = "text" } }
  routes = [{ to = "published" }]
  ```

  `workflow: validate` refuses a spread whose branch is not exactly one node with one route, to the
  join; whose branch has a fan-out of its own, or a route with `max_passes`; or whose branch node
  is a gate or a builtin (`use`) node other than `checks`; and a spread in a dispatcher workflow. A
  spread whose `width` is above the spread limit is refused too, unless the route sets
  `over_limit = "inside"`, which keeps such a fan inside the run. `over_limit` needs `spread`.
- **The size limit.** The spread limit is `min(fan.max_branches, caps.fan_out, caps.total)` of
  `github.toml`, and the error names the setting that set it. A fan wider than it runs inside the
  run. Under the job budget (see Hosted job budget, on by default) the dispatcher starts as many
  of a fan's branch jobs as there is room for and the rest in later rounds, which may start while
  the first round still runs. With `github_lanes.job_budget` off it starts them all at once or not
  at all: while `caps.fan_out` or the total cannot hold every waiting branch of a fan, none of them
  starts and the Lanes view and the dry run say `fan-out waits: cap fan-out is full`.
- **Settings.** In `github.toml`, `[caps] fan_out` (8) is the most branch jobs live at once; 0
  turns spreading off. `[fan]` holds `max_branches` (16, the widest one fan may be), `wait_minutes`
  (30, how long the run waits for its branches; a request whose run is gone is cleaned up after
  it), `retries` (1, how often a lost or failed branch runs again), `job_minutes` (60, the length
  of one branch job, within `timing.provider_job_limit_minutes`), `poll_seconds` (60, how often the
  run looks at its branches) and `cache` (`"restore"`, or `"none"` to skip restoring the profile's
  caches). `github: set up` writes `bongos-fan.yml` once `caps.fan_out` is above 0, and
  `github: requirements` lists what it needs.
- **What a branch job holds.** Each matrix job runs `bongos-headless github branch --project
  <checkout> --request <id> --round <round> --index <index>`. It holds the project token, the
  project repository's URL secret and the code repositories' tokens (to fetch the task repository's
  head and push its branch) and the agent's credential (the node's agent needs it), and no Actions
  credential, read token, wake token or profile secret. The node itself is given no token and no
  code repository's token: its environment is `PATH`, `HOME`, `LANG` and `TMPDIR` and the
  profile's edits. The Lanes view, the Runs panel and the dry run show one row per branch with a
  link to its job.
- **Turning it off.** The user setting `github_lanes.fan_out` (on by default, "Spread Fan-Outs
  Over Hosted Jobs" in the settings editor) lets a hosted lane job spread; with it off every fan
  runs inside its run. On your own machine, or wherever no placement is installed (local
  authority, `switches.dispatch` off, `caps.fan_out` 0), a spread fan runs inside the run as any
  fan-out does.
- **Sizing a fan by its work.** A fan with `width = "auto"` (see Hosted job budget) can also say how
  much work it has: `size` names an output field of the fan's source node, a list (its length
  counts) or a whole number, and `min_per_branch` (at least 1, default 1, needs `size`) is how many
  units one branch takes. The width is then the work's need, `ceil(count / min_per_branch)`, capped
  by the jobs free (or, on your own machine, by `workflows.fan_out_width`) and kept between
  `min_width` and `max_width`. A count of zero, an empty list or a field that is not a whole
  number gives `min_width`. `fan_out = { over = "shards", to = "test", width = "auto", min_width = 2,
  max_width = 8, size = "crates", spread = true }` over three crates with eight jobs free runs three
  branches, `{ shard = 1, of = 3 }` to `{ shard = 3, of = 3 }`; the width is chosen once, so a resumed
  run keeps it, and the same inputs always split the same. Both keys need `width = "auto"`; `size`
  must name a list or number field. Neither is protected, since they only narrow a fan below
  `max_width`.

#### Spreading checks and programs

A spread branch may be an agent node, a program node or a `checks` node, and one fan may mix them.
The user setting `github_lanes.fan_out_checks` (on by default) allows the program and checks kinds;
with it off a spread program or checks branch is refused by `workflow: validate` and kept inside the
run.

- **Branch kinds.** A per-item `fan_out` runs its one node per item. A list route spreads each
  listed node as a branch of its own, in list order; each target follows the one-node rules above:

  ```toml
  [nodes.prepare]
  kind = "program"
  script = "prepare.py"
  language = "python"
  output = { shards = { type = "list", of = "text" } }
  routes = [{ to = ["unit_suite", "lint_pass", "doc_review"], spread = true }]

  [nodes.unit_suite]
  kind = "program"
  use = "checks"
  with = { checks = ["unit"] }
  max_minutes = 150
  routes = [{ to = "gather" }]
  ```

  A per-item fan of a checks node passes the item with `with = { item = "{{item}}" }`, so each
  branch runs the checks scoped to its shard, for example `orchard-3`.
- **The branch state document.** A spread program branch reads a frozen state document, on your
  own machine and in a branch job alike, so both give the same verdicts: every input of the run,
  the results of the nodes upstream of the fan in the usual `results` shape, and the run's id,
  workflow, task and branches. It has no `todo`, its `task_dir` is the branch's scratch folder,
  `passes` is empty, `cost_usd` is 0 and `graph_edits` is empty. A script that read the run's cost
  or a result that is not upstream of the fan reads less than it did inside the run.
  `results.<node>` for a fan node holds only the fan's latest round: when a loop fans again with fewer
  branches, the branches of the earlier, wider round are not listed.
- **The ceiling.** The `max_minutes` of a spread branch is checked against the smaller of
  `workflows.ceilings.spread_max_minutes` (360) and `fan.job_minutes` of `github.toml`, and the
  error names whichever is smaller ("max_minutes 200 is above the ceiling 180 (fan.job_minutes)").
  Leave room under `fan.job_minutes`: the branch job also fetches, sets up and pushes, so a
  150-minute shard fits a 180-minute job. A checks node that is not a spread branch
  ignores `max_minutes`. A branch cut at its limit fails naming the branch and the limit. Only the
  hosted (detached) path cuts a branch: a spread checks fan that falls back to running inside the
  run is not cut at its `max_minutes`.
- **Checks in a branch.** A checks branch runs its checks on the branch's tree with a task of its
  own and a throwaway state, and files nothing itself. Its evidence records, output tails and the
  rate history it appended come back as one bundle (at most `fan.evidence_bytes`, 262144), which
  the run's own engine adopts before the branch finishes; that engine files the flaky sightings,
  so a flaky test seen in three branches gets one fix item with three pieces of evidence.
- **Flaky tests in branches.** A registered flaky test that fails in a branch is rerun inside that
  branch and passes it with a note, and the run view shows one line, "flaky tests cleared: 2
  (unit: orchard::pruning (orchard-3); ...)". With `task_checks.flaky_parameterized` (on by
  default) a parameterized run, such as a shard of a fan, is classified per test too. The rate
  threshold is judged against the history from before the fan, frozen into the request, so
  sibling branches of one fan do not see each other's sightings; they count from the next run on.
  An unregistered failing test fails its branch and the run, with that branch's evidence.
- **Kept local.** A checks branch whose `with.items_from` names an earlier node's list keeps its
  whole fan inside the run, as the branch job cannot read the run's state.

#### Side nodes beside a fan

`fan_out.beside` names nodes that run once beside the items of a spread fan, such as a lint or a
perf check next to the shards of a test suite. `workflows.fan_beside` is on by default; with it off
a definition that names `beside` is refused ("fan_out.beside is not turned on").

```toml
[nodes.list]
kind = "program"
script = "list.py"
language = "python"
output = { slices = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "slices", to = "slice", spread = true, beside = ["side"] } }]

[nodes.slice]
kind = "program"
use = "checks"
with = { set = "slices", item = "{{item}}" }
max_minutes = 30
routes = [{ to = "gather" }]

[nodes.side]
kind = "program"
use = "checks"
with = { set = "side" }
max_minutes = 30
routes = [{ to = "gather" }]

[nodes.gather]
kind = "program"
join = { wait = "all" }
script = "gather.py"
language = "python"
output = { verdicts = { type = "text" } }
routes = [{ to = "done" }]
```

- **What runs.** The fan starts one branch of `to` per item and one branch of each side node after
  them (indexes `n` to `n + s` for `n` items and `s` sides). A side carries no item, never counts
  toward `width`, and joins like an item branch: the join waits for all of them and reads the
  side's result under its node name, as it reads the items' under `to`.
- **The rules.** `workflow: validate` refuses a `beside` on a fan that is not `spread = true`, a
  side listed twice, a side that is the fan's own `to`, a side that is a join, and a side that is
  not a spread branch as a spread `to` must be (exactly one node, every route to the join). A side
  must reach the same join as the fan's `to`. Each side is a spread branch with its own
  `max_minutes` and the same ceiling.
- **Placement.** Where the fan is placed in hosted jobs, a side is one more branch job after the
  item branches, and the width is chosen from the jobs the sides leave free. Where it is not
  (your own machine, `caps.fan_out` 0, or a fan wider than the limit), the sides run inside the run
  beside the items.

#### Files from fan branches

A program node inside a fan's branch (an item branch, a side node or a target of a list fan
(`to = [..]`)) can hand files to the nodes
after the join. `workflows.branch_files` is on by default; with it off a node that writes `files` is
refused ("files is not turned on (workflows.branch_files)").

```toml
[nodes.perf]
kind = "program"
script = "perf.py"
language = "python"
files = [{ name = "timings", path = "target/perf/timings.json" }]
routes = [{ to = "gather" }]
```

- **Declaration.** `files` is a list of at most 8 entries. `name` (lowercase letters, digits, `-`
  and `_`, unique in the node) and `path` (relative, no `..`) are required; `optional = true` lets
  the file be absent; `max_bytes` (1 to 1048576, default 262144) is its limit. Only a program node
  that runs inside a fan's branch may declare files; an agent node may not (it returns its work by
  committing).
- **When it is read.** After the node finishes, bongos reads each declared file from the branch's
  worktree and lands it in the run's attempt folder before the node's finish counts. bongos does not
  commit it; leave it uncommitted (or gitignored) and it never joins the run branch.
- **Where it lands.** `<attempt folder>/files/<node>/<name>` for a node that runs once for its fan
  (a side node or a target of a list fan), and `files/<node>/<branch>/<name>` for a node that runs per item, `<branch>` being
  the item's index. A program node of a local run that declares files gets the folder as
  `$BONGOS_FILES`. The state document's `files` lists each node's files as `{ branch, round, name,
  path, bytes, missing }` with the absolute path. An agent prompt or a `with` value can also use
  `{{files.<node>.<name>}}` (the absolute path) for a side node's file; `workflow: validate` checks
  that the file is declared, not `optional` and read only after the fan's join. For a per-item
  node read the state document or `$BONGOS_FILES`.
- **Limits.** A file is UTF-8 text no larger than its limit and a regular file whose real path
  stays inside the branch's worktree (a link or a `..` that leaves it is refused). A missing file
  is `missing = true` when `optional`, and a failure otherwise.
- **Failures.** The node fails `OutputFileInvalid`, naming the file, when a file is over its limit
  (the detail gives its real size, for example `timings: target/perf/timings.json is 1.3 MiB,
  above max_bytes 256.0 KiB`), is not UTF-8, is not a regular file, leaves the worktree, is
  missing and not optional, or cannot be landed. One bad file fails the node and nothing lands.
- **Rounds.** Each pass of the fan is a round. A node's folder holds only its highest round; a file
  of an earlier round never shows once a later round landed, and only the last successful try of a
  key counts.
- **Hosted branches.** A branch placed in a hosted job reads its files there, scrubs their text of
  secrets, checks the limit again on the scrubbed text (the failure then says "after the scrub")
  and writes each file as its own record, at most 1 MiB; the starting job reads the records back
  and lands them as above. A program branch with no scrub answers UNSCRUBBED and runs nothing, and an agent branch with
  declared files is refused before it starts.
- **Resume.** Before a node that reads landed files starts (a program node given `$BONGOS_FILES`,
  or one naming `files.*`), bongos checks from the run's log that every present file of the latest
  round is still in the folder with its recorded size and SHA-256. A file gone or changed fails
  that start `OutputFileInvalid` and names it. A restarted run's new attempt starts with no files.

### Hosted job budget

One number says how many hosted jobs a project may run at once, and every cap, share and fan
limit follows from it. The user setting `github_lanes.job_budget` (on by default, "Hosted Job
Budget" in the settings editor) turns it on; with it off every cap is read as written and fans
start all at once or not at all, as before.

- **The one setting.** In `github.toml`, `[caps] hosted_jobs = 40` counts every job bongos starts:
  lane jobs, fan branch jobs and the reserve for the dispatcher, timer and verify jobs. It is at
  least 1 and may not be above a written `account_jobs`. Without it the caps keep their defaults
  and only the fan room is derived (from `account_jobs`). A cap you write always wins over the
  derived one, and `github status` says which is which.
- **What derives.** Division rounds down; N is `hosted_jobs`.

  | Cap | Key | Derived | N = 20 | N = 40 |
  |---|---|---|---|---|
  | reserve | `caps.reserve_jobs` | N / 5 | 4 | 8 |
  | total | `caps.total` | N - reserve | 16 | 32 |
  | fan-out cap | `caps.fan_out` | total / 2, at least 1 | 8 | 16 |
  | widest fan | `fan.max_branches` | total | 16 | 32 |
  | spread limit | none | the smallest of the three above | 8 | 16 |
  | fan room | `caps.fan_room` | N / 4, at most `fan_out`, at least 1 when total is 2 or more | 5 | 10 |
  | a kind's share | `caps.kind.<kind>` | `"rest"` | 11 | 22 |

  `fan.wait_minutes` (30) and `caps.aging_minutes` (60) are not derived. Raising `hosted_jobs`
  starts more lanes and wider fans and changes no generated file; the dispatcher is the only
  limit.
- **Shares.** The fan room is kept for fans; lanes share the rest of the total. A kind's share in
  `[caps.kind]` is a number (that many jobs, as before), `{ min = 2 }` (at least 2, and it may grow
  into what the others leave) or `"rest"` (what fixed shares and minimums leave, which may be 0).
  An unwritten kind takes `"rest"`. Written shares and a fan room that do not fit the total are
  kept as written and `github status` warns (`kind shares 12 and fan room 5 are above total 16;
  fans may wait on lanes`); a derived fan room is cut so fixed shares fit, with a warning.

  ```toml
  [caps]
  hosted_jobs = 40
  [caps.kind]
  implement = "rest"
  review = { min = 2 }
  deploy = 1
  ```
- **The fair rule.** Each pass starts work in one order: fixes, then finishes and release checks,
  then steps; oldest first; one class up per `caps.aging_minutes` (60) waited, so a step behind a
  stream of fixes still starts. A unit whose own cap is full is skipped; the first lane unit that
  finds no room ends lane starts for that pass, so nothing later passes it. The job a start
  dispatches takes the unit that won it: the fix item or task the pass picked, unless another lane
  took it meanwhile. Lowering `hosted_jobs` never cancels a job: with 30 running and a budget of 10
  nothing new starts until fewer than 10 run.
- **Partial fans.** A fan takes the fan room first, then any lane room left once every lane unit
  of the pass was served, always within `caps.fan_out`. It starts as many branches as fit and the
  rest wait as `requested` for a later round, which may start while the first round's run is still
  going. An older wide fan starts, in part, before a later small one.
- **The wait policy.** `[fan] wait_policy` says what a run does when its branches wait past
  `wait_minutes`: `"wait"` (the default) keeps waiting and logs it once, `"give_back"` cancels
  the fan and gives the task back without counting an attempt, and `"local"` runs the branches on
  the lane job's own runner, which needs `allow_local = true`. A branch lost past `retries` gives
  the task back (counted) unless the policy is `"local"`. Under `"wait"` and `"give_back"` no
  branch ever runs on the driver's runner; a waiting run still ends at `timing.job_minutes`.
- **`width = "auto"`.** A spread fan can size itself: `fan_out = { over = "shards", to = "test",
  width = "auto", min_width = 2, max_width = 8, spread = true }`. The width is chosen once, when the
  fan starts, from the jobs free at the last pass, between `min_width` (1) and `max_width`
  (required, within the spread limit); with too few free the fan starts at `min_width` and waits.
  Its items are `{ shard = 1..w, of = w }`, written under `over`. On your own machine the width is
  the smaller of `max_width` and `workflows.fan_out_width`, which the local setting may hold below
  `min_width`.
- **Areas on fixes.** `bongos queue push fixes --field reason=... --areas billing --paths
  'crates/billing/**'` stores area tags and path globs on the item. While a started task group
  with a leaf in one of those areas has not finished, the fix waits and says so (`waits for task
  group Invoice export (area billing)`); once every open leaf of the group is parked, or it is
  done, the fix starts. A hosted pass checks paths against the files a group's leaves pushed
  (`hosted/changed-<task>`) only with `queues.fix_scope` on, and otherwise says `paths not checked
  here`; with it on and no record yet for a group it says `paths not checked against task group
  <name>: no changed files recorded yet`. A fix whose areas were derived from a task never waits
  for a group sharing a leaf with that task.
- **Dead holds.** A pool hold of a hosted job that died (no live or queued run of its slot and no
  start within `timing.start_grace_minutes`, or a newer run in that slot) is released by the
  dispatcher's health step with `health_actions` and `github_lanes.job_budget` on, in one swap with a record
  `hosted/released-<pool>-<engine>-<ticket>-<since>` (`<since>` is when the hold was granted, in
  unix milliseconds) naming the reason and the run evidence. The newest
  50 records are kept. `github dispatch --report` only says what it would release.
- **Status.** `github status` (and `--json`, under `"budget"`) shows the budget and how many jobs
  run, every cap with its source, each kind's share, the order, the wait policy, what waits and
  why, the holds released and any warning:

  ```
  budget: 40 hosted jobs (caps.hosted_jobs), 12 running: 28 left
  share implement: rest, 22 now
  order: fixes, then finishes and release checks, then steps; oldest first; one class up per 60 minutes waited
  fan wait: keep waiting after 30 minutes (fan.wait_policy)
  waits: fan f2a9 (step, 4 min): total is full
  ```
- **When the setting turns on.** `bongos-fan.yml` changes once: the `max-parallel` line goes, since
  the dispatcher now limits each round. `github status` says `fan file: regeneration pending`
  until `github: regenerate workflows` writes it; then run the verify job again, as dispatch waits
  for a verify of the changed file. Turning the setting off changes it back the same way.

### Warm caches

A cache whose entry carries `key_files_in` is keyed: its key comes from the blob shas of those
folders' files at a commit, so a lane restores the newest cache for the code it checks out. Only
the warm job writes it. A relative path is under the warm repository's clone, and a cache with
one is warmed by the warm job only: lanes and fan branches restore only the caches whose paths
are all outside the repository clone. Keyed caches are on by default.

- **The `[cache]` table** of `github.toml`. `keyed` (default `true`; `false` turns keyed caches
  off, and a profile that declares one is then refused), `quota_gb` (default 10, the most cache
  storage the project may hold) and `restore_minutes` (default 5, the longest a restore may take
  before the job goes on cold).
- **A keyed cache** in the profile's `[[cache]]` list takes `name`, `paths`, `key_files_in`,
  `restore_prefixes` (prefixes tried in order when the exact key is missing), `writer` (must be
  `"warm"`), `keep`, `budget`, `max_bytes` and `key_toolchain` (see Cache limits). It sets neither
  `save`, `key_files` nor `key_env`.
- **`[warm]`.** `run` (what the warm job runs), `repository` (the declared code repository whose
  tree gives the keys), and optionally `every_hours` (default 24), `minutes` and `env`.
- **When the warm job starts.** The dispatcher checks each warm profile and starts a run when the
  profile has never warmed (`first warm`), when a `budget = "first"` cache has no entry for its
  current key, which a commit to the repository's default branch that changes the key files does
  (`key changed`), or when `every_hours` have passed since the last run (`timer`). It starts none
  while one is queued or running, and none that repeats a key set it ran within `every_hours`.
- **Pruning.** After a run the newest `keep` saved versions of each keyed cache stay (default 3;
  `keep` is 1 to 10) and older ones are deleted, except an entry whose key is a current one.
  Plain caches and other keys are never pruned.
- **Budget order.** `budget` is `"first"` (the default) or `"last"`. A `first` cache always saves.
  A `last` cache saves only while its newest size added to the usage stays under 90% of
  `quota_gb` (under half the quota when it has no entry yet), and not at all when the usage is
  unknown, so at a short quota the `last` caches are skipped first.
- **Secrets.** A cache path that reaches a secrets path, such as `{home}/.ssh`, is refused when
  the profile loads, because a cache is not scrubbed.

#### Cache limits

`github_lanes.cache_limits` is on by default. It turns on three things for the caches of a hosted
project, each below; with it off, `max_bytes`, `key_toolchain` and `write_roots` are ignored and
the generated files have no `cache-place` or `cache-fit` step.

- **`max_bytes`.** An entry of the profile's `[[cache]]` list, at least 1, the most bytes the cache
  may take. The cap is the smaller of `max_bytes` and half of `quota_gb`; without it the cap is half
  the quota. Before the warm job saves a cache that missed, a `cache-fit` step walks its paths (a
  symlink counts nothing) and a cache over the cap is not saved: the step says `cache `<name>`: over
  max_bytes (<cap> bytes); not saved`. A cache under it evicts the oldest entries of the profile's
  declared caches (never a current key) until the usage and the cache fit under 90% of the quota;
  one that still does not fit is skipped when its `budget` is `"last"` and saved when it is
  `"first"`. A fit step that fails leaves the cache to save: the cap and the eviction are an aid,
  not a gate on the warm job.
- **`key_toolchain`.** An entry of the profile's `[[cache]]` list, a list of commands (each
  non-empty) whose output enters the key, such as `["rustc --version", "cc --version"]`. Each runs
  without a shell in the warm repository's clone, with only `PATH` and `HOME`, for a short time,
  and the key and every restore prefix name the toolchain. A change in the output gives another
  key and a miss, so a lane never restores a build made by another toolchain. A command that fails,
  times out or prints nothing leaves the key empty (`cache `<name>`: toolchain `<command>` failed;
  no key`), and the job builds cold.
- **`write_roots`.** In the `[cache]` table of `github.toml`: absolute folders, outside the system
  folders (`/bin`, `/boot`, `/dev`, `/etc`, `/lib`, `/lib64`, `/proc`, `/root`, `/run`, `/sbin`,
  `/sys`, `/usr`, `/var`) and without `.` or `..` segments, that a cache path may lie under besides
  the runner's home, its workspace and `RUNNER_TEMP`. A `cache-place` step runs before each
  restore: a cache path under a write root or `RUNNER_TEMP` is claimed as a cache, so the folder
  must be empty or already hold the marker `.bongos-cache` (the step puts it there), and the root
  itself must exist; nothing above a root is made. A path that is refused, or a folder that holds
  something else, is not placed and the restore is skipped, so the job builds cold and never
  deletes a folder that was not a cache. An absolute path under none of the roots is refused.
- **What a lane does.** Lanes and fan branches restore a keyed cache and never save one; a lane
  saves only plain caches (those with no `key_files_in`), and its `Save cache` step has no fit
  condition. `max_bytes` and `key_toolchain` are refused on a plain cache (they need a keyed one):
  only the warm job measures a keyed cache.
- **No globs.** A path with `*`, `?` or `[` is refused in a cache that has `max_bytes` or
  `key_toolchain` ("the cache limits measure plain folders and files, so name them"), since the
  size walk does not expand a glob and would count it as 0 bytes. The profile check does not know
  the setting, so it refuses these whether `cache_limits` is on or off. A plain cache, and a keyed
  cache (`key_files_in`) with neither field, may still use a glob, but the size walk counts it as 0
  bytes. (A plain cache cannot set either field.)
- **Earlier keys.** Caches saved under the earlier key format, which mixed the tools into the
  hash, are not matched; that costs one extra warm run.

### Run reporting

Three settings are on by default: `github_lanes.run_reporting` (true), `github_lanes.warm_setup`
(true) and `workflows.record_limit_bytes` (65536). Turn the first two off to go back to the old
behavior. The generated workflow files change once, when the next push regenerates them
(`github: regenerate workflows`).

- **Time limits.** A trigger run cut at the job's time limit, by GitHub's `timed_out` or by the job's
  own deadline a few minutes before it, is filed as one fix item whichever of the trigger and the
  health pass sees it first, and raises one alert that names the reason.
- **Failing tests.** A failed checks run's fix item names its failing tests and the slice of the
  spread each ran in, at most 50; the rest are counted.
- **`[warm] install`.** The warm job runs this headless install step (no secret, a cleared
  environment, paths under `$HOME` only) before `run`, so the lanes restore what it installed.
- **Restores.** A lane places a cache whose path is relative to the clone before it restores the
  cache. A restore into a clone path that holds no clone yet is held aside while the clone is made
  and moved back into the clone, so the first checkout keeps the restored output. Under the
  workspace rule, every other restored path lies outside the project's workspace and `$HOME`.
- **Record size.** `workflows.record_limit_bytes` is the most bytes one record entry may hold
  (65536 by default, 1024 to 1048576). A record over it is refused, naming the log and the limit.

### Hosted self-healing

With self-healing on, a hosted task that stops is never left waiting for a person's computer. Every
stop ends one of three ways, shown on the task and on the run: `retried` (the automatic retries
that were always there), `healing` (a heal is working on the run) or `fix queued: <queue>#<n>` (a
link to the item of the project's fix queue that now holds the task). It is off by default; with it
off every stop, watcher and trigger behaves as before.

- **Turning it on.** In `definitions/github/github.toml`, which only a person can change (a job's
  change to it is refused as a hosted declaration):

  ```toml
  [self_healing]
  enabled = true
  queue = "fixes"
  ```

  `queue` is required with `enabled`. The queue is declared in `definitions/queues/queues.toml` and
  de-duplicates on the stop's signature; the stops it is filed with name the fields `run`,
  `workflow`, `task`, `reason`, `class`, `evidence`, `run_name`, `failing_tests` and `signature`, and
  a diagnosis (see "Retries" below) files `target`, `reason`, `subject` and `signature`, so the
  declaration gives `target` and `subject` too and leaves `class` optional:

  ```toml
  [[queue]]
  name = "fixes"
  dedupe = "signature"
  item = { run = { type = "text", optional = true }, workflow = { type = "text", optional = true }, task = { type = "text", optional = true }, reason = { type = "text" }, class = { type = "text", optional = true }, evidence = { type = "text", optional = true }, run_name = { type = "text", optional = true }, failing_tests = { type = "text", optional = true }, target = { type = "text", optional = true }, subject = { type = "text", optional = true }, signature = { type = "text" } }
  ```

  The other keys of `[self_healing]`:

  | Key | Default | Meaning |
  |---|---|---|
  | `enabled` | `false` | self-healing on |
  | `queue` | none | the fix queue the stops are filed in; required with `enabled` |
  | `max_heals` | `2` | heals of one failure signature before it goes to the fix workflow |
  | `heal_wait_minutes` | `45` | how long a job waits for a heal, never past its own deadline |
  | `repair_depth` | `2` | the last repair level (1 is a stop's repair, 2 a repair of a repair); at least 1 |
  | `evidence_every_minutes` | `10` | how often a job pushes evidence while its run is live |
  | `evidence_max_kib` | `256` | the most one evidence record holds |
  | `stops_kept` | `20` | stop entries an item keeps; its count keeps counting |

- **What is filed.** A halt, a deferred step, a watcher alert and each finding of the dispatcher's
  health step (a claim naming no run, an unknown run past its grace, a lane ref gone or naming
  another task, attempts reached) file an item in the fix queue instead of a "needs you" inbox
  item. The item names the run, workflow, task, failure reason and class and where the evidence is.
  It is linked before the stopped task, so the claim stays halted, held by the item, until the fix
  is done. Two stops with the same signature (workflow, task, reason and class) fold into one open
  item that shows its stop count. A killed job, a lost runner, the job time limit, a cancel, a usage
  limit, a stall, an overrun and a lost swap keep their automatic handling and file nothing.
- **Release on settle.** When the item is done or closed, the claim it held is released and the next
  free hosted lane takes the task again, with nobody present. A swap lost to another engine is read
  again, so two lanes never take it. The dispatcher's health step is the backstop of the release; it
  then deletes the evidence records the item names.
- **Healing.** A definition failure is healed by the job before it exits: while a heal is in
  flight the lane shows `healing` and the job waits up to `heal_wait_minutes`. A repair that fails
  files a repair of itself; a repair of a repair that is exhausted is the last level, and it is the
  only case that sends a notification and a "needs you" inbox item to a person.
- **Only a person can act.** A stop on a secret or a purchase, the protected section or a hosted
  declaration, or a gate or a question with no default (while unattended approvals are off) is still
  filed, marked "a person must act", and no repair run takes it. It also keeps today's note and
  inbox item, so a person is still told.
- **Triggers.** A trigger can fire `on = "halt"` or `on = "alert"`; it only pushes to a queue. Its
  push can use the run's fields (`run.id`, `run.workflow`, `run.task`, `run.failure`, `run.class`,
  `run.signature`, `run.evidence`) and set `before` and `after` links, and a queue can de-duplicate on
  one of its fields with `dedupe`.
- **Evidence.** A hosted job pushes the run's record and a tail of its events to the project
  remote as `hosted/evidence-<run id>` while the run is live (every `evidence_every_minutes`) and
  once more when it gives the task back, so a job cut off by the provider's limit still leaves
  evidence. `bongos github evidence <run id>` prints the record as it is, read fresh from the remote
  on any runner (the fix workflow's prompt uses it), or says that no evidence was pushed for the
  run. What is private: every secret value the job holds is replaced with `<secret>` anywhere in the
  text. With a `workflow_host` named, the project repository and every code repository except the
  host are replaced by `<repository N>` in each form: the `owner/name` slug (so every URL form), the
  bare name and, for a code repository, its key in `project.toml`. A slug is replaced anywhere, a key
  or name only as a whole word (a key `app` stays in "apply", and a name joined to other words by `-`
  or `_`, or percent-encoded, stays). The host keeps its own names. With no `workflow_host` only
  secrets are replaced. Evidence is deleted when the item that names it settles.
- **Host commands.** The words a job uses on its own host are hidden and not typed by hand;
  `github healing` is one of them. It answers `{"healing": true|false}`: whether a heal for the run
  of the lane of the given kind is in flight, which is how a halted job knows to wait before it
  exits. The answer is `false` while self-healing is off, when no heal runs, and when the lane has
  no run.
- **Mixed versions.** A heal or repair takes a queue item with `ClaimBy::Heal`, which engines of
  earlier releases do not know. Update every engine of a project's shared remote queue together:
  the PCs and the `bongos-headless` release the hosted jobs install (`[release]` in `project.toml`,
  `release_source` in `github.toml`). Do not let old and new versions of hosts share one queue.

#### Retries of an exhausted fix

With `[self_healing] enabled`, retries are on unless the table sets `retries = false`. They are about
the fix item of a stop, not the task: an item that runs out of tries is not left for a person at
once, and a lost runner is never held against a fix.

- **What counts as a try.** A run that lost its runner or was cancelled counts no attempt; it is an
  environment end, and the item says `attempt N lost its runner`. So do a usage or hosting rate
  limit, no network, an unreachable remote, a full disk, no worktree and an unavailable MCP server.
  After `environment_failures` such ends the item is exhausted (`exhausted (environment)`), still
  with its attempts unused. A job that reaches the provider's time limit, and any failure of the fix
  itself, counts as a try as before; at the queue's `max_attempts` the item is exhausted
  (`exhausted (fix)`).
- **Diagnosis names.** A fix that finds the fault is not its own declares it as a failure of its
  workflow: the workflow lists the name under `[failure_reasons]` and a program node ends with
  `{"bongos_failure": "<name>"}`. `diagnosis-definitions` blames the project's definitions and
  `diagnosis-engine` blames bongos itself. A diagnosis counts no attempt and files no repair: the
  item is parked (`exhausted (diagnosis)`) and the next dispatcher pass files one item for it. A
  definitions diagnosis goes to the fix queue, with the fields `target`, `reason` (the diagnosis
  name), `subject` (the parked item) and `signature`, which is why the declaration above lists
  `target` and `subject` and leaves `class` optional. An engine diagnosis goes to `engine_queue`;
  with none set nothing is filed and the parked item shows its target. The same diagnosis never
  files a second item.
- **When the item is retried.** The item holds its tasks while it waits. It is opened again, by the
  dispatcher's pass, when
  - a newer release of bongos than the one it was exhausted under runs the pass (`retry_on_release`),
  - the project's definitions changed (`retry_on_definitions`; the tree of `definitions/` decides, so a
    new commit with the same tree retries nothing), or
  - its next scheduled round is due: the first `retry_first_delay_minutes` after it was exhausted, each
    next one `retry_factor` times later, at most `retry_rounds` of them.

  A release or definitions round is started once for a release and tree that were not tried; at most
  `change_rounds` of them start. A parked item waits for a change only while `retry_on_release` or
  `retry_on_definitions` is on; with both off it gets scheduled rounds. A round must be
  run on the release it started under or a newer one. When no round is left the item is spent
  (`retries spent, waits for a person`).
- **The keys.**

  | Key | Default | Meaning |
  |---|---|---|
  | `retries` | `true` | retries on, while `enabled` |
  | `environment_failures` | `5` | environment ends that exhaust an item; at least 1 |
  | `retry_first_delay_minutes` | `60` | the wait before the first scheduled round; at least 5 |
  | `retry_factor` | `2` | what each wait is multiplied by, 1 to 10 |
  | `retry_rounds` | `4` | scheduled rounds one item gets, 0 to 20; 0 schedules none |
  | `retry_on_release` | `true` | a new release opens an exhausted item again |
  | `retry_on_definitions` | `true` | changed definitions open an exhausted item again |
  | `change_rounds` | `8` | rounds a release or definitions change may start, 0 to 50 |
  | `engine_queue` | none | the queue an engine diagnosis is filed in |
  | `branch_fix` | `false` | fix a failed task on its task branch, while `enabled`; `true` is refused in this release |
  | `branch_retries` | `3` | attempts of a fix item on its task branch before it exhausts, 1 to 10 |
  | `base_failures` | `"wait"` | what a task does when its base fails: `"wait"` or `"pass"` |
  | `base_wait_hours` | `4` | the longest a task waits for a base fix item, 1 to 72 |
  | `evidence_file_kib` | `32` | size bound of each evidence file, 1 to 256 |
  | `evidence_value_kib` | `8` | size bound of each evidence value, 1 to 64 and at most `evidence_file_kib` |

- **The words.** `queue list` (`--json` has them as `healing.retry_text`, and the state itself as
  `healing.retry`), the needs-you item and the held lines of `github status` and the window say, in
  this order: `attempt N lost its runner`; `exhausted (fix|environment|diagnosis)`; `exhausted under
  release X, definitions Y`; then `next retry at <time>, round N of M, or at the next release or
  definitions change`, `waits for a new release or definitions` (no scheduled round is left or a
  diagnosis parked it) or `retries spent, waits for a person`. An item opened again says `retried after
  release X` or `retried after definitions <tree>` (and `runs on release X or newer` while a round is
  waiting for a release).
- **Freeing a task.** A person need not wait: `github: release task` in the window, or
  `bongos github release <task>` on any machine, releases a task held by a fix item, and the next
  free lane takes it.
- **Settling.** When a fix ends done, the pass releases every task its chain holds and removes the
  inbox items of the healed stops, with no step by a person.

#### Unattended approvals

`[approvals]` in `github.toml` turns off human approvals under GitHub authority:

```toml
[self_healing]
enabled = true
queue = "fixes"

[approvals]
unattended = true
```

It is off by default and, like `[self_healing]`, a hosted declaration only a person can change; it is
read from the project's main branch, never from the change being judged. It needs self-healing on
(without it the file does not validate, because the fix queue takes the questions with no default)
and it is refused while `unattended.policy = "ask"` holds questions for a person. It decides:

- A job's change (an agent's, a workflow's or the healer's) that waits only for a person's
  approval. It lands with the line `approved automatically: unattended approvals (...)`, an
  `automatic` evidence record and no person's approval row, grant or signature; it never reads as
  approved by a person. `project: verify approvals` lists it in its own group, "unattended
  approvals", and reports as failing one whose landing's main did not have the setting on.
- A workflow node's gate that no `[[gates]]` rule answers. It closes by the unattended policy and
  the run goes on, with a decision pending review.
- The run-end gates `@merge` and `@todo`, closed the same way. A refused completion (`@refused`) or
  an unconfirmed deploy (`@deploy`) ends the run failed instead, so self-healing takes the stop.
- A Slack post that would ask a person fails (`post not sent`) instead of asking.
- A question with no default, filed as an ordinary fix-queue item, not marked person-only, that a
  repair run may take.

Whatever the setting, these stay with a person: secrets and purchases, protected-section changes
and the hosted declarations, `[authority]` and `[release]` changes, an overturned decision's change,
a change an approval hook or automatic rule says needs a person, unattributed or outside commits, a
graph edit that `graph-edits-scope` refuses, a gate an explicit rule says to ask, and the setting
itself. Their stops are filed as items marked "a person must act".

#### Known minors

- A fix queue without `dedupe = "signature"` leaves a watcher row owed with nobody told.
- Owed watcher rows are not surfaced after self-healing is turned off.
- Overlapping passes can file one row twice.

### Person alerts

When a hosted task stops and only a person can answer, the dispatcher can open a GitHub issue for it
instead of leaving the stop to be found in `github status`. `[alerts]` in `github.toml` turns it on;
without the table nothing is written anywhere and `github status` ends with `alerts: off`:

```toml
[alerts]
issue_repository = "my-org/watch-desk"
assignees = ["night-owl"]
token = "ALERT_TOKEN"
update_every_hours = 24
```

- `issue_repository` is the `owner/name` of the repository whose issues carry the alerts. With it
  unset, alerts are off.
- `token` is the secret name of the alert token, required once `issue_repository` is set. It must be a
  name of its own: the file does not validate when it is also a name in `[tokens]` or the token of a
  code repository. The dispatcher reads the token from the environment under that name; add it as a
  secret of that name, then regenerate the workflows (`bongos github regenerate`) so the dispatcher
  workflow carries it.
- `assignees` are GitHub logins the issues are assigned to. Empty leaves them unassigned; a login the
  host refuses opens the issue unassigned and says so.
- `update_every_hours` (default 24) is the longest a need that is still open goes without a follow-up
  comment. A comment is also added at once when the need's evidence changes.

The table is a hosted declaration like `[self_healing]`: it is read from the project's main branch and
only a person's commit changes it. It needs no other hosted setting, but it only sees what the
dispatcher's pass sees: a halted task no fix holds, a fix a person must answer or that ran out of
repair attempts, a failed verify, a held dispatch or a pause past its limit, and a watcher alert the
pass may not cancel. A task that self-healing or a retry will answer is never an alert.

An issue has the label `bongos-alert`, a title that names the need (`Needs you: task <id>`), the reason,
how many passes saw it, up to eight lines of evidence, and the one command that clears it. The same need
never opens a second issue, however many passes see it; when the need is gone the next pass adds a note
and closes the issue. Nothing in an issue holds a secret, a token, or the name of the project repository
or a code repository: they read `<secret>` and `<repository N>`.

#### The token

Make a fine-grained personal access token for a person or a bot account that can reach the alert
repository, with the alert repository as its only repository and one permission, Issues: read and
write. Nothing on any other repository: no contents, no secrets, no administration, no workflows, and
no classic token (a classic scope other than a read of who the token is counts as broader). Once a day
the pass probes what the token can do on the alert repository, the project repository and every code
repository. A token that can do more than manage issues anywhere, or cannot list the alert
repository's issues, is refused: nothing is written, and `github status` says `alerts: refused
(<repository>): <permission> on <repository N>` until a day passed and the token is fixed.

#### Clearing an alert

The command in the issue is the one that clears it; `github status` lists the open alerts with theirs.

- `bongos github release <task>` releases a task kept halted so a lane takes it again.
- `bongos queue close <item> --reason "<what you did>"` closes a fix item a person had to answer.
- `bongos github set-up` repairs the hosted files after a failed or stale verify.
- `bongos github clear-pause` deletes a recorded pause that ran past its limit.
- `gh run cancel <run>` cancels a run a watcher found stuck.

You never close an issue by hand: when the need is gone the next dispatcher pass closes it with a note.
An issue closed by a person while its need stands is opened again by the next pass.

#### Before you turn it on

- On a public repository the alert issues are public, and `github status` warns when the alert
  repository is public and the project repository private. They name tasks and quote evidence, so use a
  separate private repository for alerts, one only the people who answer them can read, not the
  project repository or a code repository.
- With the sync unreachable (the host down, the token revoked) the pass still dispatches, and `github
  status` says `alerts: unreachable (<repository>, since <time>)`; the issues are not changed.
- Turning alerts off leaves the open issues open. Close them by hand, or leave them until you turn
  alerts on again, when the next pass closes the ones whose needs are gone.
- Every engine (the dispatcher's runner and every lane's) must be on this release before you turn
  alerts on: an older engine does not read the table, so the pass it runs opens no issue and closes
  none, and two engines on different releases would disagree about the alerts.

### Named tokens

A code repository can declare more than one token in `definitions/project.toml`, in place of the one
`token`. A repository declares either `token` or a `tokens` table, never both:

```toml
[code_repository.app]
url = "https://github.com/owner/app.git"

[code_repository.app.tokens.work]
secret = "APP_WORK_TOKEN"
purpose = "push work branches and open pull requests"
default = true

[code_repository.app.tokens.ship]
secret = "APP_SHIP_TOKEN"
purpose = "merge pull requests to the default branch"
merges = true
```

The default token (`work` here) goes to every node, as before. Any other token goes only to a
workflow version that holds a grant for it, and a node uses exactly one token of a repository. A
workflow or a node asks for a token by name with `token = "ship"`; the ask never adds a token, so a
node asking for one its workflow does not hold fails before it starts, with `token ship of app is
not held by workflow <name> (<layer> layer)`. A name the repository does not declare is refused when
the run starts. A job that changes a repository, its tokens or `[[token_grants]]` is refused by the
landing checks: only a person can change them.

A repository with its one `token` and no `tokens` table works as before: a node that asks for a
token by name uses that token, even while the engine cannot read the grants. For a repository with a
`tokens` table, a node that asks for a token by name while the grants cannot be read (the engine does
not hold the project's verified definitions) fails before it starts, naming why.

The shipped merge step of "ship PR", "babysit PR" and "ship group" asks for `ship`. A project that
uses them writes three grants, each at the definition hash that `github requirements` shows as
`current hash`, so editing a workflow (or copying it into the project layer) takes its grant away
until a person grants the new version:

```toml
[[token_grants]]
repository = "app"
token = "ship"
workflow = "ship PR"
layer = "shipped"
hash = "fnv1a64:<hash>"

[[token_grants]]
repository = "app"
token = "ship"
workflow = "babysit PR"
layer = "shipped"
hash = "fnv1a64:<hash>"

[[token_grants]]
repository = "app"
token = "ship"
workflow = "ship group"
layer = "shipped"
hash = "fnv1a64:<hash>"
```

The runner's profile binds each secret to a variable (`[[variable]]` with `secret = "APP_WORK_TOKEN"`
for `GH_TOKEN`, and one for `ship`, for the lane kinds that merge). `github requirements` ends with a
token section: each token with its purpose, scope, holders (`stale` when a grant is for another
definition) and the lane kinds that bind it, then the rules to set at the provider:

- Protect `main`: require a pull request and the named checks, and forbid direct and force pushes by
  the `work` token.
- Allow only the `ship` token (or its owner) to merge.
- Give `work` only the scope to push non-main branches and open pull requests, and `ship` the narrowest
  scope that still merges, limited to the repository.

`workflows.scoped_tokens` is on by default; set it to `false` to give every node the tokens the profile
binds, as before.

## Active runners

`runners: show` (`C-c f A`) opens a chart buffer of the runs of the project's lanes and hosted
jobs, grouped under their tasks. It is on by default; set `runners.enabled` to false to turn it
off. A second `C-c f A` goes to the project's open chart. `g` refreshes it, and the header says
when the remote data is stale. `runners: dump` writes the chart's model as text.

- `runners.window_minutes`: how much history the chart shows.
- `runners.keep_finished_minutes`: how long a finished run stays on it.
- `runners.skew_tolerance_seconds`: the clock difference to the remote that is ignored.
- `runners.fold_finished_groups`: fold a group whose runs have all finished into one row.

## Headless binary

`bongos-headless` runs a project's lanes with no display and no display libraries: the same engine as
the app's headless mode, for a server or a CI runner. A release publishes it as
`bongos-headless-X.Y.Z-linux-<arch>.tar.gz` next to the app archive, with both archives in one
`SHA256SUMS`.

- Install: `script/bongos/install-headless --from <base URL or directory> --version X.Y.Z --dest <dir>`
  downloads `SHA256SUMS` and the archive, checks the archive against its line in `SHA256SUMS`, and only
  then unpacks it into `<dir>` (so `<dir>/bin/bongos-headless`). A wrong checksum installs nothing. It
  prints the binary's version line and, last, `APP_DIR=<dir>`.
- Pin: a project can name the release it runs under with `[release] version = "X.Y.Z"` in
  `definitions/project.toml`; `install-headless --project <checkout> ...` reads the pin instead of
  `--version`. A project with no pin, or a malformed one, fails.
- Version: `bongos-headless --version` prints the program name and the version (a debug build prints
  `X.Y.Z-dev (dev build)`); each run's `run.toml` records the version that ran it.
- The words: `lanes`, `run`, `host`, `trigger`, `queue`, `pool`, `profile`, `wait`, `decision` and
  `ledger` work as on the `bongos` command line, for example
  `bongos-headless lanes start --project <checkout>`, `lanes status --json` and `host stop`. Any
  other word exits 2 with the usage. `--project` takes a name, an id or a checkout path.
- A project's `state.db` written by a newer bongos (a higher schema) is refused with one line naming
  both schema numbers and exit 1, before anything is written.
- Check: `script/bongos/headless-verify <APP_DIR>` runs one fixture project under `bin/bongos-headless`
  and under `bin/bongos` (the app's headless mode), both with no display, and compares the runs field by
  field; it exits 0 or 1.
- Version bump: `script/bongos/bump-version <patch|minor|major>` sets the version in the two crates and
  the lockfile for local development (`--show` prints it). Releases never run it: they take their
  version from `BONGOS_RELEASE_VERSION`, and every archive and the binary's `--version` carry that one
  number.

## Emacs keys

Emacs is the default base keymap, so a fresh install has these keys with no setting. They work in
editors; terminals keep their own keys except C-c, C-g and the C-x chords C-x C-c, C-x C-f,
C-x C-s, C-x C-w and C-x s, and the command keys (M-x, C-x ...) work everywhere else. The tables list the Linux keys; on macOS, Command is Meta by default; see [Command or Option as Meta on macOS](docs/macos-meta-key.md).

Chords that macOS or the app swallow are different under Command as Meta: a Command chord runs the Meta command instead of its macOS action, and the macOS action moves to an Emacs key or `M-x` (the doc above lists each). Full screen (`ctrl-cmd-f`) is reachable as `fn-f` or `M-x`, and recent branches (`cmd-ctrl-b`) is reachable through `M-x` only.

| Key | Command |
|---|---|
| C-f, C-b, C-n, C-p | forward-char, backward-char, next-line, previous-line |
| C-a, C-e, M-m | beginning of line, end of line, back to indentation |
| M-f, M-b | forward-word, backward-word |
| M-<, M->, C-x [, C-x ] | beginning and end of the buffer (M-< and M-> push the mark first) |
| C-v, M-v | scroll down, scroll up |
| M-{, M-} | backward and forward paragraph |
| M-g g, M-g M-g | goto-line (a prompt in the minibuffer, with a preview); M-g is a prefix |
| M-g n, M-g p | next-error, previous-error (the next and previous diagnostic) |
| M-a, M-e | backward-sentence, forward-sentence (with the region active they extend it) |
| C-M-f, C-M-b | forward-sexp, backward-sexp |
| M-, | xref-go-back |
| C-M-v, C-M-S-v | scroll-other-window, scroll-other-window-down |
| C-l, M-r | recenter, reposition |
| C-s, C-r | isearch |
| M-%, C-M-% | query-replace, query-replace-regexp |
| C-x h | mark the whole buffer |
| C-SPC, C-x C-SPC, C-x C-x | set the mark, pop the mark ring, exchange point and mark |
| C-g | keyboard-quit (cancels a prompt, a mark or a search) |

| Key | Editing command |
|---|---|
| C-d, M-d, M-DEL | delete a character, kill word, kill word backward |
| C-k, C-w, M-w, C-y | kill line, kill region or line, copy, yank |
| M-y | yank-pop: right after a yank, replace the yanked text with the previous entry of the kill ring |
| M-Y | browse-kill-ring: pick an entry from the kill ring in the minibuffer strip |
| M-k | kill-sentence |
| M-/ | dabbrev-expand: complete the word before the cursor from words in the buffer |
| M-h, M-@, C-M-@ | mark-paragraph (on macOS, `C-c h` is the stand-in), mark-word, mark-sexp |
| M-\ | delete-horizontal-space |
| M-j, C-M-j | default-indent-new-line (continues a comment) |
| C-M-\ | indent-region |
| C-M-k | kill-whole-line |
| C-M-w | append-next-kill: the next kill is added to the last entry |
| C-o | open line: insert a newline after the cursor and stay before it |
| C-/, C-_ | undo |
| C-?, M-_ | redo |
| C-x u | undo tree: open the undo history of the buffer as a tree (see Undo tree) |
| M-u, M-l, M-c | upcase, downcase, capitalize word |
| C-t, M-t, C-x C-t | transpose characters, words, lines |
| M-z, M-Z | zap to char, zap up to char (prompts for the character in the minibuffer) |
| M-SPC, C-BS, C-x C-o | just one space, delete horizontal space, delete blank lines |
| M-^, M-q | join line, fill paragraph |
| M-up, M-down | move the line up or down |
| C-x C-;, C-c ;, C-c y | toggle comment, comment-dwim, duplicate line |
| C-=, C-- | expand and contract the region |
| C-x SPC | rectangle-mark-mode: start or end selecting a rectangle |
| C-x r M-w | copy-rectangle-as-kill |
| C-x r k, C-x r d | kill rectangle, delete rectangle |
| C-x r o, C-x r c | open rectangle (blank column), clear rectangle (spaces) |
| C-x r t | string-rectangle: replace each row of the rectangle with a string (prompts in the minibuffer) |
| C-x r y | yank-rectangle |
| C-x r K | keep-rectangle: keep only the rectangle's text on its rows |

| Key | Command |
|---|---|
| M-x | execute-extended-command (the command palette) |
| C-x C-f, C-x b | find a file, switch buffer |
| C-x C-s, C-x C-w, C-x s | save, write file, save all |
| C-x k | kill buffer, close the item |
| C-x o | other window: pick one by its letter |
| C-x 1, C-x 0 | delete other windows (toggles back), delete this window |
| C-x 2, C-x 3 | split below, split right |
| C-x \|, C-x _ | lay two windows out side by side, stacked |
| C-c down | toggle window dedication |
| C-x +, C-x \, C-x M-o | balance windows, swap windows, move the buffer to another window |
| C-x C-c | quit |
| C-h e | show the echo-area messages |

To switch it off, set another base keymap, for example `"base_keymap": "VSCode"`. `"VSCode"` and
`"Vim"` remove every Emacs key, and the cursor goes back to a bar under VS Code (a block in Vim's
normal mode). The change applies as soon as the settings file is saved. See
[Keybinding profiles](#keybinding-profiles).

`emacs.cursor_style` picks the cursor: `"auto"` (the default) is a block while the base keymap is
Emacs and your `cursor_shape` otherwise, `"emacs"` is always a block and `"modern"` is always a
bar.

```json
{ "base_keymap": "VSCode", "emacs": { "cursor_style": "auto" } }
```

### Zed keys that an Emacs key shadows

Under the Emacs keymap, a Zed key that an Emacs key would shadow, or fall through to, is dropped, so
no Zed command hides behind an Emacs key. `C-n` in the terminal goes to the shell, and `C-x` waits
for the next key in editors and panels instead of cutting after a pause.

- Rows that are shadowed only in some views (the arrows, Enter, Escape and Tab in pickers and menus)
  are kept.
- A small allow list keeps the inherited rows whose Zed meaning matches Emacs.
- The kept chords (`C-g`, `C-k`, `C-c`, `C-h`, `Cmd-K` on macOS, and `M-g` in some views) make a key hint wait for the
  pending-key timeout, about one second, before its command runs.
- A test checks that no dropped ghost comes back, and that the key a menu or the command palette
  shows for a command is the first binding to run for those keys and does not start a longer chord
  that delays it. A command whose every binding in a view is shadowed shows no key and is not
  checked. The kept chords above are listed in the test as known exceptions.
- The file and save `C-x` chords in the terminal go to the shell, as the control bytes they stand
  for.

Your own `keymap.json` is never filtered, so any key, including a dropped one, can be bound there.
For example, to bring back `C-n` for a new file:

```json
[
  { "context": "Workspace", "bindings": { "ctrl-n": "workspace::NewFile" } }
]
```

### Windows

Emacs windows are panes. The window commands act on the panes of the editor area and, for picking,
on the panels that show an editor or a terminal. Nothing here closes a tab or a buffer, except that a moved tab for a file the destination window already shows gives way to that window's existing tab.

- C-x o switches window. With two windows it goes to the other one; with more, every window shows
  a letter (a, s, d, f, ...) in reading order, and the letter you press picks it. The letter goes
  to the picker, never to the editor or the shell in the window; any other key cancels.
- C-x 1 zooms the current window to fill the frame, and C-x 1 again restores the layout.
  C-x 0 deletes the current window and hands its tabs to a neighbor.
- C-x 2 and C-x 3 split below and to the right. C-u before either keeps focus in the old window.
- C-x _ stacks two windows and C-x | puts them side by side. With more than two windows, the
  current one and the next stay and the others hand their tabs to the next.
- C-c down dedicates the current window to what it shows: files opened later go to another
  window. Press it again to undo.
- C-x + balances the windows to the same size, C-x \ swaps the current window with the next one
  and C-x M-o moves the current tab to a picked window.

### Kill ring

Every kill and copy goes into one kill ring, shared by all editors, and C-y yanks the newest
entry. Kills made one after another (C-k, C-M-k, M-d and the like) join into a single entry, so
three C-M-k in a row followed by C-y brings all three lines back; C-M-w makes the next kill join
the last entry even after other commands. M-y, right after a yank, swaps the yanked text for the
next older entry, and again for the one before it. M-Y opens the ring in the minibuffer strip,
newest first, narrowed as you type, with the highlighted entry previewed under the list; Enter
inserts it. A prefix argument changes how many lines these commands take; see Universal argument.

Terminals keep their own copy and paste unless `emacs.terminal_uses_kill_ring` is `true`
(default `false`); then a copy in a terminal goes into the ring and a paste there reads it.
`emacs.save_kill_ring` (default `true`) keeps the ring across restarts; see Privacy.

```json
{ "emacs": { "save_kill_ring": true, "terminal_uses_kill_ring": true } }
```

### Mark and region

| Key | Command |
|---|---|
| C-SPC, C-@, C-. | set the mark and start the region; with a region, deactivate it (the mark stays) |
| C-x C-SPC | pop the mark ring: go to the mark, and the previous mark becomes the mark |
| C-x C-. | pop the global mark: back to the newest earlier location in another file |
| C-x C-x | exchange point and mark (with no region, it selects from point to the mark) |
| M-<, M-> | push the mark, then jump to the start or end of the buffer |
| M-. | push the mark, then go to the definition |
| M-t, C-x C-t | with a mark away from point, swap the word or line at point with the one at the mark |

C-SPC pressed right after a pop keeps popping, as in Emacs. C-u C-SPC does the same as C-x C-SPC
(one entry per press, whatever the count). Inside editors C-. sets the mark instead of opening code
actions, which stay in the command palette.

The mark and its ring belong to the buffer, so two panes showing one file share them, and edits
move them with their text. C-x C-. crosses files: it goes back through the active pane's history.

`emacs.delete_selection` (default `false`) decides what typing does over an active region: while
it is false, the character goes in at point, the selected text stays and the region is
deactivated; set it to `true` to have typing replace the region, as in other editors.

```json
{ "emacs": { "delete_selection": true } }
```

### Rectangles

A rectangle is the block of columns between the mark and the cursor, over every row from one to the
other. C-x SPC starts rectangle-mark-mode, which shows the block as you move; the `C-x r` commands
also work on a plain mark and the cursor.

| Key | What it does |
|---|---|
| C-x r M-w | copy the rectangle to the kill ring |
| C-x r k, C-x r d | kill it (to the ring), delete it |
| C-x r o | open it: insert blank space as wide as the rectangle and push the text right |
| C-x r c | clear it: replace it with spaces |
| C-x r t | ask for a string in the minibuffer (`String rectangle: `) and replace each row with it |
| C-x r y | yank the newest rectangle with its top left at the cursor |
| C-x r K | keep only the rectangle's text on its rows |

Columns are the displayed ones: a tab that crosses an edge of the rectangle is cut there and the
rest is filled with spaces. A wide character (such as a Chinese one) is never split: it belongs to
the rectangle when its first column is inside it. A yank pads short rows with
spaces and adds lines at the end of the buffer. Each command is one undo step. C-y yanks a killed
rectangle row by row, as C-x r y does. The rectangle commands never touch the system clipboard.

### Universal argument

C-u, M-0 to M-9 and M-- give the next command a count, as in Emacs. The keys work in a full
editor (a file you edit); in a picker's query editor, the minibuffer and other small editors they
keep the meaning they have there, and where M-1 to M-9 switch tabs (outside editors, on Linux) they keep doing that.

- **C-u** alone is 4, and each further C-u multiplies by 4: C-u C-u is 16, C-u C-u C-u is 64.
- **Digits** after C-u, or M-0 to M-9 from the start, build the number: C-u 1 0 and M-1 0 are 10.
  A C-u typed after digits ends the number, so C-u 3 C-u 7 is a 7 typed with the count 3, which
  inserts 777; a digit typed with no argument pending is only a digit.
- **Minus** makes the count negative, as in Emacs: M-- and C-u - are -1, and digits after a minus
  give their negative (C-u - 2 is -2). C-u after a minus multiplies by four: C-u - C-u is -4,
  C-u - C-u C-u is -16. A second minus cancels the argument, and a minus after digits is a typed
  character. Most commands run the opposite way with a negative count; C-u - M-f goes one word
  back, C-u - 2 M-f two, C-u - C-u M-f four, M-- C-f one character back.
- **The echo.** While an argument is pending the echo area shows it: `C-u 4`, `C-u 10`, `C-u -`,
  `C-u (-4)`. It goes when the next command takes the argument. The argument belongs to the editor
  it was started in: moving focus to a picker or the minibuffer drops it.
- **C-g** cancels a pending argument and its echo, so C-u 7 C-g changes nothing and the next
  key is typed as usual. C-g also stops a long repeat after the repeat in progress, keeping what
  was done.
- **Typed characters.** C-u 5 and then a character inserts it 5 times. The count is limited to
  65536, and the echo then says "Count limited to 65536".

Commands that read the count themselves:

| Command | With a count N |
|---|---|
| C-f, C-b, C-n, C-p | move N characters or lines (a negative count goes the other way) |
| M-f, M-b, M-d, M-DEL, M-u, M-l, M-c | move over, kill or change the case of N words |
| C-k, C-w, M-w, C-M-k | kill or copy N lines as one entry (C-k from the cursor, with a region C-w ignores N) |
| C-y | yank the Nth newest entry of the kill ring (it wraps round); C-u C-y is the 4th |
| M-y | step N entries older in the kill ring |
| C-SPC | pop one entry of the mark ring and go to the mark, whatever N is |
| M-g | go to line N |
| M-z, M-Z, C-M-z, C-M-Z | the Nth occurrence of the character |
| C-l | put the cursor line at row N of the window, with no cycling |
| C-t, M-t, C-x C-t | move the character, word or line N places |
| C-o | insert N newlines |
| C-c y, C-c a | duplicate the line N times, copy N characters from the line above |
| M-SPC | leave N spaces (0 leaves none) |
| C-BS | any argument deletes only the space before the cursor |
| M-up, M-down | move the line N lines |

Commands that give the argument another meaning (the plain command runs with no argument):

| Command | With C-u or any argument |
|---|---|
| C-c w a (advance) | advance even when the task it is stacked on is not Done, leaving a marker |
| C-c w n (new task) | create the task without the plan todo |
| C-c c n (new chat) | ask also for the name, model and layout |
| C-c c o (open chat) | pick from the chats of any task |
| C-c c f (fork to task) | ask for the session type |
| C-c C-c in the prompts file (send) | send without marking the prompt as sent |
| C-c f t (retry step) | read the workflow definition again before the retry |
| C-c C-p, C-c C-f in the prompts file | move N prompts; a negative count goes the other way |

Commands that have no use for a count (C-x C-x, C-s, C-r, C-M-s, C-M-r, M-%, C-M-%, C-x C-.)
clear it and run once; C-u C-x C-x swaps point and mark once, not four times.

Any other command is repeated: C-u 3 on a command with no count of its own runs it three times
(a negative count runs it |N| times (the sign means nothing to it), and 0 runs nothing). The whole repeat is one undo step, so
one C-/ takes it all back. It runs in slices so the window keeps drawing, and C-g ends it early.

Where C-u is not the prefix, such as a picker's query editor, a command that takes an argument has
another way in: the variants above are commands in the command palette (`task: advance override`,
`chat: new with options`, `chat: open any`, `chat: fork to task as`, `task: new without plan`,
`prompts: send without marking`, `workflow: retry step fresh`), and C-x C-SPC stands in for
C-u C-SPC.

### Avy jump

Avy jumps the cursor to any visible text with a few keys, as in Emacs. It is on by default with the
Emacs keys, works in full editors (a file you edit) and not in terminals, a picker's query editor,
the minibuffer or other small editors. Three commands, each in the command palette:

- **M-;** (avy-goto-char-timer): type the characters to look for, then pause. Labels appear on
  every visible match. Press **Enter** to show the labels at once, without waiting for the pause.
  The pause is `emacs.avy_timeout` in milliseconds (default 500), editable in Settings.
- **C-;** (avy-goto-word-1): type one character; labels appear on the visible words that start with it.
- **C-M-;** (avy-goto-line): labels appear on the start of every visible line.

Type the label characters to jump; the cursor moves there, and into another pane when the label is
in one. **C-g** or **Escape** cancels the labels and leaves the cursor where it was, and nothing
you typed is inserted.

### Undo tree

Undo never loses an edit: undoing and then typing starts a branch, and the old text stays reachable.
**C-x u** (vundo) opens the buffer's undo history as a tree in a pane beside the buffer. **C-/** and
**C-_** undo, **C-?** and **M-_** redo. With the Emacs keys, typing is grouped as in Emacs: a run of
up to 20 characters is one undo step, and any command or cursor move ends the run (`undo_tree.grouping`
is `emacs`; `zed` keeps the time-based grouping). `undo_tree.node_limit` (default 10000) caps the
nodes the tree keeps.

Keys in the tree:

- **f** and **b** move to the child and the parent state, **n** and **p** to the next and previous
  branch below the same parent. The buffer shows the state under the cursor as you move.
- **m** marks a state and **u** removes the mark. **d** shows a diff between the marked state (or the
  state the tree was opened at) and the state under the cursor.
- **RET** commits the state under the cursor as the buffer's text and closes the tree; one undo
  returns to the text from before. **q** or **C-g** closes the tree and leaves the buffer, and the
  caret, as they were before **C-x u**.

## Server and windows

bongos keeps running after its last window closes, as `emacs --daemon` does. One background
process owns the session: the open buffers, the running chats and the lanes. Windows are views of
it, so closing one never loses an unsaved buffer. It is on by default; set `server.enabled` to
false to quit with the last window instead.

- `bongos --daemon` starts bongos with no window and keeps it running, or does nothing when it
  already runs. `bongos --status` prints the process id and the window count and exits 1 when
  nothing runs. `bongos --quit` asks it to quit.
- `bongos --wait FILE` opens the file in the running bongos and returns when you are done with
  it, so `EDITOR="bongos --wait"` works for `git commit` and the like. In the waited buffer,
  C-c C-c saves it, closes it and lets the command go on (exit code 0); C-c C-k gives it up, asking
  before it discards changes, and the command exits with 1.
- Windows: C-x 5 2 opens a new window on the same project, C-x 5 0 closes this window (the
  session keeps its unsaved buffers), C-x 5 1 closes every other window, C-x 5 o focuses the next
  window in recency order (a prefix argument N picks the Nth), and C-x 5 l lists the windows.
- C-x k kills the buffer of the active editor in every window, asking about unsaved changes.
  C-x C-c quits: it lists the unsaved buffers, the running chats and the live runs, and asks
  whether to save them all and quit, quit discarding them, or cancel.
- While no window is open, a tray icon (`server.tray`, true) offers New Window and Quit. It shows
  where the desktop has a tray, on Linux.
- `bongos: toggle start at login` (M-x) starts bongos at login, with a systemd user unit or an
  XDG autostart entry on Linux and a LaunchAgent on macOS. The first window offers it once.

Two settings, under `server`: `server.enabled` (true) and `server.tray` (true).

## Keybinding profiles

bongos has three keybinding profiles, set with `base_keymap` in settings: `"Emacs"` (the default),
`"VSCode"` and `"Vim"`; `"None"` loads no base keymap. Every bongos command is bound under all three, and every command is also in
the command palette and in M-x. The old values `"JetBrains"`, `"Atom"`, `"SublimeText"`, `"TextMate"`
and `"Cursor"` are retired: bongos shows a notice, uses Emacs, and leaves your setting as it is.

To switch, edit `base_keymap` in `settings.json` (it applies when saved) or run `settings: set
keybindings` from the command palette and pick a profile.

- **Leaders.** Emacs binds the bongos commands under C-c. VS Code binds them under `ctrl-k b`
  (`cmd-k b` on macOS). Vim binds `ctrl-k b` and also `space` in normal and visual mode. A lone
  `space` waits for the chord timeout before it moves the cursor right.
- **Terminals.** Under VS Code and Vim a terminal sends its keys to the shell, so the leaders are
  not bound there. The way out is `alt-1` (`cmd-1` on macOS), which focuses the first editor pane;
  commands from a terminal go through the command palette.
- **Cursor.** With `emacs.cursor_style` at `"auto"`, the cursor is a block under Emacs and your
  `cursor_shape` otherwise. Under Vim the cursor follows the mode: a block in normal mode and a
  bar in insert mode.
- **Your keymap.** `keymap.json` loads last, so a binding of yours wins under every profile.

The keys of every command under each profile are in [docs/keybindings.md](docs/keybindings.md).

## Menus

The menu bar has ten menus: the application menu (named bongos, and on macOS the first menu of the
system bar), File, Edit, View, Go, Work, Chat, Notes, Window and Help. On Linux and Windows they
show in the title bar when `title_bar.show_menus` is on; with it off, the title bar has one
application menu button, and F10 opens it.

- **Find and Replace.** The Edit menu's Find and Replace entries run the Emacs commands: Search
  Forward and Backward (also as regexp searches) are incremental search, and Query Replace, Query
  Replace Regexp, Replace String and Replace Regexp are query replace. They open the echo-area
  prompt of those commands, not a search bar.
- **Keymap profiles.** The key shown next to an entry is the key of the active profile
  (`base_keymap`), and it changes when you switch profile.
- **Settings.** An entry whose command the palette hides is left out of the bar. With `chats.enabled`
  off the Chat menu has no chat commands, and with `lanes.enabled` or `inbox.enabled` off the Work
  menu has no Lanes or Inbox entries; a menu left empty disappears. On Linux the bar shows such a
  change when the window next redraws, not at the instant the setting changes.
- **macOS.** The menus are the same as on Linux, and the application menu also holds Services and
  Hide. About is in both the application menu and Help, and Quit is in both the application menu
  and File.

## Incremental search

The `search.style` setting picks how a search looks. `interactive` (the default) opens the search
bar at the top of the editor, with its query box, buttons for case, whole word and regexp, and the
match count. C-s and C-r step to the next and previous match while the bar is open, C-M-s and
C-M-r turn regexp mode on in the same bar, RET steps, and ESC closes the bar with the cursor at
the match. The bar has no button in the toolbar; it opens from the keys. `emacs` gives the bare
Emacs search described below. To get it back, set `"search.style": "emacs"` in the settings file
or pick it in the settings editor; it takes effect with the next search.

With `"search.style": "emacs"`, C-s and C-r search as you type, as in Emacs. The prompt opens in
the minibuffer strip, the cursor moves to the nearest match with every character, and the matches
near the visible text are highlighted. Folds that hide the match open while it is the current one.
Under the Emacs base keymap (the default) these keys start a search in an editor, in either style:

| Key | Command |
|---|---|
| C-s, C-r | search forward, search backward |
| C-M-s, C-M-r | regexp search forward, backward |

Inside an `emacs` style search these keys apply (Linux names; they are in `assets/keymaps/specific-overrides.json`
and the macOS file):

| Key | Command |
|---|---|
| C-s, C-r | next match, previous match; with an empty string, recall the last search |
| DEL | remove the last character and go back to the match before it |
| RET, C-RET | stop at the match: select it, or leave the cursor at its other end |
| C-g, ESC | remove a failing end of the string, or else stop where the search began |
| M-p, M-n | previous and next search of the history |
| C-w, C-M-y, M-s C-e | add the word, the character or the rest of the line at the cursor |
| M-s . | search for the symbol at the cursor, as a whole symbol |
| C-y | add the top of the kill ring, or the clipboard |
| C-j | add a newline |
| M-e | edit the string freely; RET, C-s or C-r resume |
| M-c, M-r, M-s SPC | toggle case, regexp, lax whitespace |
| M-s M-<, M-s M-> | jump to the first or the last match |
| C-l | recenter the match (middle, top, bottom) |
| C-c C-o | occur: list every matching line in a results tab |

Any other key stops the search at the match and then runs as it does in the editor, so C-a, C-n
or a command key keep working. C-M-s and C-M-r inside a search stop it and start a regexp search.
A stopped search pushes where it began onto the mark ring, so C-x C-SPC goes back.

The prompt tells the state: `Failing` when nothing matches, `Wrapped` after the search passed an
end of the buffer and `Overwrapped` when it went on past the place it started from, `case-sensitive` or
`case-insensitive` once you toggled the case, `strict-space`, `Regexp` and `Symbol`, then
`I-search` and `backward` for a backward search, as in `Wrapped Regexp I-search backward: `. The
count of the matches shows in front of the prompt as `3/12`.

Case is smart by default: a string with an uppercase letter is case-sensitive, any other is not.
With lax whitespace (the default for text) a space matches any text on the line up to the next
term; toggle it off for exact spaces. A regexp search uses the regexp syntax of the project
search.

Occur lists the lines that match in a read-only tab, up to 10,000 lines (a message says when it
stopped); open a result with the open-excerpts command to jump to its line in the buffer.

With `"search.style": "emacs"`, `minibuffer.enabled_for` names `isearch` by default, so the search
prompt is in the strip. Remove `"isearch"` from that list to get the prompt as a centered modal; the
keys are the same.

On a large file typing never waits. A search runs in the background in line-aligned windows,
nearest to the cursor first: the first is 64 KB and each next one doubles up to 4 MB, so a match
close to the cursor shows at once and a search that you extend or cancel stops between windows.
The match count runs apart from it, in 1 MB windows on every core. While it is still running the
counter is blank, or shows an ellipsis while a search is pending, and it stops at 10,000 matches
and reads `3/10000+`.

## Query replace

M-% replaces a string, asking about each match, as in Emacs. With `search.style` set to
`interactive` (the default) M-% and C-M-% open the search bar with its replace row, the query
filled from the selection and the cursor in the replacement box; type the replacement, RET
replaces the current match and C-RET replaces every match in one undo step. With
`"search.style": "emacs"` you get the bare Emacs query replace described here: the prompts and the
questions show in the minibuffer strip. Under the Emacs base keymap (the default) these keys start
it in an editor:

| Key | Command |
|---|---|
| M-% | query-replace: ask for a string, then its replacement, then ask at each match |
| C-M-% | query-replace-regexp: the same, with a regexp; `\1` to `\9` in the replacement name its groups, `\&` the whole match and `\#` the count |
| M-% in a search | end the incremental search and replace its string and settings from the match on, asking only for the replacement (C-M-% does the same with a regexp) |

`replace-string` and `replace-regexp` have no key. Run them from the command palette (M-x): they
ask for the strings, then replace every match without asking. All four refuse a read-only buffer.

The first prompt starts from the region, else the symbol at the cursor, else the last string; the
second starts from the last replacement when the string is the last one. M-p and M-n walk the
history. C-q makes the next key literal, so `C-q C-j` puts a newline in the string. At the
second prompt RET asks at each match; with no match the message reads `Nothing to replace`.

At each match the strip asks `Query replacing X with Y:` and these keys answer (`?` lists them):

| Key | Answer |
|---|---|
| y, SPC | replace this match and go on |
| n, DEL | skip it and go on |
| ! | replace this and every remaining match without asking; C-g stops it and keeps what was replaced |
| . | replace this match and end |
| , | replace this match and wait, showing the result; the next key goes on |
| ^ | go back to the previous replaced match and show it, one older each time |
| u | undo the last replacement and ask about that match again |
| e | edit the replacement; RET resumes with the new text |
| q, RET | end; the cursor stays at the current match |
| C-g | end like q; the replacements made stay |
| C-l | recenter the match (middle, top, bottom) |
| ? | show this list of keys |

Any other key ends the replace and then runs as it does in the editor.

Case is smart. A string with an uppercase letter is matched case-sensitively and any other
case-insensitively; M-c at a prompt switches it. When the match ignores case and the string has no
uppercase letter, the replacement takes the case of each match: `foo` to `bar` turns `Foo` into
`Bar` and `FOO` into `BAR`.

With a region, only the region is searched. Without one the search runs from the cursor to the end
of the buffer (in a multibuffer, to the end of the excerpt at the cursor). The mark is pushed where
the command started, so C-x C-SPC goes back, and the cursor ends after the last replacement.

The whole replace is one undo step: after it, undo (C-/) puts back every replacement of the batch,
the answered ones, the `!` ones and the ones of `replace-string` alike. The echo area says what
happened, such as `Replaced 12 occurrences` or `Replaced 12, skipped 3`.

With the `emacs` style, `minibuffer.enabled_for` names `query_replace` by default, so the prompts
and the questions are in the strip. Remove it from that list to get them as a centered modal; the keys are the same.

## Navigation pickers

Four pickers move you around a project, in the minibuffer strip by default. Under the Emacs base
keymap these keys open them:

| Key | Action | What it does |
|---|---|---|
| C-x b | `navigation::SwitchBuffer` | open the buffer switcher; C-x b RET goes back to the previous buffer |
| C-x C-f | `navigation::GoToFile` | go to a file by path; C-g closes it and opens nothing |
| C-x 4 C-f | `navigation::GoToFileOtherPane` | the same, opening the file in another pane |
| M-? | `project_search::Quick` | find a query in the files of the project |
| M-s / | `navigation::SearchBufferLines` | search the lines of the current buffer; RET jumps to the line |

M-? replaced find-all-references; references stay on alt-shift-f12 and in M-x.

Keys inside the pickers:

| Key | Action | What it does |
|---|---|---|
| C-k | `navigation::KillBuffer` | in the switcher, kill the selected buffer |

`minibuffer.enabled_for` routes them with the names `switch_buffer`, `go_to_file` and
`search_buffer_lines`; remove a name to get that picker as a centered modal. Two settings:

- `navigation.include_recent_closed` (true): the switcher also lists recently closed files.
- `navigation.preview_max_file_size` (2097152 bytes): the largest file the preview pane shows.

## Quick project search

M-? searches the whole project as you type, as `project-find-regexp` does in Emacs. Matches list as
`path:line text` with a preview of the selected one; RET opens it. It is on by default.

- **Style.** `project_search.quick_style` is `modal` (the default, a centered modal with a preview
  pane) or `minibuffer` (the matches rise above the strip at the bottom of the window).
- **Modes.** A prefix argument sets modes on the opened search: `C-u M-?` regex, `C-u C-u M-?` case
  sensitive, `C-u C-u C-u M-?` both. In the open search, M-r, M-c and M-w switch regex, case
  sensitivity and whole word mode, M-i and M-e ask for an include and an exclude pattern (globs
  relative to the project root, for example `*.kt` and `**/notes/**`), and M-d limits it to a
  directory.
- **Keys.** Under the Emacs base keymap, alt-s p r, c, w, i and x open it with regex, case
  sensitivity, whole word mode, an include pattern and an exclude pattern. Under vim, `space s p p`
  opens it and `space s p r|c|w|i|x` do the same. Under VSCode, `ctrl-k ctrl-f` opens it and
  `ctrl-k ctrl-shift-r|c|w|i|x` do the same.
- **To a buffer.** C-c C-b hands the session over to a project search buffer with the same results,
  without searching again.

`minibuffer.enabled_for` routes the prompts with the names `project_search_quick`,
`project_search_pattern` and `project_search_directory`.

## Symbol jump and goto stack

M-n and M-p jump between the occurrences of the symbol at the cursor, as `symbol-overlay` does in
Emacs, and a goto stack lets you go back to where you were after a jump. Under the Emacs base keymap
(the default) these keys work in an editor:

| Key | Command |
|---|---|
| M-n, M-p | jump to the next, previous occurrence of the symbol at the cursor |
| M-i | toggle the highlight (overlay) of the symbol at the cursor |
| M-I | clear every symbol highlight in the buffer |
| left, right | goto stack: back, forward |
| up | goto stack: push the current place |
| C-c x h | xref history list |

- **Jumps.** M-n and M-p match the symbol as a whole word (`n` does not match `println`), flash the
  occurrence they land on, and wrap around the buffer; the echo area says `wrapped` when they do. With
  no symbol at the cursor the echo area says `No symbol at point`.
- **Overlay.** M-i highlights every occurrence of the symbol at the cursor and M-i on it again removes
  the highlight; M-I removes them all.
- **Goto stack.** `left` goes back to the previous place of the stack, `right` goes forward again, and
  `up` pushes the current place so that `left` can return to it later. `C-c x h` opens the stack as a
  picker, newest first; RET goes to the entry.
- **Navigation history settings.** Two settings decide what else the stack records:
  `navigation_history.record_large_moves` (a cursor move of ten rows or more) and
  `navigation_history.record_item_switches` (switching to another item). Both default to off under
  the Emacs base keymap without vim or helix mode, and to on otherwise; an explicit `true` or
  `false` overrides the default.
- **Panes.** The arrow keys are bound only in editors of the center panes (not in docks, in agent
  threads, in editors that are not full-mode, in vim mode, or while completions, code actions or
  signature help show), so they move the cursor everywhere else. Each pane has its
  own stack. The Emacs keymap no longer binds `alt-,`; on Linux it reaches
  `editor::GoToPreviousHunk`. `alt-n` also reaches the query editor of full-mode pickers.

## Minibuffer

As in Emacs, prompts open in a one-line strip at the bottom of the window, below the status bar,
instead of a centered modal: M-x (the command palette), the file finder,
Work prompts and questions, messages (the echo area) and the hint that lists what keys can follow a
prefix. It is on by default. The matches show in a list above the strip and focus returns where
it was when the prompt ends. The list rises above the status bar, and the strip line shows the
match count, the prompt, your input and the key hints.

`minibuffer.enabled_for` names the prompts that use the strip. Its default is
`["command_palette", "file_finder", "work", "messages", "key_hint", "goto_line", "zap", "isearch", "kill_ring", "query_replace", "set_keybindings", "outline", "project_symbols", "xref_history", "string_rectangle", "language_extensions", "switch_buffer", "go_to_file", "search_buffer_lines", "project_search_quick", "project_search_pattern", "project_search_directory", "markdown_block", "set_style", "scratch_sort", "scratch_delete", "scratch_rename", "scratch_buffer_name", "scratch_write_file", "scratch_save_where", "scratch_save_name", "scratch_save_project", "scratch_overwrite", "notes_list", "notes_title", "notes_url", "notes_scope", "notes_default", "notes_delete", "docs_home_kind", "docs_home_path", "docs_home_root", "notion_pull", "notion_push", "notion_confirm", "notion_new_page", "setup_repository_path", "project_open", "projects_list_filter", "buffer_list_filter", "buffer_list_choose"]`. Remove a name
to bring that prompt back as a centered modal, for example:

```json
{ "minibuffer": { "enabled_for": ["command_palette", "work"] } }
```

An empty list turns the minibuffer off: there is no strip and every prompt is a modal. The rest of
the `minibuffer` settings are `max_rows` (candidate rows shown, 15), `show_count` (the match count
before the prompt, true), `message_timeout` (how long a message stays, 4000 ms) and
`key_hint_delay` (how long a pending key sequence waits before its keys are shown, 500 ms).

## Scratch buffers

A scratch buffer is a buffer that belongs to no file, like `*scratch*` in Emacs. It is on by default.
The commands are in M-x (the command palette):

| Command | What it does |
|---|---|
| `buffer: scratch` | show `*scratch*`, making it when it does not exist; with a prefix argument it opens in the other pane, or in a pane split off to the right |
| `buffer: new scratch` | ask for a name (`Scratch buffer name: `, filled in with the next free `*scratch-2*`, `*scratch-3*` and so on) and show the buffer of that name, making it when needed |
| `buffer: fundamental mode` | turn fundamental mode on for the buffer, so it has no language; a file keeps its path and saves as usual |
| `buffer: kill scratch` | kill the scratch buffer (C-x k in a scratch editor); anything else is closed as usual |
| `buffer: toggle read only` | switch the buffer between read-only and editable |

The new-file actions make scratch buffers too: a new file takes the next free numbered name.

- **Close and kill.** Closing a scratch tab hides the buffer and asks nothing. Its text comes back
  with `buffer: scratch` (or `buffer: new scratch` with its name), or from the buffer switcher (C-x b),
  which marks an open scratch buffer `scratch` in its kind column and lists a hidden one after the open
  items. A hidden scratch buffer with no text is dropped. Killing one (`C-x k`, `buffer: kill scratch`,
  or C-k on its row in the switcher) discards it and asks nothing either.
- **Quit.** Quitting shows no dialog and nothing is written to disk. The echo area says
  `Scratch buffers with text will be discarded: *scratch*, *scratch-2*` and the same line is logged
  once. It names the scratch buffers with more than `scratch_buffers.quit_notice_chars` characters,
  oldest first, and there is no line when none has that many.
- **No persistence.** Scratch text lives for the session only. After a restart `*scratch*` is empty.
- **Saving.** C-x C-s asks for a path in the minibuffer (`Write file: `); a relative path starts from the
  directory of the most recent file, or the first worktree, and `~` is your home. A directory that does
  not exist is refused, and an existing file is overwritten only after you answer `yes`. Once it has a
  file the buffer is a file buffer: its tab shows the file name, its language follows the file, and its
  scratch name is free again.
- **Appending from other features.** A feature that sends output over time to a named scratch buffer
  (such as `*output*`) appends to it: a call goes in a mebibyte per turn, so typing and drawing go on,
  calls land in order, one call is one undo step, and a cursor at the end follows the end. A buffer made
  this way is trimmed from the top when an append would take it past `scratch_buffers.append_limit_mb`:
  a new buffer replaces it, holding the line `[older text trimmed]` and the newest three quarters of the
  limit, cut at the start of a line. Undo history from before a trim is lost. A buffer you made with
  a command is never trimmed.
- **One long line.** The cut moves forward to a line start. When no newline follows the cut point,
  because the older text is one huge line, the trim cuts in the middle of that line (at a character
  boundary) instead.

Three settings, under `scratch_buffers`:

- `scratch_buffers.enabled` (true): when false the commands are hidden from M-x (their keys only say
  `Scratch buffers are off`), the new-file actions make ordinary untitled buffers and the switcher shows
  no scratch rows. The append interface keeps working.
- `scratch_buffers.append_limit_mb` (64): the size an appended buffer may reach before it is trimmed,
  from 1 to 1024.
- `scratch_buffers.quit_notice_chars` (200): a scratch buffer needs more than this many characters to
  be named in the quit notice.

The prompts of this feature are `scratch_buffer_name`, `scratch_write_file` and `scratch_overwrite` in
`minibuffer.enabled_for`.

## Saving a scratch buffer

With `scratch_buffers.save_flow` on (the default), C-x C-s (and C-x C-w) in a scratch buffer opens a
save modal instead of asking for a path. It lists your projects, then `Make a new project`,
`Save as a scratch note` and `Save as a file`; type to filter and RET to pick.

- **A project or `Save as a scratch note`** asks for the note's name, then writes the note in that
  project's notes folder (or in the scratch notes) and opens it in the tab of the scratch buffer.
- **`Make a new project`** asks for the project's name first (the hint is `project-<n>`), then the
  note's name. The project is made only on the last RET, so canceling makes nothing.
- **`Save as a file`** asks for a path like before (`Write file: `).

Canceling any step writes nothing. A failed write leaves the scratch buffer as it was, with its text.

Two commands move a note that already exists: `notes: copy to other project` and `notes: move to
other project` work on the project note or scratch note in the active editor or on a row of
`scratch: list`. They pick the target project in the same modal and ask for a name, the note's own
name being the hint. A move takes the tabs of the note with it; a taken name is refused. `project:
set up` is listed with these commands, and `scratch: rename` is a scratch command.

Set `scratch_buffers.save_flow` to `false` to get the plain path prompt back; the `notes:` copy and
move commands and `project: set up` are then hidden from M-x. There are no key bindings for the
new commands.

## Scratch notes

Scratch notes are quick Markdown notes that live outside any project, for a thought you want to keep
without making a file for it. They are on by default; `scratch.enabled` turns them off, and while it
is off the scratch commands are hidden from the command palette and only say `Scratch notes are off
(scratch.enabled)`. The settings page has a "Scratch Notes" section under Editor.

| Command | What it does |
|---|---|
| `scratch: new` | start a new note in a tab |
| `scratch: list` | open the list of notes in a tab: a preview, the created and modified dates, and the last opened date when the list is sorted by it |
| `scratch: sort` | ask by which field to sort the list |
| `scratch: sort by created`, `scratch: sort by modified`, `scratch: sort by last opened` | sort by that field at once, without asking |
| `scratch: delete` | delete the note on the list's row, or the note of the active tab |
| `scratch: rename` | rename the note on the list's row, or the note of the active tab: the prompt starts with its current name, selected, and you type the new name; an invalid or taken name is refused and the prompt stays open |

Keys under each profile (the leader is the one of [Keybinding profiles](#keybinding-profiles)):

| Profile | New | List | Sort |
|---|---|---|---|
| Emacs | C-c s n | C-c s l | C-c s s |
| VS Code | `ctrl-k b s n` | `ctrl-k b s l` | `ctrl-k b s s` |
| Vim | `space s n` | `space s l` | `space s s` |

`ctrl-k b` is `cmd-k b` on macOS and also works under Vim. In the Helix keymap `space s` is the
outline toggle; the scratch leader chords shadow it, so Helix users open the outline by command
(`outline: toggle` in M-x).

Keys inside the list (under every profile): RET opens the note on the row, `s` sorts, `d` deletes, `g`
reads the folder again (refresh) and `q` closes the list. `j`, `k`, `n`, `p`, the arrow keys, C-n and
C-p move the cursor, and home and end (alt-< and alt->) go to the first and last row.

- **Where the notes live.** In the `scratch` folder of the bongos data directory: one Markdown file
  per note (`<id>.md`, the id being the creation time and six random letters) and an `index.json` that
  holds each note's dates, preview and the sort. The first non-blank line of a note, without its
  leading `#`s, is its preview. Files you copy into the folder by hand become notes.
- **Autosave.** A note is saved when you stop typing for `scratch.autosave_delay` milliseconds
  (1000 by default, held between 200 and 10000), and again when bongos quits.
- **Sorting.** The list shows the newest first, by modified date until you choose otherwise. The
  choice is kept in `index.json`. A prefix argument (C-u) before a sort command reverses the order.
- **Names.** A note has a name, and the list shows it. A note without one is asked for a name once, when you first save it through the save modal; `scratch: rename` changes it later.
- **Delete.** `scratch: delete` asks `Delete note "<title>"? (yes or no)` and deletes only on `yes`.
  The file is removed, not moved to a trash.
- **Index rebuild.** `index.json` is a cache of the files. If it is missing, or does not parse, it is
  rebuilt from the note files; a damaged one is first kept as `index.json.damaged`.
- **Minibuffer.** The sort prompt and the delete question are in `minibuffer.enabled_for` as
  `scratch_sort`, `scratch_delete` and `scratch_rename`; the save modal's steps are `scratch_save_where`, `scratch_save_project` and `scratch_save_name`.

## Notes

Notes are durable Markdown files that belong to a task or a project: they live in the `notes` folder
of the task's or project's own directory, so they stay with the work and are never written under a
repository. They are not [scratch notes](#scratch-notes), which are quick, project-less notes kept
in the bongos data directory. Notes are on by default; `notes.enabled` turns them off, and while it
is off the notes commands are hidden from the command palette and only say `Notes are off
(notes.enabled)`. The settings page has a "Notes" section under Work, with `notes.enabled` and
`notes.open_default_with_chat`.

The commands act on the focused task. A prefix argument (C-u) makes the ones that read it work on the
task's project instead; with no focused task they work on every project.

| Command | What it does |
|---|---|
| `notes: list` | list the notes, with their kind and modified time; RET opens one and M-o offers more actions |
| `notes: new` | start a new note, asking for its title |
| `notes: add link` | add a link note (a url kept in a `.link.toml` file, for a page that lives elsewhere) |
| `notes: open default` | open the default note: `task.md` or `project.md`, or the one the notes manifest names |
| `notes: set default`, `notes: rename`, `notes: rename file`, `notes: delete` | change a note |
| `notes: move to project`, `notes: move to task` | move a note to another project or task |
| `notes: open in browser` | open a link note's url |
| `notes: open folder`, `notes: reveal in file manager` | show the notes folder in the project panel or in the system file manager |
| `notes: insert reference` | insert the reference to a note (`notes/<file>`) at the cursor |

`notes: list`, `new`, `add link`, `open default`, `open folder` and `reveal in file manager` read the
prefix argument; the rest ignore it.

Six of the commands have keys (the leader is the one of [Keybinding profiles](#keybinding-profiles)):

| Command | Emacs | VS Code | Vim |
|---|---|---|---|
| `notes: new` | C-c n n | `ctrl-k b n n` | `space n n` |
| `notes: list` | C-c n l | `ctrl-k b n l` | `space n l` |
| `notes: add link` | C-c n a | `ctrl-k b n a` | `space n a` |
| `notes: open default` | C-c n o | `ctrl-k b n o` | `space n o` |
| `notes: set default` | C-c n d | `ctrl-k b n d` | `space n d` |
| `notes: insert reference` | C-c n i | `ctrl-k b n i` | `space n i` |

`ctrl-k b` is `cmd-k b` on macOS and also works under Vim. With Command as Meta on macOS, the
toolchain picker keeps its own `C-c n` (add a toolchain).

When `notes.open_default_with_chat` is true (the default), a chat that starts or resumes opens its
task's default note beside it and keeps focus. Written note references in prompts files and notes are
marked when they point at no note.

## Review mode

Review mode reads a GitHub pull request in a tab and keeps your review notes beside it. It is on by
default; `review.enabled` turns it off, and while it is off the review commands are hidden from the
command palette and only say `Review mode is off (review.enabled)`.

**Entry.** `task: new review` (`C-c w r`) asks for a pull request URL such as
`https://github.com/acme/billing/pull/418`, makes a review task in the project whose repository has
that pull request, starts the task (its own worktree on the pull request's head), opens the Review
tab and then the start dialog. The start dialog offers the workflows of `review.workflows` (key `1`
to `4` picks a row, RET starts) or `None, just review`. `review: start`, `open`, `exit`, `switch pr`
and `run workflow` come back to it later; a task with several pull requests (a stack) asks which one
first.

**Layout.** The tab shows, top to bottom, a top bar (number, title, state, the base branch, the pull
request it is stacked on, head, checks, age), a strip of artifacts (the explanation and findings
workflows write, and `notes.md`; a stale one is marked, a human-only one is locked), then three
columns: the files, a unified diff with the review threads and your notes drawn between its lines,
and the description with the threads list. `review: toggle layout` (`C-c r l`) moves the right
column under the diff. A stacked pull request is diffed against the branch it is stacked on;
`review: diff against trunk` (`C-c r t`) shows the cumulative diff, labelled. `review.file_list`,
`review.show_artifacts_strip`, `review.collapse_changed_lines`, `review.generated_patterns` and the
others are on the settings page.

**Notes.** A note is a heading in `notes.md`, in the pull request's folder of the task
(`review/<owner>/<repo>/<number>/notes.md`):

````markdown
# Review notes: acme/billing#418

## Rounds half-up
file: src/money.rs:42-44, new, 9f3c2ab1
id: n1 · by: kyle · state: draft
```snippet
    let cents = (amount * 100.0).round();
```

Rounds half-up, the spec says half-even.

### Verdict
by: agent · checked: 5d1c
Correct: `round()` rounds half away from zero.
````

`file: pr` (or no `file:` line) is a note on the whole pull request. A note with no `by:` is the
agent's. You and your agents both write the file; an edit from outside shows in the tab at once. A
note whose line left the diff when the head moved is marked stale. `review: add note` (`C-c r a`)
writes one; the note stays on your machine until you post it.

**Posting.** Nothing reaches GitHub on its own. A reply, a resolve, a new thread, a posted note and a
submitted review are each a command you run in a window, and each asks first (`y` posts, anything
else does not). No agent tool or workflow can post. `review: submit` (`C-c r S`) opens a dialog
with a verdict (comment, approve, request changes) and a summary; notes whose line left the diff are
added to the review body as `path:line`, and the other unposted notes can be posted as threads from
the dialog, each at once.

**GitHub login.** bongos reads and writes GitHub only through the GitHub CLI and git. Install it and run
`gh auth login`; a tab with no CLI, or a logged-out one, shows the fix in a banner, and notes keep
saving. `review.gh_command` names another program and `review.gh_timeout_seconds` bounds a call.

**Keys** (Emacs base; `C-c r` then):

| Key | Command |
|---|---|
| `s` `o` `q` | start, open, exit |
| `p` `t` `T` `l` | switch pull request, diff against trunk, threads list, toggle layout |
| `g` `S` | refresh, submit |
| `a` `A` `E` `x` `P` | add note, add pull request note, edit note, discard note, post note |
| `n` `N` `F` `k` | next note, previous note, open `notes.md`, prune discarded notes |
| `r` `c` `X` `u` | reply, new thread, resolve, unresolve |
| `w` `R` `i` `Z` | run workflow, regenerate artifact, show artifacts, toggle the strip |
| `D` `h` `f` `;` `e` `b` | description, ask the agent, open in editor, all files, expand context, open in browser |

In the file list, `t` toggles the file tree. In the diff: `n` `p` move by hunk, `N` `P` by file, `]` `[` by thread, `v` marks the file viewed, `o`
opens it in an editor, and `e`, `d`, `s` edit, discard and post the note at point. In a note or reply
editor, `C-c C-c` saves and `C-c C-k` cancels; in the submit dialog `C-c C-c` submits, `C-x C-s`
saves the summary as a draft and `C-g` closes it.

**Privacy.** bongos itself contacts GitHub only through `gh` and git: every `gh api` call names
`github.com`, `GH_HOST` is ignored, and bongos never reads or stores a token.

## Diagrams

A diagram is a canvas of boxes and arrows, each box bound to code. It opens as a tab.

- `C-c d g` draws a diagram of the selection, else the symbol or file at point. It runs the
  `diagram code` workflow (`diagram.generate_workflow`). `C-u C-c d g` asks for a prompt first.
- `C-c d G` draws the open diagram again from its saved prompt and scope. Notes, pins and collapsed
  state of boxes that still exist are kept; notes of boxes that vanished move to Unattached.
- `C-c d o` opens a diagram, `C-c d l` lists the task's diagrams, `C-c d c` sends its notes to the
  task's chat, `C-c d f` shows its files, `C-c d h` keeps it from chat sessions or shares it.

### Canvas keys

| Keys | Action |
| --- | --- |
| `Tab` `S-Tab` | next, previous box |
| arrows | select the box above, below, left, right |
| `f` `B` | follow an arrow out of, into the box |
| `^` `v` | parent, first child |
| `+` `-` `*` `_` | expand, collapse, expand all, collapse all |
| `o` `O` | open the box's code, its diff |
| `RET` | focus mode |
| `n` `N` | add a note, show the notes |
| `L` | auto layout (`C-u L` clears the pins) |
| `0` `.` | fit the diagram, fit the selection |
| `C-s` | search the boxes; in the prompt `C-s` `C-r` next and previous, `M-r` plain or regexp |
| `m` `t` | minimap, flip the direction |
| `!` `b` | list moved and stale boxes, rebind a box to its moved code (`C-u b`: every moved box) |
| `P` | accept an agent's proposals |
| `C-b` `C-f` `C-p` `C-n` | pan (with `Shift`, a large step) |
| `C-+` `C--` | zoom in, out |
| `Esc` `q` | clear the selection, close |

### Focus mode

`RET` puts the box's code and its note next to the diagram (or a strip of it). `]` `[` go to the
next and previous box, `^` `v` to the parent and child, `s` toggles the strip, `n` writes the box's
note and puts the cursor in it in the note pane, and `Esc` leaves.

### Notes

A note is a Markdown file, `notes/<slug>/<box-id>.md` in the task directory. It starts with a
`# Title` heading and a header line (`diagram: ... · box: ... · code: path:1-9`); only that line is
ever rewritten. A note whose box is gone is never deleted: it lists under Unattached.

### Files

Diagrams live in the task directory as `diagrams/<slug>.canvas`, a [JSON Canvas](https://jsoncanvas.org)
file. Other tools see plain boxes and arrows; a `bongos` object on the file and on each box holds
the title, direction, how it was generated, and per box its code (path, lines, symbol, snippet and
whether it is `ok`, `moved` or `stale`), PR hunks, parent, pin and note. Keys bongos does not know
are kept. Writes are atomic and re-read the file first, so edits made outside survive. An agent
proposes boxes in `diagrams/<slug>.proposed.json`; they show dimmed, and `P` adds them as ordinary
boxes without touching the ones you have (a proposal whose id is taken is skipped).

### In a review

The review start dialog lists `explain and diagram PR` as row 4 (key `4`) in the default
`review.workflows`. It explains the PR and writes `diagrams/pr-structure.canvas`. The Review tab
shows a chip `from diagram: <title>` while it follows a box, and `n` `p` step through that box's
hunks. What a click on a box opens is `diagram.review_click_mode`: `diff` (default), `code` or
`ask` (which currently shows the diff). `C-c r m` cycles the mode for the task and `C-c r y` shows
the box for the hunk at the cursor.

### Privacy

Diagrams, notes and proposals are files on your machine; the diagram code makes no network
calls (workflow agents still reach their model provider). `C-c d h` makes a diagram, its notes
and the drafts the workflow wrote for it (`diagram-draft-<slug>.json`) human-only: an agent asking for it gets the answer it would get for a diagram that does not exist, and
`C-c d c` refuses to send it. Of a shared diagram an agent sees only the shared notes. Human-only
files are left out of the artifact list given to agents. `diagram.enabled: false` hides every
diagram command, which then says "Diagrams are off (diagram.enabled)", and stops review diagrams.
The other `diagram` settings are `direction`, `minimap`, `rebind_debounce_ms` and `max_boxes`.

## Freeform diagrams

A freeform diagram is a sketch drawn by hand: boxes, arrows and groups on an empty canvas, with no
code behind them. `C-c d n` asks for a title and opens a new one in the current task
(`diagrams/<slug>.canvas`, with `kind: freeform`). It is the same JSON Canvas file as a review
diagram. `C-c d b` binds the selected box to the lines selected in a code editor, and `C-c d r`
turns the sketch into a review diagram once a box is bound (it says so when none is).

### Keys

These work on a freeform canvas. The other keys of a review diagram work there too, except `v` `t` `n` `b` `RET` `Tab` and `S-Tab`, which a freeform canvas takes for itself.

| Keys | Action |
| --- | --- |
| `v` `t` `a` `g` `n` | select, text, arrow, group, note tool (`g` with boxes selected wraps them in a group) |
| `b` `C-RET` | new box, which also makes the box tool active; `C-RET` beside the selected box |
| `Tab` `C-Tab` `S-Tab` | new box connected from the selected one, a branch across the flow, back to the source (its title is edited, so `Up` and `Down` make a sibling of it) |
| `Up` `Down` in a title | on the first or last line, a sibling box across the flow; `C-k` asks the kind of the box, `Esc` ends the edit |
| `p` | show or hide the tool palette |
| `k` `l` `y` `r` | set the kind, edit the label of an arrow, arrow style, reverse the arrow |
| `c` `C` | connect, disconnect two boxes |
| `RET` | edit the title |
| `-` `+` | collapse, expand a group |
| `L` `0` `;` | auto layout, fit, snap on or off |
| `M-w` `C-w` `C-y` `C-d` | copy, cut, paste, duplicate (a paste keeps the arrows among the boxes copied) |
| `C-/` `C-?` `C-x u` | undo, redo, the undo tree |
| `S-` arrows, `C-S-` arrows | resize by a grid step, by one unit |
| `C-c d a` `l` `r` `t` `b` `c` | align left, right, top, bottom, center |
| `C-c d d` `h` `v` | distribute horizontally, vertically |
| `Esc` | the select tool, nothing selected |
| `Delete` `Backspace` | delete the selection |

The mouse works with the tools of the palette: a drag with the box or group tool draws one, a drag
from box to box with the arrow tool draws an arrow, a double click on an arrow asks for its label.
Dragging a box keeps its arrows attached, and moving a group moves its boxes. The note tool on a box
adds the box's note (`notes/<slug>/<box-id>.md`); on empty canvas it writes a sticky note,
`notes/<slug>/sticky-<n>.md`, which takes the first number not used by a file in the folder, so a
sticky an agent wrote at the same time is never overwritten.

### Settings

| Setting | Default | |
| --- | --- | --- |
| `diagram.freeform` | `true` | freeform diagrams on; off hides their commands |
| `diagram.grid_size` | `16` | the snap grid, in diagram units |
| `diagram.snap` | `true` | moving and resizing snap to the grid and to nearby boxes |
| `diagram.palette` | `true` | the tool palette shows when a sketch opens |
| `diagram.handoff_prompt` | a build prompt | what the message of send to chat starts with |
| `diagram.export_scale` | `2` | pixels per diagram unit in a PNG export |
| `diagram.publish` | `true` | publishing a diagram as a web page on; off hides its commands |
| `diagram.publish_permalinks` | `false` | a box bound to code links to its lines on GitHub on the page |
| `diagram.publish_hosts` | `["claude.ai"]` | the hosts a diagram may be published to |
| `diagram.publish_timeout_secs` | `600` | seconds a publish may take before it gives up |
| `diagram.suggestions.enabled` | `true` | autocomplete suggestions on |
| `diagram.suggestions.call_cap` | `300` | the most model calls suggestions make |
| `diagram.suggestions.model` | `claude-haiku-5-5` | the model that makes suggestions |
| `diagram.suggestions.local_endpoint` | `null` | a local model endpoint; null uses the hosted model |
| `diagram.suggestions.idle_ms` | `600` | milliseconds after the last edit before a suggestion is asked for |
| `diagram.suggestions.turns_per_process` | `30` | suggestions one model process answers before a new one starts |
| `diagram.suggestions.silence_after` | `20` | suggestions shown before going quiet when too few are accepted |
| `diagram.suggestions.silence_min_accepted` | `1` | the fewest accepted among the last `silence_after` |

They are also on the settings page under Diagrams.

### Export

`C-c d e` exports the diagram in view (a review diagram too) as SVG, PNG or HTML: it asks for the format,
for the whole diagram or the selection when something is selected, and for a path
(`exports/<slug>.svg`, `.png` or `.html` in the task directory first); a file that exists asks before it is
replaced. The picture covers the boxes and arrows with a margin of 16 units, and a PNG is the SVG
at `diagram.export_scale` times its size.

### Publishing diagrams

`C-c d p` publishes the diagram in view as a self-contained web page and copies its address. The
page loads nothing from outside. Before anything is sent a summary tab lists what the page holds
and asks Cancel or Publish. The page goes up through a Claude chat that runs the `publish-diagram`
skill, so publishing needs a Claude agent command (`chats.agents.claude.command`); without one
it refuses, and `C-c d e` still writes the page as an HTML file (the third format it offers).

- `C-c d p` publishes, or republishes: a diagram that was published before is updated in place and
  keeps its address. The address and time are recorded in the diagram's file.
- `C-c d w` opens the published page in the browser.
- `C-c d u` unpublishes: it clears the record, then asks whether to delete the page ("Delete the
  artifact") or keep it live, unlinked.
- `C-c d l` marks a published diagram's row with "published" and its date and time.

The settings are `diagram.publish` (on by default; off hides the commands), `diagram.publish_hosts`
(the hosts an address may be on, `claude.ai` by default), `diagram.publish_permalinks` (bound
boxes link to GitHub at the current commit) and `diagram.publish_timeout_secs`. In the Vim and VS Code
keymaps the commands follow the usual rule (`space d p`, `ctrl-k b d p`; `cmd-k b d p` on macOS).

Privacy: only what an agent may already read is published. A human-only diagram (`C-c d h`) is
refused, and a human-only note or sticky is never in the page, whatever the export or publish asks
for. A copy made by `diagram: duplicate diagram` is as private as its original, and does not
inherit its page.

### Send to chat

`C-c d c` on a sketch asks which of the task's running chats gets it, or starts a new Claude
session, and then asks for the message: the path of the canvas, of its outline and of its
notes, followed by `diagram.handoff_prompt`. `RET` sends and submits it. The outline,
`diagrams/<slug>.outline.md`, is written from the canvas whenever it changes (it says so on its first
line and is never to be edited): every box, arrow, group and note, with kinds, labels and the
decisions a box still needs. A human-only sketch (`C-c d h`) is refused, and its outline and sticky
notes are human-only from the moment they exist.

## Diagram suggestions

While a diagram sits idle, bongos proposes the next boxes, edges and titles as ghosts, drawn dimmed
on the canvas. `Tab` accepts the ghost in view, `M-]` and `M-[` show the next and the previous
proposal. A box title being typed in a sketch is completed the
same way, and `M-]` and `M-[` there cycle the proposals instead of the edit predictions of an editor.
`C-c d s` turns suggestions on or off.

Suggestions use your Claude CLI login, so there is nothing to configure; with
`diagram.suggestions.local_endpoint` set to the address of a local model they go there instead. The
settings, all under `diagram.suggestions` and on the settings page under Diagrams (user level
only), are listed in the table of the freeform diagram settings. `call_cap` is the most model calls
suggestions make (300 by default), and `idle_ms` is how long a diagram sits idle before one is
asked for. Suggestions silence themselves when they are not wanted: after `silence_after` (20)
shown with fewer than `silence_min_accepted` (1) accepted, they stop.

## Rich markdown

A markdown file (`.md`) opens in the live view: the text is set in the UI font at 16 px (it follows
the buffer font zoom), the markup of what is off the cursor is hidden, and what is left is styled.
The buffer text never changes: what you see is the file's own text with some of it folded away, so
saving, search, undo and the kill ring work on the real characters. The line numbers and the gutter
are hidden in the live view and come back in source mode. A prompts file and every other buffer
that is not markdown are not touched.

What the live view draws:

- Bold, italic and strikethrough, code spans and fenced code blocks (in the code font, the blocks
  on a shaded background), links (their text is styled and `[`, `](url)` are hidden) and autolinks.
- Headings of levels 1 to 3 at 1.875, 1.5 and 1.25 times the body size, with one row of space above
  levels 1 and 2; levels 4 to 6 are styled without a larger size.
- Bullets for `-`, `*` and `+` items (ordered markers such as `1.` stay as typed), task boxes, quote
  bars, horizontal rules, and a table's delimiter row as a separator line.
- Tables as aligned grids: each column is as wide as its widest cell, the header row is bold and
  the pipes are drawn as thin rules. Each row is still one line of text, so the cursor moves as in
  any other buffer.
- Images below their links: an image link whose url is a local file (a path relative to the markdown
  file, an absolute path or a `file://` url) shows the picture under the link, scaled down to the
  text width and at most 20 rows tall. A missing file, a file that cannot be read and a remote url
  (`https:`, `data:`) get no picture and the link stays as text.

The markup of an element comes back as typed while the cursor is in it, ends included: the asterisks
of the bold word the cursor is on, the `[`, `](url)` of the link, the `# ` of the heading line, the
fences of a code block and the delimiter row of a table. It hides again when the cursor leaves, and
the cursor never stops inside hidden markup. A click on a task's box checks or unchecks the task.

`markdown: toggle live view` (M-x) switches the current file between the live view and the source
(the file as plain text, with the markdown highlighting). Every editor of that file follows, and
other files stay as they are. The markdown commands are in the command palette, and under the Emacs
base keymap these keys run them in a markdown editor (the vim and VS Code profiles get the leader
forms, `space M v` in vim normal and visual mode and `ctrl-k b M v` in VS Code, and likewise for the
rest; `docs/keybindings.md` lists every chord):

| Key | Command |
|---|---|
| C-c M v | markdown: toggle live view |
| C-c M i | markdown: insert block: asks for a heading, bullet, checkbox, code block, table, quote or divider in the minibuffer and inserts it on an empty line or after the current line; code blocks, tables and dividers get a blank line around them |
| C-c M p, C-c M n | markdown: move block up, move block down: swaps the block at point (the innermost list item, else the code block, table or paragraph, else the heading section) with its neighbor, one undo step; a prefix argument repeats it, and the echo area says `No block above` or `No block below` at the end |
| C-c M x | markdown: toggle checkbox: checks or unchecks the task at point |
| TAB, S-TAB | in a table row: the next or previous cell, wrapping across rows and skipping the delimiter row (`End of table` past the last or before the first cell). A snippet tabstop, an edit prediction and a completion menu keep TAB as in code |

Outside a markdown editor these commands echo `Not a markdown buffer`. RET continues a list in
both modes.

Settings, also on the settings page under Markdown:

```json
{ "markdown": { "live_view": true, "live_view_max_file_size": 5000000 } }
```

`live_view` is whether markdown files open in the live view (`false` opens them as source). A file
larger than `live_view_max_file_size` bytes (5,000,000 by default; `0` means no limit) opens as
source and the echo area says so; `markdown: toggle live view` turns the live view on for it anyway.
`markdown_block` is in `minibuffer.enabled_for`, so the insert block prompt is in the strip.

Not included: pictures from the web, and setext headings (a title over `=====`), which stay as
text.

## Modal minibuffer

By default (`minibuffer.style` is `"modal"`) pickers open in a centered dialog over a dimmed window
instead of in the strip. Go to file, project search and the other pickers with a preview open a large
dialog (900 px wide, a title, the list on the left and the preview on the right); M-x and the other
pickers without a preview open a compact one (560 px). A yes/no question is a compact dialog with
the question and two buttons, `y` and `n` answer, and Enter picks the safe default. The dialog keeps
the same rows, count, key hints and keys as the strip, Esc, C-g or a click on the dim closes it and
focus returns where it was, and it never covers the status bar. Inline prompts (isearch and query
replace) still use the one-line strip.

To get the strip for every prompt, run `minibuffer: set style` from the command palette and pick
`minibuffer`, or set it yourself:

```json
{ "minibuffer": { "style": "minibuffer" } }
```

`ctrl-shift-p` opens the command palette from anywhere in the window under every keymap profile
(`cmd-shift-p` on macOS), next to `M-x` under the Emacs keymap.

## Inbox items

The inbox is a list of items that agents, workflows and scripts leave for you. An item is a file;
anything that can write a file can post one. Open the inbox with `C-c i` (Emacs keys) or the
`inbox: open` command. The unread count shows in the status bar and nothing else interrupts you: no
toast, no sound, no window.

It is on by default. `"inbox": { "enabled": false }` turns it off: bongos then neither creates,
reads nor watches `~/.bongos/inbox`.

### Layout

```
~/.bongos/inbox/
  tmp/       files being written; bongos never looks here
  new/       delivered, not yet read
  cur/       items bongos has marked: <name>:2,<flags>
  archive/   dismissed items, kept for good (bongos never deletes one)
```

This is Maildir. Bongos creates the four directories (mode `0700`) when it starts.

**Delivery contract.** Write the whole file under a name that is not yet used in `tmp/`, then `mv`
it into `new/` (same file system, so the move is atomic). Bongos ignores `tmp/`, so it never sees a
half-written item. A file written straight into `new/` can be read before it is complete and show
as unreadable. The name is any text that does not start with `.` and has no `:`; the suggested
form is `<YYYYMMDDTHHMMSSZ>-<source>-<random>.md`, which sorts by time and opens with markdown
highlighting.

**Read state** is in the name, as in Maildir. Everything in `new/` is unread. `RET` on an item
renames it to `cur/<name>:2,S`; `u` renames it to `cur/<name>:2,` (an item never goes back to
`new/`). An item is read when it is in `cur/` and its flags (the letters after `:2,`) include `S`;
bongos sets and clears only `S` and leaves any other letter alone. `d` moves the item to
`archive/<name>:2,<flags>`. Bongos renames files and never rewrites one, so the bytes you delivered
are the bytes in the archive.

### File format

```
---
inbox-version: 1
kind: decision-default
created: 2026-11-26T09:30:00Z
source: myproject/overnight-refactor
group: overnight-refactor
target: src/cache.rs:42
summary: Chose a SQLite cache over plain files
actions: [accept, overturn]
---
The unattended run took the default without asking. The record names the step
and the alternatives it rejected.
```

The header is the lines between the first `---` (which must be the first line) and the next `---`.
Each line is `key: value`; the value is everything after the first colon, trimmed. What follows the
second `---` is the body, free text shown as written (a fenced diff is drawn as a diff).

| Field | Required | Meaning |
|---|---|---|
| `inbox-version` | yes | `1`. A higher number makes the item unreadable ("newer item format") instead of guessed at. |
| `kind` | yes | What sort of item this is, for example `decision-default`, `workflow-healed`, `manual-check`, `run-finished`, `run-failed`, `run-waiting`, `rebase-needed`. Any other word is shown as it is written. |
| `created` | yes | When it happened, RFC 3339 (`2026-11-26T09:30:00Z`). Rows are ordered newest first by it and show its age. |
| `source` | yes | Who posted it, `<project>/<what>`. The part before the first `/` is the project shown on the row. |
| `summary` | yes | One line, the row's title. |
| `actions` | yes | The actions you offer, as a list: `[accept, overturn]`, or `[]` for none. They are names, not commands: bongos runs only actions it has registered (`open`, `dismiss`, `accept`, `done`, `overturn`, `open-task`, `open-run`) and shows the others as `open` and `dismiss`. |
| `group` | no | Items that share a `group` (or, without one, a `source`) collapse into one row, `<source>: <n> items (<u> unread)`; `d` on it archives them all. |
| `target` | no | What `o` opens: a path (absolute, `~/`, or relative to an open project) with an optional `:<line>`, `task:<id>` or `run:<id>`. A target that no longer exists marks the row `stale`. |
| any other key | no | Kept and ignored, so the format can grow. `approval: unverified` on a `decision-default` item marks its row `unverified`. |

A file that does not parse (no header, a missing required field, a bad `created` or `actions`)
still shows as an unreadable row that names the problem; `open` shows the file and `d` archives it.
A file over 1 MiB shows its header only. Item text is never logged.

### Posting from a shell

```sh
inbox="$HOME/.bongos/inbox"
name="$(date -u +%Y%m%dT%H%M%SZ)-myproject-$$.md"
printf '%s\n' \
  '---' \
  'inbox-version: 1' \
  'kind: run-finished' \
  "created: $(date -u +%Y-%m-%dT%H:%M:%SZ)" \
  'source: myproject/nightly' \
  'summary: Finished in 14 minutes' \
  'actions: [open]' \
  '---' \
  'The nightly index finished without problems.' \
  >"$inbox/tmp/$name"
mv "$inbox/tmp/$name" "$inbox/new/$name"
```

Bongos ships no helper program for posting: the file format above is the interface.

## Desktop notifications

Bongos can show a desktop notification for three things: a lane run waiting on a person
(`notifications.lane_gates`, on by default), a new inbox item (`notifications.inbox`, off by
default; `notifications.inbox_kinds` picks which kinds of item) and a finished, failed or waiting
run (`notifications.runs`, off by default). Nothing shows until the master switch
`notifications.enabled` (off by default) is on. Items that arrive close together become one
notification, such as "5 new inbox items", and the same event never notifies twice. While a bongos
window has focus no notification shows, unless `notifications.when_focused` is on;
`notifications.sound` adds a sound. Items already in the inbox when the app starts, or that arrived
while notifications were off, are never announced.

- **Settings page.** The Notifications page of the settings editor holds every switch above.
- **Commands.** `notifications: send test` sends a test notification and says in the echo area
  whether it was delivered, or why not (the switch is off, no notification service is running, or
  the notification command is not installed). `notifications: toggle` flips
  `notifications.enabled` in your settings file and says which way it went.
- **Platforms.** On Linux bongos talks to the session's notification service over D-Bus and falls
  back to the `notify-send` command; on macOS it uses Notification Center and falls back to
  `osascript`.
- **Clicking a notification.** It brings the bongos window forward and opens what the
  notification is about: the inbox for a burst of items, the item itself for a single one. When no
  window is open, the click starts bongos with that target, or hands it to the system's opener.

## Everything is a buffer

The project tree, outline, git view, terminals, Work, chats and the like are buffers: each lives in
the buffer list whether or not a window shows it, and none of them is a panel in a dock.

- The keys that used to toggle a panel no longer toggle. The same key shows the buffer in a window
  (`work: show`, `chat: show list`, and the matching commands of the other views), or selects its
  window if it is already shown. `C-x 0` hides it, as for every buffer, because a buffer has no
  toggle state.
- Closing a tab hides the buffer instead of killing it. This holds for every way of closing a tab,
  including `ctrl-w` in the vscode and vim profiles and any binding of `pane::CloseActiveItem`: the
  binding is unchanged, but it hides. The buffer stays alive, keeps its place and any unsaved text,
  and is listed in the buffer list (`C-x b`); kill it with `C-x k` or from the switcher. A modified
  file is asked about at quit and at `C-x k`, not at close.
  Two settings tune this:
  - `buffers.max_hidden_live_processes` (8): how many hidden buffers may keep a running process
    (a terminal or a chat), kept between 1 and 64.
  - `buffers.keep_parsed_hidden_files` (32): how many hidden clean file buffers keep their parsed state.

  Both are on the Editor page of the settings window.

## Buffer list

`C-x C-b` opens `*Buffer List*`, a buffer that lists every live buffer: files, terminals, scratch
buffers, chats, Work, Runs and the rest, whether or not a window shows one. It opens in the active
pane and is itself a buffer, so `q` (`buffer list: bury`) puts back the buffer the pane showed before.

- Rows are grouped by project, then by task, and each group folds with TAB. A row shows the name, the
  mode, the project and task, the file column (the path of a file, the working directory of a terminal
  or a scratch buffer), the state (`shown`, `hidden`, `running`) and how long ago it was visited. A
  row with a running process or a chat that waits for you has a dot.
- Move with `n` and `p` (or the arrow keys), `RET` visits the buffer on the line and `o` visits it in
  another window. `g` rebuilds the list, `,` cycles the sort, `f m` filters by mode, `f p` by project,
  `f s` cycles what is shown, and `F` clears the filters.
- Marks work as in Emacs: `d` marks a buffer to kill, `s` to save and `u` removes the mark. `x` runs the
  marks, saving first and then killing, and asks before killing a buffer with a running
  process or unsaved changes.
- `/` narrows the list by name as you type; `RET` keeps the narrowing and `C-g` puts back the old one.
  In that prompt the list's single-letter keys are text.
- From the `C-x b` switcher, `C-c C-b` opens the list narrowed to what you typed there
  (`buffer list: open from switcher`).
- The same list opens with `space b l` in the vim profile and `ctrl-k ctrl-b` (`cmd-k cmd-b` on macOS)
  in the vscode profile, and from the palette as `buffer list: open`. The keys are in
  `docs/keybindings.md`.

## Languages

Each language below gets highlighting, a language server and formatting with no setup. A server
is downloaded the first time a file of its language opens (see Privacy for the hosts), unless
`lsp.<server>.binary.path` points at one you installed. The status line names a language whose
server cannot be downloaded or started ("Java server unavailable: could not download jdtls"), or
a tool it is missing, and shows download progress. Its menu has Show logs (`languages.log` in the
logs directory, with the full cause), Retry, Cancel download and Dismiss; the same are in the
palette as `languages: show logs`, `languages: retry server` and `languages: cancel download`.

| Language | Server | Formatting | Tasks and tests |
|---|---|---|---|
| Rust | rust-analyzer, building into `<target>/rust-analyzer` so it never blocks your `cargo build` | rust-analyzer (rustfmt) | cargo tasks, gutter test runs |
| Python | basedpyright and ruff | ruff | pytest and unittest; the project's venv, uv, poetry or conda environment is picked with no setting |
| JavaScript, TypeScript, TSX | vtsls, ESLint, Tailwind | Prettier, or Biome | `package.json` scripts and test runners with the project's package manager |
| Java | jdtls, or the IntelliJ server where `kotlin.server` runs it (one server for Kotlin and Java) | jdtls | `java: show jdk` reports the JDKs |
| Terraform, OpenTofu (`.tf`, `.tofu`, `.tfvars`) | terraform-ls | `terraform fmt` through terraform-ls | |
| HTML, XML (`pom.xml`), HCL, TOML | none (highlighting only) | | |

Go, C, C++, CSS, JSON, YAML and Bash keep the servers bongos inherited.

- JavaScript package manager: `packageManager` in `package.json`, else the nearest lockfile
  (`bun.lock` or `bun.lockb`, `pnpm-lock.yaml`, `yarn.lock`, `package-lock.json`), else npm.
  Tasks run that manager only: a Bun project's scripts run as `bun run <script>`, its tests with
  `bun test` (or `bun x <runner>` for Jest and Vitest), and bongos never runs `npm`, `npx` or
  `node` for them. The language servers themselves still run on Node.js.
- Biome: with `biome.json` or `biome.jsonc` in the project, bongos runs the project's own
  `node_modules/@biomejs/biome` (it never downloads Biome) and formats with it instead of
  Prettier; ESLint stays off there unless the project also has an ESLint config.
- Java: jdtls runs on a JDK of its own, chosen apart from the JDK that imports the project. The
  server JDK is `java.server_jdk`, else the newest JDK 25 or newer found (`JAVA_HOME`, then the
  usual install locations). The import JDK is `java.jdk_home`, else the Gradle toolchain, the
  Maven `release` or `source` level, then `JAVA_HOME`. jdtls keeps its workspace in the data
  directory, never in the project.
- Terraform: the binary terraform-ls runs is `terraform.binary`, else `terraform` on the
  project's `PATH`, else `tofu`. With none, the server still gives completion and syntax and the
  status line says formatting and validation need one.

Tools bongos uses but does not install:

- A JDK 25 or newer for jdtls (and the JDK your project builds with).
- `terraform` or `tofu` for Terraform formatting and validation.
- Node.js 22 or later for the Node-based servers and Prettier; without one, bongos downloads
  Node.js from `nodejs.org`.
- `bun` for Bun projects, `uv` or `poetry` for those projects' environments (bongos finds the
  environments they made; it does not create them), and the project's own Biome.

## Language extensions

A language bongos does not ship can come from a language extension, built from a git repository
on your machine. There is no marketplace: bongos carries a short list of extensions, each pinned
to a commit, and you can install any other repository by its URL.

When you open a file of a language bongos does not know but the list does, the status bar says
"Swift support is available" with Install, Not now (hides the offer for that language in that window
until restart) and Don't offer again
(adds the language to `language_extensions.never_offer`). Opening the file only reads the list;
nothing is cloned or built until you choose Install.

| Command | What it does |
|---|---|
| `extensions: install language` | Pick a language from the list and install it at its pinned commit |
| `extensions: install from git` | Install a repository by URL, then a branch, tag or commit (empty for the default branch) |
| `extensions: update` | Move an extension to its new pin, or refetch the ref you installed; `latest` leaves the pin |
| `extensions: rebuild` | Build the same commit again, with no network for the extension itself |
| `extensions: remove` | Unload an extension and delete its checkout, link and record |
| `extensions: show build log` | Open the build log of an extension, of the running build, or of the last failed one |

The status line shows each install as it goes ("Swift extension: building (12s)"), a failure
with Show log and Dismiss, and "Swift installed" for a few seconds after one finishes. Installed
extensions are also on the Extensions page (`bongos: extensions`), with their source URL and short
commit and Update, Rebuild and Remove buttons.

Settings:

```json
{
  "language_extensions": {
    "enabled": true,
    "offer": true,
    "never_offer": []
  }
}
```

`enabled: false` turns the commands off (each then only says that language extensions are off),
and the startup repair, the offer line and the build status item too; extensions already installed
still load. `offer: false` turns the offer line off.

Trust: an extension runs code. Its build runs on your machine, and once loaded it can download and
start a language server. An install from the list at its pinned commit does not ask. Anything else,
a URL not on the list, another commit of a listed repository, or an update to a new commit, asks a
strict question naming the URL and the full commit, which only a typed `yes` or `no` answers. What
a loaded extension may do is `granted_extension_capabilities`; its default allows any process, any
download and any npm package:

```json
{
  "granted_extension_capabilities": [
    { "kind": "process:exec", "command": "*", "args": ["**"] },
    { "kind": "download_file", "host": "*", "path": ["**"] },
    { "kind": "npm:install", "package": "*" }
  ]
}
```

Tools: `git` is needed for every install. An extension with a Rust part (a `Cargo.toml`) needs
Rust with the `wasm32-wasip2` target (`rustup target add wasm32-wasip2`); without them the install
stops before the build and says what to run. bongos never runs `rustup` for an
install from git. An extension whose `zed_extension_api` is newer than this bongos supports is
refused before the build, naming both versions. Builds run one at a time, in the background; the
editor stays usable while one runs.

Hosts, each contacted only when you run an install, update or rebuild, never at start and never on
a timer:

| Host | When |
|---|---|
| The extension's repository host | Install and update (`git ls-remote` and `git fetch`); a rebuild uses the local checkout |
| The hosts of its grammar repositories (from its `extension.toml`) | Building an extension with grammars |
| `github.com` | The first build of an extension with grammars, to download the WASI SDK (kept for later builds) |
| Cargo's registry (`index.crates.io` and `static.crates.io` unless Cargo is configured otherwise) | Building an extension with a Rust part |

A loaded extension may then download its language server from wherever it names, within
`granted_extension_capabilities`. The test `crates/bongos_extensions/tests/idle.rs` checks the
"never on a timer" part: a day passes with a file of a listed language open and nothing is
contacted. The language extensions smoke run has no idle window of its own.

Disk: everything is under the data directory (`~/.local/share/bongos` on Linux), in
`extensions/git`: one checkout per extension (`git/<id>/<commit>`, with its build output), its
install record, the build logs in `git/logs` and the lock files in `git/locks`.
`extensions/installed/<id>` is a link to the checkout. The build output stays with the checkout,
so a restart loads the extension again with no build. A build log is kept until that extension's
next install, update, rebuild or remove replaces it; `extensions: remove` deletes the checkout,
the link and the record.

Before a release, a developer runs `script/bongos/check-language-list` by hand, with network: it
fetches every listed commit, runs the preflight, builds each extension and checks its extension
API version. No gate runs it, since it needs the network and a Rust toolchain.

## Notion sync

Pull a Notion page into a note, edit it as Markdown, and push your edits back. It is on by default
and does nothing until you run a `notion:` command or add a Notion link, and set a token:
`notion.enabled` set to `false` hides the commands and stops every request. The six commands are in
the command palette and have no key binding.

- **Docs home.** `project: set docs home` chooses where a project keeps its documents: `git` (the
  default) or `notion`, with an optional root page. In a git home every `notion:` command only says
  so; run it again in a project whose docs home is `notion`.
- **Pull.** `notion: pull` lists the Notion links and pulled notes of the focused task or project.
  A link becomes a Markdown note beside a hidden record of the page; the blocks bongos cannot
  write back (a database, say) are kept as placeholders and never touched. Pulling a note you edited
  asks `Merge the Notion changes into your edits of "<title>"?`; a merge that conflicts leaves `<<<<<<<` markers
  to resolve before you push. Nothing is written until the whole page has been read.
- **Push.** `notion: push` sends the blocks you changed (one update each, never the whole page).
  It refuses when the page changed in Notion since the pull: pull first. A note that only its owner
  may see asks `Send it to Notion?` first and sends nothing unless you answer yes.
- **New page.** `notion: new page` publishes a text note as a page under the docs home root or a
  page you pick, then keeps it in sync like a pulled one.
- **Token.** `notion: set token` asks for a Notion integration token in a masked box, checks it with
  one request and keeps it in the system credential store; `notion: clear token` removes it. The
  `NOTION_TOKEN` environment variable is the fallback when the store has none. The token is never
  written to a note, log, toast or clipboard. A page the integration cannot see says so and names
  the page.
- **Not there yet.** Databases are not synced, and there is no polling or webhook.

## Privacy

bongos's own code, and the telemetry and update checks of the language servers it runs, contact
no host beyond what a feature needs (the JetBrains license check for the IntelliJ server). A
project's own Gradle build is exempt: it may contact its hosts, such as services.gradle.org,
plugins.gradle.org, Maven repositories and Artifact Registry. An installed language extension's
own code may contact hosts when its language server starts, within the capabilities granted to
extensions.

Linear (`api.linear.app`) is contacted only when `linear.enabled` is on (the default) and a token
is set, for a linked task or a Linear command. The token is stored in the credential store and
never written to a log or a file.

Slack: `slack.com`, only after you connect and run a Slack command, step or chat request, with your token.

Notion: api.notion.com, only when you run a notion: command or add a Notion link, with your token.

The kill ring is saved in the app database so it survives a restart. Text marked secret on Linux
and the contents of masked fields (passwords) are never saved, nor is an entry over 1 MiB. Setting
`emacs.save_kill_ring` to `false` turns saving off and deletes the saved ring.
The secret hint is advisory: text from a password manager that sets no hint, from any macOS
manager, or typed by hand is saved like any other kill. `emacs.save_kill_ring: false` turns saving off.

Language extensions contact nothing on their own: no update check and no list download (the list
is compiled in). An install, update or rebuild you run contacts only the extension's repository
host and the hosts its build needs (see Language extensions for the table).

bongos never contacts bongos.rocks. The list of kotlin-lsp builds is compiled in.

kotlin-lsp builds are early access and expire about 29 days after build, so bongos pins one
build per release and releases roughly monthly. A new Kotlin build needs a new bongos release. If
the pinned build has expired, update bongos.

### Language server and debugger downloads

bongos downloads a language server or debug adapter when it first installs it and when it checks
for an update, never while you edit. It sends no telemetry to these hosts, and a server already on
your `PATH` is used without a download. Each one comes from:

- GitHub (`api.github.com` for the latest release, `github.com` for the download, which redirects
  to GitHub's release CDN, `objects.githubusercontent.com` or `release-assets.githubusercontent.com`,
  or for the ESLint source archive, `codeload.github.com`):
  rust-analyzer, ruff, ty, clangd, package-version-server, the ESLint server's source (pinned
  version), CodeLLDB, js-debug and delve-shim-dap (Delve's adapter shim).
- The npm registry that npm's own configuration names (`registry.npmjs.org` unless you set
  another): vtsls, typescript-language-server, basedpyright, pyright, the Tailwind servers, and
  the YAML, Bash, CSS and JSON servers, the ESLint server's dependencies, and Prettier. Every npm
  command runs with `npm_config_update_notifier=false` and `npm_config_audit=false`, so npm does
  not check for a newer npm or send an audit report.
- `nodejs.org`: Node.js itself, only when no suitable system Node.js (22 or later) is found.
- `pypi.org`: the latest debugpy version. The debugpy wheel is then fetched by your Python's pip,
  from the index pip's configuration names, as is pylsp.
- Go's module proxy, as Go's configuration names it (`proxy.golang.org` by default): gopls and
  Delve, built with your `go install`. The latest gopls version is read from `api.github.com`.

- `download.eclipse.org`: jdtls, the Java server (pinned build, checked against its SHA-256).
- `releases.hashicorp.com`: terraform-ls, the Terraform server (pinned build, checked against its
  SHA-256).

The YAML server is started with `redhat.telemetry.enabled` set to `false`. terraform-ls, and every
`terraform` it runs, get `CHECKPOINT_DISABLE=1`, which turns off HashiCorp's version check; no
setting turns it back on. jdtls and terraform-ls are installed once and then start from the cache
with no request, also offline.

A running server may still fetch what your files ask for: the YAML server reads its schema
catalog from `www.schemastore.org` (turn it off with `yaml.schemaStore.enable: false` in the
server's settings), the JSON and YAML servers fetch the schemas a file names, and the TypeScript
servers may fetch type packages from the npm registry. terraform-ls itself
always asks `registry.terraform.io` about every Terraform module with a registry source; no setting
turns that off. When you complete a `source` or `version` in a Terraform `module` block,
terraform-ls asks its module search service (Algolia) for suggestions. When jdtls imports a Maven
or Gradle project it downloads what the build asks for, from Maven Central and the project's other
repositories, and Buildship from the Gradle distribution host.

### Kotlin server manifest file

To run a Kotlin server build other than the one pinned in your bongos release (a newer kotlin-lsp
build, say), put a file named `kotlin-server-manifest.toml` in the config directory, next to
`settings.json` (`~/.config/bongos/` on Linux). It is optional; bongos reads it at start.

The schema is that of `crates/bongos_server_install/servers.toml`. There is one table per server,
`kotlin-lsp` or `intellij`:

- `version`: the build's version.
- `built` (optional) and `expires`: dates, `YYYY-MM-DD`; `expires` is the last day a kotlin-lsp
  build runs.
- `args`: the start arguments (a list of strings).
- `[<server>.env]`: environment variables for the server.
- `[<server>.platform.<key>]`, one per platform (`linux-x64`, `linux-arm64`, `macos-arm64`,
  `macos-x64`): `url`, `sha256`, `archive` (`tar.gz` or `zip`), `strip_components`, `launcher`
  (the executable inside the archive) and, optionally, `runtime` (a bundled Java, relative to the
  archive root).

`sha256` is required for every platform, and the download is checked against it before it is
extracted. An example with two servers:

```toml
[kotlin-lsp]
version = "263.9999.0"
expires = "2026-12-20"

[kotlin-lsp.platform.linux-x64]
url = "https://download.jetbrains.com/language-server/kotlin-server/263.9999.0/kotlin-server-263.9999.0.tar.gz"
sha256 = "<64 hex digits>"
archive = "tar.gz"
strip_components = 1
launcher = "bin/intellij-server"
runtime = "jbr/bin/java"

[intellij]
version = "2026.1"

[intellij.platform.linux-x64]
url = "https://example.com/intellij-server-2026.1.tar.gz"
sha256 = "<64 hex digits>"
archive = "tar.gz"
strip_components = 1
launcher = "bin/intellij-server"
```

Get a `sha256` by downloading the archive yourself and running `sha256sum kotlin-server.tar.gz`
(`shasum -a 256` on macOS).

Rules:

- A server table in the file replaces the built-in one whole; omitted `args` and `[<server>.env]`
  keep the built-in values. A server you leave out keeps its built-in table.
- A `url` must be `https` (a debug build also accepts loopback `http`), carry no user name or
  password, and never name `bongos.rocks` or a subdomain of it.
- In a debug build, `BONGOS_KOTLIN_SERVERS` still wins over this file.
- A malformed or unreadable file is ignored and the built-in table is used. You see one toast, one
  line in the Kotlin status menu ("Server manifest ignored: <path>: <error>") and one line in
  `kotlin.log`.

bongos never contacts bongos.rocks, and it reads nothing from the network to find this file.

## JetBrains servers and their terms

bongos ships neither Kotlin language server, so the GPL work does not include them. Both come from
JetBrains and stay under JetBrains' terms.

- kotlin-lsp (partly closed source) is downloaded on first need from `download.jetbrains.com`,
  under JetBrains' terms. The pinned build and its SHA-256 are in
  `crates/bongos_server_install/servers.toml`, and the download is checked against that digest.
- The IntelliJ language server is proprietary and is never downloaded unless the setting
  `kotlin.intellij.download` is `true` (default `false`). It is under the JetBrains EULA, which you
  must accept before it runs; until you do, bongos uses kotlin-lsp. With the setting off, you can
  point `lsp.kotlin.binary.path` at a server you installed yourself.
- `kotlin.log` in the logs directory records each install and every fallback from IntelliJ to
  kotlin-lsp.

## What bongos removed from Zed

- **Themes.** Only three themes ship: The Inner Light, True Dark and Worker Bee Dark. A settings file
  that names another theme (such as "One Dark") still loads; bongos falls back to the default.
- **Icon theme.** There is one icon theme, named bongos, and no `icon_theme` setting. An old
  `icon_theme` key is ignored.
- **Tab switcher.** The Zed tab switcher is replaced by the buffer list (`C-x C-b`) and the `C-x b`
  switcher, which list every buffer, not only the tabs of one pane.
- **Zed import.** The Import Zed Settings command and menu entry are gone.
- **SSH remoting.** The remote connection and remote server crates are deleted, along with WSL and dev
  container connections and the `ssh_connections`, `wsl_connections`, `dev_container_connections` and
  `read_ssh_config` settings. Recent projects list local projects only.
- **REPL.** The Jupyter REPL, its commands and the `jupyter` and `repl` settings are gone.
- **Other removed settings.** `calls`, the title bar sign-in keys (`show_onboarding_banner`,
  `show_user_picture`, `show_user_menu`, `show_sign_in`), `telemetry`, `auto_update`, `server_url`,
  `collaboration_panel` and the audio input device. Old files that still hold these keys load without an
  error; the keys do nothing.
- **Selection controls button.** The toolbar's Selection Controls button and its
  `toolbar.selections_menu` setting are gone. Every selection command stays on its key and in the command
  palette (for example `editor: add selection below`). An old `toolbar.selections_menu` key loads without an
  error; it does nothing.
- **Project search button setting.** The project search button in the status bar is now
  `status_bar.project_search_button` (true by default; "Show project search button" in the settings
  editor). The old `search.button` key is still honored: it applies when `status_bar.project_search_button`
  is not set in the same file, and the new key wins when both are set. The project search key and
  command work whether the button is shown or not.
- **Links.** Buttons, banners and messages that pointed at Zed documentation, the extension marketplace
  or other Zed pages are removed.

### The string check

`script/bongos/check-strings` keeps the word "zed" out of what a user can see. The scanner,
`script/bongos/check_strings.py`, counts one hit per line for the case-insensitive word `zed` when it is not
next to a letter, digit or underscore (`zed_actions` and `ZED_TERM` do not count). It reads:

- Rust string literals under `crates/` (normal, byte and raw, across lines; comments are skipped, and
  test files and `tests`, `test_data`, `fixtures` and `benches` directories are left out). Doc comments also
  count in `settings_content`, `zed_actions` and `workspace`, because they become schema and
  action descriptions;
- every line of the JSON in `assets/settings` and `assets/keymaps`;
- shipped markdown: `assets/**/*.md`, `crates/*/builtin/**/*.md` and any `.md` named in an `include_str!`.

`script/bongos/strings-allow.txt` lists the files that may still hit. A line reads
`<path> <max> <kind>: <reason>`, where the kind is one of:

- `permanent`: a stored id, wire name, ABI, provenance or test fixture that cannot change;
- `service`: a value a service stops working without, such as a download URL or a header it validates;
- `queued-fix`: a hit that a queued fix already owns.

To allow a new hit, add a line for its file with the exact count and a one-sentence reason, for example
`crates/example/src/lib.rs 2 permanent: the stored id "zed-test" in saved data`. A file over its max, a file
with hits that is not listed, and a line with a missing kind or reason all fail the check. A lower count
or a listed file with no hits is only reported: lower the max, or delete the line. `check-strings --list`
prints every count found, and `check-strings --self-test` runs the scanner on the fixtures.

### The shared core helpers check

`script/bongos/core-helpers-check` keeps new copies of the `bongos_core` helpers out of the other crates. It
counts, in `crates/` outside `bongos_core` and Zed's `fs` crate, the atomic file writers, inline
`fs::rename(` calls, clock traits, fake clocks, age and duration formatters, process probes and stop or cancel
handles, and compares each count with its ceiling in `script/bongos/core-helpers-ceilings` (a line reads
`<kind> <max>: <reason>`). A count above its ceiling fails with "use bongos_core (see CLAUDE.md, Shared core
helpers)". A lower count passes and prints the number to record: lower the ceiling in the same change.
`script/bongos/fixtures/core_helpers_check_test.py` is its self-test; `script/bongos/check` runs both.

### Shared files

A few files that every feature once edited by hand each have one source:

- `assets/settings/default.json` is assembled by `script/bongos/assemble-settings` from the sections in `assets/sources/settings/<key>.json`; a section with no source file is still edited in `default.json`.
- `assets/keymaps/macos/emacs.json` is generated by `script/bongos/emacs-macos-keymap` from `assets/keymaps/linux/emacs.json` and the edits in `assets/sources/keymaps/emacs-macos-overrides.json`.
- `script/bongos/shared-files-check` fails on a hand-written copy of the palette gate (use `command_palette_hooks::FeatureGate`), on a `settings_content()` literal in the settings importer that does not end with `..Default::default()`, on an explicit `crates/<name>` workspace member the `crates/*` glob already covers, and on a tracked folder under `crates/` with no `Cargo.toml`.

To regenerate, edit the source and run `script/bongos/assemble-settings` or `script/bongos/emacs-macos-keymap`; each writes only when the output changes. With `--check` each writes nothing and exits 1 with a diff when the output is stale, which is what `script/bongos/check` runs. A leftover folder under `crates/` with no `Cargo.toml` stops cargo; delete it.

## Layout

| Path | What |
|---|---|
| `crates/bongos_core/` | Helpers the bongos crates share: atomic file writes, ids, paths, cancel token, clocks and time formatters, process identity, lock files and JSON lines. |
| `crates/bongos_engine_protocol/` | The engine host's protocol: the hello and request wire messages, command output, exit classes, and the typed client that speaks them (the `github` verb types are in `crates/bongos_hosted_model/`). |
| `script/bongos/` | Build, test and smoke scripts, and the workspace environment. |
| `assets/sources/` | The sources of generated files: `settings/` (sections of `default.json`) and `keymaps/` (the macOS Emacs keymap's edits). |
| `docs/` | Generated reference pages, such as the keybindings of each profile. |

Guards: `script/bongos/check` fails on a new copy of a shared helper (`core-helpers-check`) and on a hand-built engine message, a read of a request's verb outside the protocol crate, or a new exit-code literal (`engine-protocol-check`).

## References

- Origin (Zed tag and commit this fork is based on): see [ORIGIN.md](ORIGIN.md)
- Kyle's Emacs config: https://github.com/kylewaldner02/emacs.d (mirror of
  https://github.com/kylewaldner/emacs.d)
- Kyle's emacsJ fork: https://github.com/kylewaldner02/emacsj (mirror of
  https://github.com/kylewaldner/emacsj; upstream https://github.com/strindberg/emacsj)
- Kotlin LSP: https://github.com/Kotlin/kotlin-lsp
