# Scenario for feature 86-headless-release-build. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh. Debug builds only. Modelled on scenarios 53 and 85.
#
# The stages run in this order and the run stops at the first that fails:
#   a. The debug `cli`, `bongos` and `bongos-headless` are staged as an APP_DIR (bin/bongos,
#      bin/bongos-headless, libexec/bongos-editor); both `--version` first lines read
#      `<program> X.Y.Z-dev (dev build)`.
#   b. script/bongos/headless-verify <APP_DIR> exits 0; with the headless binary removed it exits 1 and names it.
#   c. With DISPLAY, WAYLAND_DISPLAY and XDG_RUNTIME_DIR unset, a project handed over to GitHub authority by
#      keys (as in scenario 85) runs `bongos-headless lanes start --project <fresh clone>` in a second
#      home: nothing is registered there and its lane claims a task.
#   d. A project state.db stamped `PRAGMA user_version = 2` is refused with one line naming both schema
#      numbers, exit 1 at once, and no -wal file next to the file.
#   e. install-headless, run from staged archives and a SHA256SUMS, verifies the checksum and installs; a
#      wrong checksum installs nothing.
# Every stage passes; nothing is known missing. The debug binaries link the display libraries, so there is no
# library check here. The scenario leaves the app quit, restores settings.json and never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 86-headless-release-build skipped under BONGOS_STOCK=1: the stock run has no headless binary"
  return 0
fi

for tool in git python3 find tar sha256sum; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

HOME_ONE=$HOME
HOME_TWO=/tmp/h2
mkdir -p "$RUN/home2-86"
ln -sfn "$RUN/home2-86" "$HOME_TWO"

CONFIG_DIR="$HOME_ONE/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
LOGS_DIR="$HOME_ONE/${BONGOS_LOG_PATH%/*}"
DATA_DIR="${LOGS_DIR%/logs}"
PROJ="$DATA_DIR/projects/headless-demo"
SEED="$RUN/seed-86"
BARE="$RUN/remote-86/headless-demo.git"
CHECKOUT="$RUN/checkout-86"
CODE="$RUN/code-86/demo"
NOTE="$HOME_ONE/note.txt"
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
BIN_DIR=$(dirname "$BONGOS_BIN")
APP_DIR="$RUN/app-86"
SCRIPTS="$BONGOS_ROOT/script/bongos"

# --- Input -----------------------------------------------------------------------------------

wkeys() { act keys ctrl+c w "$@"; }

choose() {
  act type_text "$1"
  act keys Return
}

focus_center() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH * 3 / 4)) $((HEIGHT / 3)) click 1
  wait_for_settled
}

click_confirm() {
  local WINDOW X Y WIDTH HEIGHT SCREEN
  eval "$(xdo getwindowgeometry --shell "$WIN")"
  xdo mousemove --window "$WIN" $((WIDTH / 2)) 106 click 1
  wait_for_settled
}

launch_drawn() {
  launch "$@"
  wait_for_window
  poll 60 "a rendered frame" ui_rendered
  wait_for_settled
}

# ---------------------------------------------------------------------------------------------
step "a: the debug binaries staged as an APP_DIR report their versions"
for binary in cli bongos bongos-headless; do
  [ -x "$BIN_DIR/$binary" ] || fail "no $BIN_DIR/$binary: the build made no $binary"
done
rm -rf "$APP_DIR"
mkdir -p "$APP_DIR/bin" "$APP_DIR/libexec"
cp "$BIN_DIR/cli" "$APP_DIR/bin/bongos"
cp "$BIN_DIR/bongos-headless" "$APP_DIR/bin/bongos-headless"
cp "$BIN_DIR/bongos" "$APP_DIR/libexec/bongos-editor"
for program in bongos bongos-headless; do
  all=$(env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR "$APP_DIR/bin/$program" --version </dev/null) || fail "$program --version failed"
  first=${all%%$'\n'*}
  [[ "$first" =~ ^$program\ [0-9]+\.[0-9]+\.[0-9]+-dev\ \(dev\ build\)$ ]] || fail "$program --version first line is \"$first\", not \"$program X.Y.Z-dev (dev build)\""
  say "smoke: $first"
