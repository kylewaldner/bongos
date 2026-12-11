# Scenario for feature 61-canonical-status-bar. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only: the fake Kotlin server and the
# extension fixture list are read by debug builds.
#
# Setup: the Kotlin fixture project, `"base_keymap": "Emacs"`, theme "True Dark" (mode dark) and
# The Inner Light (mode light), the fake Kotlin servers installed as in scenario 02, the fixture
# extension repositories and the fetch gate of scenario 45 (a fake cargo, rustc and rustup first on
# PATH), and a project with a group and a focused task (the pattern of scenario 03).
# Whole 1280x800 frames, no crop. The status bar is the bottom 30 rows.
#   1. Launch 1 (kotlin.server kotlin-lsp): the design's calm view (design-status-calm-dark).
#   2. The design's hint view: C-x pending, shown after the hint delay (design-status-hint-dark), C-g.
#   3. Mode light: the design's calm view (design-status-calm-light).
#   4. The design's busy view: an extension install held at the fetch gate (design-status-busy-dark),
#      then the gate is released and the install finishes.
#   5. Launch 2 (kotlin.server intellij, the EULA not accepted): the design's trouble view in dark
#      (design-status-trouble-dark) and then in light (design-status-trouble-light).
#   Before the calm view, 14 inbox items are delivered as files while the app runs (the inbox pill)
#   and a proposal file without an attestation is dropped in the focused task's proposals/ (it
#   waits for the owner: the needs-you pill); both stay in every later frame.
# Checked: every frame shows a UI; the most frequent colors of the dark and light frames differ; the
# trouble frames hold the warning color of their theme (#f2c55c dark, #a46704 light) in the bottom
# 30 rows, and more of it than the calm frames of the same theme.
# Not driven: the MCP items (no MCP server is running in this harness), so `MCP down` is absent from
# the frames.
# The scenario leaves the app quit, restores settings and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 61-canonical-status-bar skipped under BONGOS_STOCK=1: the stock run has no canonical status bar"
  return 0
fi

for tool in git jq sha256sum tar convert; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done
if [ ! -x "$BONGOS_FAKE_KOTLIN_SERVER" ]; then
  echo "bongos: no fake Kotlin server at $BONGOS_FAKE_KOTLIN_SERVER; run script/bongos/build" >&2
  exit 1
fi

fail() {
  echo "bongos: $*" >&2
  exit 1
}

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
GLOBAL_SETTINGS_FILE="$CONFIG_DIR/global_settings.json"
LOGS_DIR="$HOME/${BONGOS_LOG_PATH%/*}"
KOTLIN_LOG="$LOGS_DIR/kotlin.log"
DATA_DIR="$HOME/${BONGOS_LOG_PATH%/logs/*}"
INSTALL_ROOT="$DATA_DIR/languages/kotlin"
GIT_EXT="$DATA_DIR/extensions/git"
KOTLIN_FIXTURES="$RUN/kotlin-servers"
FAKE_VERSION=0.0.1
EXT_FIXTURES="$BONGOS_ROOT/script/bongos/fixtures/language-extensions"
REPOS="$RUN/ext-repos"
FAKE_RUST_BIN="$RUN/fake-rust-bin"
FAKE_SYSROOT="$RUN/fake-sysroot"
HOLD_HOOK="$RUN/hold-pack-objects"
HOLD_GATE="$RUN/hold.gate"
HOLD_ENTERED="$RUN/hold.entered"
PROJ="$RUN/statusbar"
INBOX="$HOME/.bongos/inbox"
SAVED_PATH=$PATH
WARN_DARK="#f2c55c"
WARN_LIGHT="#a46704"
BAR_ROWS=30

mkdir -p "$RUN/config-backup"
cp "$GLOBAL_SETTINGS_FILE" "$RUN/config-backup/global_settings-61.json"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-61.json"

scenario_exit() {
  local rc=$?
  set +e
  rm -f "$HOLD_GATE" "$HOME/.gitconfig"
  export PATH=$SAVED_PATH
  unset BONGOS_EXTENSION_LIST BONGOS_KOTLIN_SERVERS
  cp "$RUN/config-backup/global_settings-61.json" "$GLOBAL_SETTINGS_FILE"
  cp "$RUN/config-backup/settings-61.json" "$SETTINGS_FILE"
  (exit "$rc")
  cleanup
}
trap scenario_exit EXIT

# --- Settings ---------------------------------------------------------------------------------

# write_settings <mode> <kotlin server>. Written in place: a rename would end the app's watch on it.
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "theme": {"mode": "$1", "light": "The Inner Light", "dark": "True Dark"},
  "kotlin": { "server": "$2" },
  "project_repository": { "enabled": false }
}
JSON
}

# --- Input ------------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

palette() {
  act keys ctrl+shift+p
  choose "$1"
}

