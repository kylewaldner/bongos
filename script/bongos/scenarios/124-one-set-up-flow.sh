# Scenario for feature 124-one-set-up-flow. Sourced by script/bongos/smoke after the base flow (the app
# is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY, the
# proxy and the helpers of lib.sh. Debug builds only.
#
# Setup: a fixture project (fixtures/headless-project.sh) given a hosted lane kind and a workflow host
# on GitHub, with a stand-in `gh` (fixtures/fake-gh-hosted) first on PATH. The environment of every
# word holds an ambient GH_TOKEN and the declared actions token (ACTIONS_API_TOKEN), both random.
#   1. the stand-in's log shows the declared token on every call, never the ambient one.
#   2. no output of a word holds either token.
#   3. with the contents folder answering 404 and the repository readable, `github regenerate
#      --dry-run` lists the generated files as new.
#   4. with the repository unreadable too, it fails (exit 1) and names the listing.
# `github set up --dry-run` is run the same way and must plan with the declared token only.
# The scenario stops the engine host the words started.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 124-one-set-up-flow skipped under BONGOS_STOCK=1: the stock run has no hosted set up"
  return 0
fi

for tool in git python3 timeout pgrep; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
[ -x "$HEADLESS" ] || fail "no bongos-headless at $HEADLESS"
WORK_124="$RUN/work-124"
FIXTURE="$WORK_124/fixture"
STORE="$WORK_124/store"
GH_BIN="$WORK_124/bin"
OUT_124="$WORK_124/out"
PROJECT="$FIXTURE/project"
HOST_SLUG=bongos-smoke/lane-host
GIT_ID=(-c user.name=bongos -c user.email=bongos@example.invalid)
AMBIENT_TOKEN="ambient-$(cat /proc/sys/kernel/random/uuid)"
DECLARED_TOKEN="declared-$(cat /proc/sys/kernel/random/uuid)"
rm -rf "$WORK_124"
mkdir -p "$STORE" "$GH_BIN" "$OUT_124" "$FIXTURE/home" "$FIXTURE/tmp"

step "setup: a project with a workflow host on GitHub and a stand-in gh"
"$BONGOS_ROOT/script/bongos/fixtures/headless-project.sh" "$FIXTURE/build" >"$WORK_124/fixture.log" 2>&1 ||
  fail "the fixture project could not be built: $(tail -n3 "$WORK_124/fixture.log")"
# The fixture builds into its own directory; use it as the project's home.
FIXTURE="$FIXTURE/build"
mkdir -p "$FIXTURE/home" "$FIXTURE/tmp"
PROJECT="$FIXTURE/project"
printf '[user]\n\tname = bongos\n\temail = bongos@example.invalid\n' >"$FIXTURE/home/.gitconfig"
cat >"$PROJECT/definitions/project.toml" <<TOML
schema = 1
id = "7d5a1c2e-3b4f-4a60-9c1d-0e2f3a4b5c6d"
title = "Headless project"
repositories = ["greeting", "lanes"]

[code_repository.greeting]
url = "https://github.com/bongos-smoke/greeting.git"
token = "CODE_TOKEN"

[code_repository.lanes]
url = "https://github.com/$HOST_SLUG.git"
token = "HOST_TOKEN"

[authority]
system = "github"
handoff = 1
remote = "origin"
TOML
cat >"$PROJECT/definitions/lanes/lanes.toml" <<'TOML'
schema = 1
owner = "top"

[[kind]]
name = "build"
runner = "bongos-smoke"
areas = false
unattended = false
rules = ["build"]

[rules.build]
work_kind = "code"
state = ["ready", "in-progress"]
workflow = "headless check"
TOML
mkdir -p "$PROJECT/definitions/github"
cat >"$PROJECT/definitions/github/github.toml" <<'TOML'
schema = 1
workflow_host = "lanes"
trigger_kind = "build"
release_source = "https://example.invalid/bongos-smoke/releases"

[switches]
dispatch = true

[tokens]
actions = "job"
TOML
git -C "$PROJECT" remote add origin "https://github.com/bongos-smoke/the-project.git"
git -C "$PROJECT" add definitions/project.toml definitions/lanes/lanes.toml definitions/github/github.toml
git -C "$PROJECT" "${GIT_ID[@]}" commit -qm "a hosted project"
# The commit the project shows is the one that passed the checks: the one just made.
python3 -I - "$FIXTURE/parts/state/state.db" "$(git -C "$PROJECT" rev-parse main)" <<'PY'
import sqlite3
import sys

db = sqlite3.connect(sys.argv[1])
db.execute("UPDATE meta SET value = ? WHERE key = 'verified_commit'", (sys.argv[2],))
db.commit()
db.close()
PY
python3 -I - "$FIXTURE/xdg/config/bongos/settings.json" <<'PY'
import json
import sys

path = sys.argv[1]
settings = json.load(open(path))
settings["project_authority"] = {"enabled": True, "fresh_seconds": 5, "refresh_interval_seconds": 5}
with open(path, "w") as handle:
    json.dump(settings, handle, indent=2)
    handle.write("\n")