done

# ---------------------------------------------------------------------------------------------
step "b: headless-verify passes on the staged APP_DIR and names a missing binary"
# An engine host's socket path must fit in SUN_LEN (108 bytes), which the run's long paths do not, so the
# check's scratch directories go under a short unique directory under /dev/shm, else the sandbox's /tmp.
# headless-verify never uses a base under /tmp (the engine's sandbox hides it), so prefer /dev/shm.
if [ -d /dev/shm ] && [ -w /dev/shm ]; then
  SHORT=$(mktemp -d -p /dev/shm v86.XXXXXX)
else
  SHORT=/tmp/v86
  rm -rf "$SHORT"
fi
mkdir -p "$SHORT/no-bwrap"
# The smoke sandbox is itself a bubblewrap sandbox, so a program node's own sandbox cannot see the run's files
# (as in scenario 85): a `bwrap` that always fails makes the engine run the node under the audit hook alone.
printf '#!/bin/sh\necho "bwrap is not available in this scenario" >&2\nexit 1\n' >"$SHORT/no-bwrap/bwrap"
chmod +x "$SHORT/no-bwrap/bwrap"
export PATH="$SHORT/no-bwrap:$PATH"
TMPDIR=$SHORT "$SCRIPTS/headless-verify" "$APP_DIR" || fail "headless-verify failed on $APP_DIR"
say "smoke: headless-verify exit 0: both binaries did the same work"
mv "$APP_DIR/bin/bongos-headless" "$RUN/bongos-headless.away"
VERIFY_CODE=0
TMPDIR=$SHORT "$SCRIPTS/headless-verify" "$APP_DIR" >"$RUN/verify-86.out" 2>&1 || VERIFY_CODE=$?
mv "$RUN/bongos-headless.away" "$APP_DIR/bin/bongos-headless"
[ "$VERIFY_CODE" = 1 ] || fail "headless-verify without the headless binary exited $VERIFY_CODE, not 1"
grep -q "bongos-headless" "$RUN/verify-86.out" || fail "headless-verify did not name the missing binary: $(cat "$RUN/verify-86.out")"
say "smoke: headless-verify without the binary exits 1: $(head -n1 "$RUN/verify-86.out")"

# ---------------------------------------------------------------------------------------------
step "c: a project handed over to github by keys runs under bongos-headless in a second home"
new_id() { cat /proc/sys/kernel/random/uuid; }
iso_now() { date -u +%Y-%m-%dT%H:%M:%SZ; }
main_names() { git -C "$BARE" show main:definitions/project.toml 2>/dev/null | grep -qE "$1"; }
has_state() { [ -n "$(git -C "$BARE" for-each-ref --format='%(refname)' 'refs/bongos/state/' 2>/dev/null)" ]; }
task_owner() {
  local text
  text=$(git -C "$BARE" show "refs/bongos/state/v1/task/$1:record.toml" 2>/dev/null) || return 0
  python3 -I -c '
import sys, tomllib
body = tomllib.loads(sys.stdin.read()).get("body", "")
record = tomllib.loads(body) if isinstance(body, str) else body
print(record.get("engine", "") if record.get("lane") else "")
' <<<"$text"
}

mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-86.json"
for home in "$HOME_ONE" "$HOME_TWO"; do
  printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$home/.gitconfig"
done
git init -q -b main "$CODE"
printf '# demo\n' >"$CODE/README.md"
git -C "$CODE" add README.md
git -C "$CODE" "${GIT_ID[@]}" commit -qm "first commit"