focus_editor() {
  xdo mousemove 700 500 click 1
  wait_for_settled
}

launch_ready() {
  launch "$PROJ" "$PROJ/Main.kt"
  wait_for_window
  wait_for_title 'Main\.kt'
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

kotlin_log_has() { file_has "$KOTLIN_LOG" "$1"; }
wait_for_kotlin_log() { poll 60 "kotlin.log to match $1" kotlin_log_has "$1"; }

# --- Fixtures ---------------------------------------------------------------------------------

# Installs a fixture server the way the installer leaves it (scenario 02).
preinstall() {
  local name=$1 dir="$INSTALL_ROOT/$1/$FAKE_VERSION"
  mkdir -p "$dir"
  tar -C "$dir" -xzf "$KOTLIN_FIXTURES/$name.tar.gz"
  printf '{"version":"%s","sha256":"%s"}\n' "$FAKE_VERSION" \
    "$(sha256sum "$KOTLIN_FIXTURES/$name.tar.gz" | cut -d' ' -f1)" >"$dir/.bongos-installed"
}

# make_repo <name>: the extension fixture as a one-commit repository; prints its commit.
make_repo() {
  local dir="$REPOS/$1"
  cp -r "$EXT_FIXTURES/$1" "$dir"
  if [ -f "$dir/Cargo.toml.fixture" ]; then mv "$dir/Cargo.toml.fixture" "$dir/Cargo.toml"; fi
  git -C "$dir" init -q -b main
  git -C "$dir" add -A
  git -C "$dir" -c user.name="bongos smoke" -c user.email=smoke@localhost commit -q -m "$1 fixture"
  git -C "$dir" rev-parse HEAD
}

# --- Colors -----------------------------------------------------------------------------------

capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
}

top_color() {
  convert "$RUN/$1.png" -format %c histogram:info: |
    awk '{ n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) print n, tolower(substr($0, RSTART, 7)) }' |
    sort -rn | awk 'NR == 1 { print $2 }'
}