PY
cp "$BONGOS_ROOT/script/bongos/fixtures/fake-gh-hosted" "$GH_BIN/gh"
chmod +x "$GH_BIN/gh"
printf '%s\n' "$DECLARED_TOKEN" >"$STORE/declared-token"
printf '%s\n' "$AMBIENT_TOKEN" >"$STORE/ambient-token"

CODE_124=0
# word <name> <words...>: one headless word on the project; output in $OUT_124/<name>.out and .err.
word() {
  local name=$1
  shift
  CODE_124=0
  env -i PATH="$GH_BIN:$PATH" LANG=C.UTF-8 HOME="$FIXTURE/home" TMPDIR="$FIXTURE/tmp" \
    XDG_CONFIG_HOME="$FIXTURE/xdg/config" XDG_DATA_HOME="$FIXTURE/xdg/data" \
    XDG_STATE_HOME="$FIXTURE/xdg/state" XDG_CACHE_HOME="$FIXTURE/xdg/cache" \
    GIT_CONFIG_GLOBAL="$FIXTURE/home/.gitconfig" GIT_CONFIG_NOSYSTEM=1 \
    GH_TOKEN="$AMBIENT_TOKEN" ACTIONS_API_TOKEN="$DECLARED_TOKEN" FAKE_GH_DIR="$STORE" \
    timeout 240 "$HEADLESS" "$@" --project "$PROJECT" >"$OUT_124/$name.out" 2>"$OUT_124/$name.err" </dev/null || CODE_124=$?
}
story() { printf 'exit %s: %s | %s' "$CODE_124" "$(tr '\n' '|' <"$OUT_124/$1.out")" "$(tr '\n' '|' <"$OUT_124/$1.err")"; }
stop_hosts() {
  local real pid
  real=$(cd "$PROJECT" && pwd -P)
  for pid in $(pgrep -f -- '--engine-host' || true); do
    if tr '\0' '\n' <"/proc/$pid/cmdline" 2>/dev/null | grep -qxF -- "$real"; then
      kill "$pid" 2>/dev/null || true
    fi
  done
}

# ---------------------------------------------------------------------------------------------
step "set up --dry-run: the plan reads through the stand-in with the declared token"
word set-up github set up --dry-run
[ "$CODE_124" = 0 ] || { stop_hosts; fail "github set up --dry-run exited $CODE_124, not 0: $(story set-up)"; }
say "smoke: set up --dry-run planned: $(head -n1 "$OUT_124/set-up.out")"

step "regenerate --dry-run: the contents folder answers 404, the repository is readable"
word regenerate github regenerate --dry-run
[ "$CODE_124" = 0 ] || { stop_hosts; fail "github regenerate --dry-run exited $CODE_124, not 0: $(story regenerate)"; }
grep -qF ".github/workflows/" "$OUT_124/regenerate.out" || { stop_hosts; fail "regenerate lists no workflow file: $(story regenerate)"; }
grep -E '^(workflow host|project repository): ' "$OUT_124/regenerate.out" | grep -qv "(new)$" &&
  { stop_hosts; fail "a generated file is not listed as new: $(story regenerate)"; }
grep -qF "(new)" "$OUT_124/regenerate.out" || { stop_hosts; fail "regenerate lists no new file: $(story regenerate)"; }
say "smoke: regenerate listed the generated files as new"

step "regenerate --dry-run with the repository unreadable too: it fails and names the listing"
: >"$STORE/unreadable"
word unreadable github regenerate --dry-run
rm -f "$STORE/unreadable"
[ "$CODE_124" = 1 ] || { stop_hosts; fail "regenerate with an unreadable repository exited $CODE_124, not 1: $(story unreadable)"; }
cat "$OUT_124/unreadable.out" "$OUT_124/unreadable.err" | grep -qF "listing .github/workflows of $HOST_SLUG" ||
  { stop_hosts; fail "the failure does not name the listing: $(story unreadable)"; }
say "smoke: an unreadable repository failed regenerate and named the listing"
stop_hosts

# ---------------------------------------------------------------------------------------------
step "tokens: the stand-in saw only the declared token and no output holds a token"
LOG_124="$STORE/fake-gh.log"
[ -s "$LOG_124" ] || fail "the stand-in gh was never called: $(story regenerate)"
grep -qF "token=declared" "$LOG_124" || fail "no call carried the declared token: $(cat "$LOG_124")"
! grep -v "token=declared$" "$LOG_124" || fail "a call did not carry the declared token only (lines above): $(cat "$LOG_124")"
for token in "$AMBIENT_TOKEN" "$DECLARED_TOKEN"; do
  ! grep -rlF -- "$token" "$OUT_124" || fail "an output holds a token: $(grep -rlF -- "$token" "$OUT_124")"
  ! grep -qF -- "$token" "$LOG_124" || fail "the stand-in's log holds a token"
done
say "smoke: $(wc -l <"$LOG_124") calls, every one with the declared token; no output holds a token"