rm -rf "$SEED"
mkdir -p "$SEED/definitions/lanes" "$SEED/definitions/workflows/fake-job" "$SEED/definitions/tasks/write-note"
git init -q -b main "$SEED"
printf '* text=auto\n' >"$SEED/.gitattributes"
: >"$SEED/definitions/plan.md"
PROJECT_ID=$(new_id)
TASK_ID=$(new_id)
printf 'schema = 1\nid = "%s"\ntitle = "Headless Demo"\nrepositories = ["demo"]\n\n[rebalance]\non_landing = false\n' "$PROJECT_ID" >"$SEED/definitions/project.toml"
cat >"$SEED/definitions/task.toml" <<TOML
schema = 1
id = "$PROJECT_ID"
goal = "Headless Demo"
kind = "other"
created = $(iso_now)
TOML
cat >"$SEED/definitions/tasks/write-note/task.toml" <<TOML
schema = 1
id = "$TASK_ID"
goal = "Write a note"
kind = "pr-ship"
work_kind = "docs"
areas = []
created = $(iso_now)

[[todos]]
name = "implement"
TOML
cat >"$SEED/definitions/lanes/lanes.toml" <<'TOML'
schema = 1
owner = "top"

[[kind]]
name = "design"
count = 1
areas = false
rules = ["prepare"]
unattended = false

[rules.prepare]
work_kind = "docs"
state = ["ready", "in-progress"]
workflow = "fake job"
TOML
cat >"$SEED/definitions/workflows/fake-job/workflow.toml" <<'TOML'
schema = 1
name = "fake job"
description = "A job that writes a note"
start = "work"