# bar_count <frame> <#rrggbb>: the pixels of that color in the bottom rows of the frame.
bar_count() {
  convert "$RUN/$1.png" -gravity South -crop "x${BAR_ROWS}+0+0" +repage -format %c histogram:info: |
    awk -v want="$2" '
      { n = $1; sub(/:/, "", n); if (match($0, /#[0-9A-Fa-f]+/)) {
          c = tolower(substr($0, RSTART, 7)); if (c == want) total += n } }
      END { print total + 0 }'
}

bar_hash() {
  DISPLAY="$BONGOS_DISPLAY" import -window root -gravity South -crop "x${BAR_ROWS}+0+0" +repage rgb:- | md5sum
}

bar_changed() { [ "$(bar_hash)" != "$LAST_BAR" ]; }

# bar_changed_and_stable: the bar differs from LAST_BAR and is the same twice in a row.
bar_changed_and_stable() {
  local first
  first=$(bar_hash)
  [ "$first" != "$LAST_BAR" ] && [ "$first" = "$(bar_hash)" ]
}

# bar_colors: how many distinct colors the live bottom rows hold.
bar_colors() {
  DISPLAY="$BONGOS_DISPLAY" import -window root -gravity South -crop "x${BAR_ROWS}+0+0" +repage -format %k info:
}

# bar_has_calm_colors: the live bar holds at least as many colors as the calm dark frame did (the
# pills of the inbox and the proposal are drawn).
bar_has_calm_colors() { [ "$(bar_colors)" -ge "$CALM_COLORS" ]; }

# The close buttons of the toasts at the bottom right: a two-line toast and a one-line one.
dismiss_toasts() {
  xdo mousemove 1251 719 click 1
  xdo mousemove 1251 739 click 1
  wait_for_settled
}

# --- Inbox ------------------------------------------------------------------------------------

# post_inbox <n>: one inbox item, written under tmp/ and moved into new/ while the app runs.
post_inbox() {
  local name staged
  name=$(printf '20261126T0200%02dZ-bongos-status-%04d.md' "$1" "$1")
  staged="$INBOX/tmp/$name"
  {
    printf '%s\n' '---' 'inbox-version: 1' 'kind: run-finished'
    printf 'created: %s\n' "$(date -u -d "$1 minutes ago" +%Y-%m-%dT%H:%M:%SZ)"
    printf '%s\n' 'source: bongos/nightly' "summary: Run $1 finished" 'actions: [open]' '---'
    printf 'Run %s finished.\n' "$1"
  } >"$staged"
  mv "$staged" "$INBOX/new/$name"
}

# ---------------------------------------------------------------------------------------------
step "Status bar setup: Kotlin fixtures, extension fixtures, fetch gate, project"
jq 'del(.lsp)' "$RUN/config-backup/global_settings-61.json" >"$GLOBAL_SETTINGS_FILE"
"$BONGOS_ROOT/script/bongos/fixtures/kotlin-servers/make-archives" "$KOTLIN_FIXTURES" "$BONGOS_FAKE_KOTLIN_SERVER" 9 >/dev/null
export BONGOS_KOTLIN_SERVERS="$KOTLIN_FIXTURES/servers.toml"
preinstall kotlin-lsp
preinstall intellij
rm -f "$KOTLIN_LOG" "$HOME/.local/state/bongos/kotlin-eula.json"

mkdir -p "$REPOS" "$FAKE_RUST_BIN" "$FAKE_SYSROOT/lib/rustlib/wasm32-wasip2"
QUOKKA_COMMIT=$(make_repo quokka)
NUMBAT_COMMIT=$(make_repo numbat)
sed -e "s|@QUOKKA_URL@|file://$REPOS/quokka|" -e "s|@QUOKKA_COMMIT@|$QUOKKA_COMMIT|" \
  -e "s|@NUMBAT_URL@|file://$REPOS/numbat|" -e "s|@NUMBAT_COMMIT@|$NUMBAT_COMMIT|" \
  "$EXT_FIXTURES/languages.toml" >"$RUN/extension-list-61.toml"
! grep -q '@' "$RUN/extension-list-61.toml" || fail "a placeholder is left in the fixture list: $(cat "$RUN/extension-list-61.toml")"
export BONGOS_EXTENSION_LIST="$RUN/extension-list-61.toml"
for tool in cargo rustup; do
  printf '#!/bin/sh\necho "%s 0.0.0 (bongos smoke)"\n' "$tool" >"$FAKE_RUST_BIN/$tool"
done
printf '#!/bin/sh\nif [ "$*" = "--print sysroot" ]; then echo %s; else echo "rustc 0.0.0 (bongos smoke)"; fi\n' \
  "$FAKE_SYSROOT" >"$FAKE_RUST_BIN/rustc"
chmod +x "$FAKE_RUST_BIN"/*
# A fetch of a file:// repository stalls in git's pack-objects hook while the gate file exists.
printf '#!/bin/sh\nif [ -e %s ]; then\n  : >%s\n  while [ -e %s ]; do sleep 0.1; done\nfi\nexec "$@"\n' \
  "$HOLD_GATE" "$HOLD_ENTERED" "$HOLD_GATE" >"$HOLD_HOOK"
chmod +x "$HOLD_HOOK"
printf '[uploadpack]\n\tpackObjectsHook = %s\n' "$HOLD_HOOK" >"$HOME/.gitconfig"
export PATH="$FAKE_RUST_BIN:$SAVED_PATH"

cp -r "$BONGOS_ROOT/script/bongos/fixtures/hello" "$PROJ"

# ---------------------------------------------------------------------------------------------
step "Status bar setup launch: a project, a group and a task, focused"
# A focused task opens its folder in the window, so the project is made in a launch of its own and
# the task focus is restored by the next one.
write_settings dark kotlin-lsp
launch_ready
focus_editor
wkeys p n
choose "Invoice refactor"
poll 30 "the project" test -n "$(ls -d "$HOME"/.bongos/projects/*/project.toml 2>/dev/null | head -n1)"
wkeys shift+n
choose "invoice refactor"
choose "Totals rounding"
wkeys shift+n
choose "totals rounding"
choose "Round line amounts"
poll 30 "the task" test -n "$(ls "$HOME"/.bongos/projects/*/tasks/*/tasks/round-line-amounts/task.toml 2>/dev/null | head -n1)"
wkeys f
choose "round line"
wait_for_settled
quit_app

# ---------------------------------------------------------------------------------------------
step "Status bar calm: the task, the language server ready"
rm -f "$KOTLIN_LOG"
launch_ready
wait_for_kotlin_log 'state .* kotlin-lsp ready'
# The Work panel on the left, the right dock closed, as in the design.
focus_editor
act keys ctrl+c w w
act keys ctrl+alt+b
focus_editor
wait_for_settled
# 14 inbox items delivered as files while the app runs, then a proposal that waits for the owner
# in the focused task (the needs-you pill); the bar changes for each.
poll 30 "the inbox directories" test -d "$INBOX/new" -a -d "$INBOX/tmp"
LAST_BAR=$(bar_hash)
for n in 1 2 3 4 5 6 7 8 9 10 11 12 13 14; do post_inbox "$n"; done
poll 30 "the status bar to change with the inbox items" bar_changed
wait_for_settled
TASK_DIR=$(dirname "$(ls "$HOME"/.bongos/projects/*/tasks/*/tasks/round-line-amounts/task.toml | head -n1)")
TASK_ID=$(sed -n 's/^id = "\(.*\)"$/\1/p' "$TASK_DIR/task.toml" | head -n1)
[ -n "$TASK_ID" ] || fail "no task id in $TASK_DIR/task.toml"
mkdir -p "$TASK_DIR/proposals"
LAST_BAR=$(bar_hash)
printf 'proposal 1\nfor %s\nby kyle\nwhy status bar smoke\n\ntask round-line-amounts: Round line amounts | id %s\n  task helper: Rounding helper\n    result a helper in code\n' \
  "$TASK_ID" "$TASK_ID" >"$TASK_DIR/proposals/1.proposal.txt"