[nodes.work]
kind = "program"
purpose = "Write a note"
script = "job.py"
language = "python"
permissions = { commands = ["git"], network = [], mcp = [] }
output = { result = { type = "choice", values = ["ok"] } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
TOML
cat >"$SEED/definitions/workflows/fake-job/job.py" <<'PY'
import json
import os

with open(os.environ["BONGOS_RESULT"], "w") as out:
    json.dump({"result": "ok"}, out)
PY
git -C "$SEED" add -A
git -C "$SEED" "${GIT_ID[@]}" commit -qm "the headless demo project"
mkdir -p "$(dirname "$BARE")"
git init -q --bare -b main "$BARE"
git -C "$SEED" push -q "$BARE" main

write_settings() {
  mkdir -p "$(dirname "$1")"
  cat >"$1" <<JSON
{
  "base_keymap": "Emacs",
  "task_builder": { "enabled": false },
  "project_repository": { "enabled": true },
  "workflows": { "programs": { "unsandboxed": "allow" } },
  "work": {
    "repositories": [
      { "name": "demo", "path": "$CODE", "deployments": true, "merge_is_ship": true, "branch_template": "{slug}" }
    ]
  },
  "project_authority": { "enabled": true, "fresh_seconds": 5, "refresh_interval_seconds": 5 },
  "lanes": { "reevaluate_interval": 2, "on_interruption": "ask", "host": { "idle_exit_seconds": 600 } }
}
JSON
}
printf 'a note the editor holds focus in\n' >"$NOTE"
write_settings "$SETTINGS_FILE"
write_settings "$HOME_TWO/$BONGOS_CONFIG_PATH/settings.json"
launch_drawn
focus_center
wkeys g a
choose "$BARE"
poll 90 "the clone in $PROJ" test -d "$PROJ/repository/.git"
poll 30 "the project list" test -s "$HOME_ONE/.local/state/bongos/project-repositories.toml"
quit_app
launch_drawn "$NOTE"
focus_center
keys ctrl+c w g shift+h
wait_for_settled
act keys Return
wait_for_settled
click_confirm
act type_text Confirm
keys Return
poll 120 "the remote's main to name github" main_names 'github' || fail "the hand over did not reach the remote: $(git -C "$BARE" show main:definitions/project.toml)"
poll 60 "shared state on the remote" has_state || fail "no refs/bongos/state on the remote after the hand over"
quit_app
cp "$RUN/config-backup/settings-86.json" "$SETTINGS_FILE"
say "smoke: the project is under github authority on $BARE"

git clone -q "$BARE" "$CHECKOUT"
git -C "$CHECKOUT" config user.name bongos
git -C "$CHECKOUT" config user.email bongos@example.invalid
HEADLESS_OUT="$RUN/headless-86.out"
HEADLESS_CODE=0
headless() {
  HEADLESS_CODE=0
  env -u DISPLAY -u WAYLAND_DISPLAY -u XDG_RUNTIME_DIR HOME="$HOME_TWO" "$APP_DIR/bin/bongos-headless" "$@" >"$HEADLESS_OUT" 2>&1 </dev/null || HEADLESS_CODE=$?
}
[ -z "$(task_owner "$TASK_ID")" ] || fail "the task had an owner before bongos-headless started: $(task_owner "$TASK_ID")"
lanes_started() { headless lanes start --project "$CHECKOUT"; [ "$HEADLESS_CODE" = 0 ]; }
poll 120 "bongos-headless lanes start" lanes_started || fail "bongos-headless lanes start --project exited $HEADLESS_CODE: $(cat "$HEADLESS_OUT")"
claimed() { [ -n "$(task_owner "$TASK_ID")" ]; }
poll 180 "a lane of bongos-headless to claim the task" claimed || fail "the lane claimed no task: $(git -C "$BARE" for-each-ref 'refs/bongos/')"
say "smoke: the headless lane claimed the task as engine $(task_owner "$TASK_ID")"
REGISTRY=$(find -H "$HOME_TWO" -name project-repositories.toml -not -path "*/engine-checkouts/*" 2>/dev/null)
[ -z "$REGISTRY" ] || fail "the second home registered a project: $REGISTRY"
[ ! -d "$HOME_TWO/.local/share/bongos/projects" ] || [ -z "$(ls -A "$HOME_TWO/.local/share/bongos/projects")" ] ||
  fail "the second home holds a project folder: $(ls "$HOME_TWO/.local/share/bongos/projects")"
say "smoke: nothing is registered in the second home"
headless lanes stop --project "$CHECKOUT"
[ "$HEADLESS_CODE" = 0 ] || fail "lanes stop exited $HEADLESS_CODE: $(cat "$HEADLESS_OUT")"
headless host stop --project "$CHECKOUT"
[ "$HEADLESS_CODE" = 0 ] || fail "host stop exited $HEADLESS_CODE: $(cat "$HEADLESS_OUT")"
# Only this scenario's engine hosts count: started for its checkout (the host gets its real path as an
# argument) or running with the second home, so another host on the machine does not matter.
CHECKOUT_REAL=$(cd "$CHECKOUT" && pwd -P)
our_engine_hosts() {
  local pid
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$CHECKOUT_REAL" ||
      tr '\0' '\n' <"/proc/$pid/environ" 2>/dev/null | grep -qxF -- "HOME=$HOME_TWO"; then
      echo "$pid"
    fi
  done
}
engines_gone() { [ -z "$(our_engine_hosts)" ]; }
poll 120 "the headless engine host to exit" engines_gone ||
  fail "an engine host still runs: $(for pid in $(our_engine_hosts); do tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null; echo; done)"

# ---------------------------------------------------------------------------------------------
step "d: a state.db stamped with a newer schema is refused"
NEWER=/tmp/n86
rm -rf "$NEWER"
"$SCRIPTS/fixtures/headless-project.sh" "$NEWER" >"$RUN/fixture-86.log" 2>&1 || fail "the fixture project could not be built: $(tail -n3 "$RUN/fixture-86.log")"
python3 -I - "$NEWER/parts/state/state.db" <<'PY'
import sqlite3
import sys

db = sqlite3.connect(sys.argv[1])
db.execute("PRAGMA user_version = 2")
db.commit()
db.close()
PY
mkdir -p "$NEWER/home" "$NEWER/tmp"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$NEWER/home/.gitconfig"
REFUSED_OUT="$RUN/refused-86.out"
REFUSED_CODE=0
env -i PATH="$PATH" LANG=C.UTF-8 HOME="$NEWER/home" TMPDIR="$NEWER/tmp" \
  XDG_CONFIG_HOME="$NEWER/xdg/config" XDG_DATA_HOME="$NEWER/xdg/data" \
  XDG_STATE_HOME="$NEWER/xdg/state" XDG_CACHE_HOME="$NEWER/xdg/cache" \
  GIT_CONFIG_GLOBAL="$NEWER/home/.gitconfig" GIT_CONFIG_NOSYSTEM=1 \
  timeout 60 "$APP_DIR/bin/bongos-headless" lanes start --project "$NEWER/project" >"$REFUSED_OUT" 2>&1 </dev/null || REFUSED_CODE=$?
[ "$REFUSED_CODE" = 1 ] || fail "a newer state.db: lanes start exited $REFUSED_CODE, not 1: $(cat "$REFUSED_OUT")"
WANT="the project's state was written by a newer bongos (schema 2; this bongos knows schema 1); install a newer release"
[ "$(wc -l <"$REFUSED_OUT")" = 1 ] && grep -qF -- "$WANT" "$REFUSED_OUT" || fail "the refusal is not the one line \"$WANT\": $(cat "$REFUSED_OUT")"
[ -z "$(find "$NEWER/parts/state" -name '*-wal')" ] || fail "a -wal file appeared next to the newer state.db"
env -i PATH="$PATH" HOME="$NEWER/home" "$APP_DIR/bin/bongos-headless" host stop --now --project "$NEWER/project" >/dev/null 2>&1 </dev/null || true
say "smoke: a state.db at schema 2 is refused at once: $(cat "$REFUSED_OUT")"
chmod -R u+w "$NEWER" "$SHORT" 2>/dev/null || true
rm -rf "$NEWER" "$SHORT"

# ---------------------------------------------------------------------------------------------
step "e: install-headless verifies the checksum and installs from staged archives"
RELEASE="$RUN/release-86"
VERSION=9.9.9
ARCH=$(uname -m)
ARCHIVE="bongos-headless-$VERSION-linux-$ARCH.tar.gz"
rm -rf "$RELEASE"
mkdir -p "$RELEASE/stage/bongos-headless-$VERSION/bin" "$RELEASE/out"
cp "$BIN_DIR/bongos-headless" "$RELEASE/stage/bongos-headless-$VERSION/bin/bongos-headless"
tar -C "$RELEASE/stage" -czf "$RELEASE/out/$ARCHIVE" "bongos-headless-$VERSION"
(cd "$RELEASE/out" && sha256sum -- "$ARCHIVE") >"$RELEASE/out/SHA256SUMS"
INSTALL_OUT="$RUN/install-86.out"
INSTALL_CODE=0
python3 -I "$SCRIPTS/install-headless" --from "$RELEASE/out" --version "$VERSION" --dest "$RELEASE/installed" >"$INSTALL_OUT" 2>&1 || INSTALL_CODE=$?
[ "$INSTALL_CODE" = 0 ] || fail "install-headless exited $INSTALL_CODE: $(cat "$INSTALL_OUT")"
grep -qx "APP_DIR=$RELEASE/installed" "$INSTALL_OUT" || fail "install-headless did not print its APP_DIR: $(cat "$INSTALL_OUT")"
[ -x "$RELEASE/installed/bin/bongos-headless" ] || fail "install-headless installed no bin/bongos-headless"
say "smoke: install-headless installed: $(head -n1 "$INSTALL_OUT")"
# A wrong checksum installs nothing.
printf '0%.0s' $(seq 64) >"$RELEASE/zeros"
printf '%s  %s\n' "$(cat "$RELEASE/zeros")" "$ARCHIVE" >"$RELEASE/out/SHA256SUMS"
INSTALL_CODE=0
python3 -I "$SCRIPTS/install-headless" --from "$RELEASE/out" --version "$VERSION" --dest "$RELEASE/refused" >"$INSTALL_OUT" 2>&1 || INSTALL_CODE=$?
[ "$INSTALL_CODE" = 1 ] || fail "install-headless with a wrong checksum exited $INSTALL_CODE, not 1"
grep -q "does not match SHA256SUMS" "$INSTALL_OUT" || fail "install-headless did not name the checksum: $(cat "$INSTALL_OUT")"
[ ! -e "$RELEASE/refused" ] || fail "a wrong checksum still unpacked into the destination"
say "smoke: a wrong checksum is refused and nothing is installed"