poll 30 "the status bar to change with the pending proposal" bar_changed
wait_for_settled
dismiss_toasts
capture design-status-calm-dark
CALM_COLORS=$(convert "$RUN/design-status-calm-dark.png" -gravity South -crop "x${BAR_ROWS}+0+0" +repage -format %k info:)

# ---------------------------------------------------------------------------------------------
step "Status bar hint: C-x pending"
# The hint shows after the key hint delay: wait for the bottom rows to change and stay changed
# (two equal hashes in a row), so a late repaint of another item does not satisfy the wait.
LAST_BAR=$(bar_hash)
act keys ctrl+x
poll 30 "the key hint in the status bar" bar_changed_and_stable
wait_for_settled
capture design-status-hint-dark
act keys ctrl+g
dismiss_toasts

# ---------------------------------------------------------------------------------------------
step "Status bar calm in light"
act write_settings light kotlin-lsp
capture design-status-calm-light

# ---------------------------------------------------------------------------------------------
step "Status bar busy: an extension install held at its fetch"
# Last in this launch: a finished install leaves its line in the bar.
act write_settings dark kotlin-lsp
: >"$HOLD_GATE"
palette 'extensions: install language'
act type_text Quokka
keys Return
poll 60 "the Quokka fetch to reach the gate" test -e "$HOLD_ENTERED"
wait_for_settled
capture design-status-busy-dark
rm -f "$HOLD_GATE"
poll 120 "the quokka record" test -f "$GIT_EXT/quokka/record.json"
wait_for_settled

# ---------------------------------------------------------------------------------------------
step "Status bar trouble: IntelliJ not licensed, fallback to kotlin-lsp, dark then light"
quit_app
rm -f "$KOTLIN_LOG"
write_settings dark intellij
launch_ready
wait_for_kotlin_log 'fallback .* intellij -> kotlin-lsp: IntelliJ EULA not accepted'
wait_for_kotlin_log 'state .* kotlin-lsp ready'
focus_editor
dismiss_toasts
poll 30 "the needs-you pill in the status bar" bar_has_calm_colors
capture design-status-trouble-dark
act write_settings light intellij
capture design-status-trouble-light
quit_app

# ---------------------------------------------------------------------------------------------
step "Status bar checks: frames, colors, warning text"
dark=$(top_color design-status-calm-dark)
light=$(top_color design-status-calm-light)
[ "$dark" != "$light" ] || fail "the dark and light calm frames share the most frequent color $dark"
tdark=$(top_color design-status-trouble-dark)
tlight=$(top_color design-status-trouble-light)
[ "$tdark" != "$tlight" ] || fail "the dark and light trouble frames share the most frequent color $tdark"
calm_dark=$(bar_count design-status-calm-dark "$WARN_DARK")
trouble_dark=$(bar_count design-status-trouble-dark "$WARN_DARK")
calm_light=$(bar_count design-status-calm-light "$WARN_LIGHT")
trouble_light=$(bar_count design-status-trouble-light "$WARN_LIGHT")
say "smoke: warning pixels in the bottom $BAR_ROWS rows: dark calm $calm_dark, trouble $trouble_dark; light calm $calm_light, trouble $trouble_light"
[ "$trouble_dark" -gt 0 ] && [ "$trouble_dark" -gt "$calm_dark" ] ||
  fail "dark trouble: $trouble_dark pixels of $WARN_DARK in the bottom rows (calm $calm_dark)"
[ "$trouble_light" -gt 0 ] && [ "$trouble_light" -gt "$calm_light" ] ||
  fail "light trouble: $trouble_light pixels of $WARN_LIGHT in the bottom rows (calm $calm_light)"
say "smoke: canonical status bar: most frequent color dark $dark, light $light"

trap - EXIT
scenario_exit_clean() {
  rm -f "$HOLD_GATE" "$HOME/.gitconfig"
  export PATH=$SAVED_PATH
  unset BONGOS_EXTENSION_LIST BONGOS_KOTLIN_SERVERS
  cp "$RUN/config-backup/global_settings-61.json" "$GLOBAL_SETTINGS_FILE"
  cp "$RUN/config-backup/settings-61.json" "$SETTINGS_FILE"
}
scenario_exit_clean
trap cleanup EXIT
