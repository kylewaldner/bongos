# Scenario for feature 100-headless-hosted-setup. Sourced by script/bongos/smoke after the base flow
# (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME,
# DISPLAY, the proxy and the helpers of lib.sh. Debug builds only.
#
# The built `bongos-headless` answers the headless words of the hosted setup (`github set-up`,
# `github set up`, `github regenerate`, `github switch`) on a machine with no project, offline:
#   1. off: with `github_lanes.setup.headless` false in settings.json, every word (a dry run too) is
#      refused with exit 1 and the setting's name, before any project is looked for.
#   2. on: with the setting back as it was (on by default), the words get past the setting and stop
#      at the project: none is set up on this machine, so each exits 2 and writes nothing.
# Not shown, because this build cannot drive it offline: the plan and apply against a forge, the
# proof of a person, the pull request and the verify. The crate's own scenario test
# (`bongos_hosted_setup`, `the_headless_setup_from_first_use_to_a_refused_job`) runs them over a
# fake forge and local bare repositories.
# The scenario restores settings.json.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 100-headless-hosted-setup skipped under BONGOS_STOCK=1: the stock run has no headless setup"
  return 0
fi

for tool in timeout; do
  command -v "$tool" >/dev/null || { echo "bongos: $tool is not installed; the scenario needs it" >&2; exit 1; }
done

fail() {
  echo "bongos: $*" >&2
  exit 1
}

HEADLESS="$(dirname "$BONGOS_BIN")/bongos-headless"
[ -x "$HEADLESS" ] || fail "no bongos-headless at $HEADLESS"
SETTINGS_FILE="$HOME/$BONGOS_CONFIG_PATH/settings.json"
EMPTY="$RUN/empty-100"
OUT_100="$RUN/out-100"
mkdir -p "$EMPTY" "$OUT_100" "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-100.json"
restore_settings_100() { cp "$RUN/config-backup/settings-100.json" "$SETTINGS_FILE"; }

WORDS_100=(
  "github set-up --dry-run"
  "github set up --dry-run"
  "github regenerate --dry-run"
  "github switch dispatch on"
)

# Runs one word of WORDS_100 in the empty directory and sets CODE_100; the output is in $OUT_100.
run_word() {
  local name=$1 word=$2
  CODE_100=0
  # shellcheck disable=SC2086 # the word is split into its arguments on purpose
  env -u DISPLAY -u WAYLAND_DISPLAY -u BONGOS_RUN_ID -u BONGOS_TASK_ID \
    timeout 60 "$HEADLESS" --project "$EMPTY" $word \
    >"$OUT_100/$name.out" 2>"$OUT_100/$name.err" </dev/null || CODE_100=$?
}

step "off: github_lanes.setup.headless false refuses every headless word"
printf '{\n  "github_lanes": { "setup": { "headless": false } }\n}\n' >"$SETTINGS_FILE"
for index in "${!WORDS_100[@]}"; do
  word=${WORDS_100[$index]}
  run_word "off-$index" "$word"
  if [ "$CODE_100" != 1 ]; then
    restore_settings_100
    fail "'$word' with headless off exited $CODE_100, not 1: $(cat "$OUT_100/off-$index.err")"
  fi
  if ! grep -qF "headless set up is off (github_lanes.setup.headless)" "$OUT_100/off-$index.err"; then
    restore_settings_100
    fail "'$word' with headless off did not name the setting: $(cat "$OUT_100/off-$index.err")"
  fi
done
restore_settings_100
say "smoke: with headless off, set-up, set up, regenerate and switch were refused (exit 1)"

step "on: the words pass the setting and stop at the missing project"
for index in "${!WORDS_100[@]}"; do
  word=${WORDS_100[$index]}
  run_word "on-$index" "$word"
  [ "$CODE_100" = 2 ] ||
    fail "'$word' with no project exited $CODE_100, not 2: $(cat "$OUT_100/on-$index.err")"
  ! grep -qF "headless set up is off" "$OUT_100/on-$index.err" ||
    fail "'$word' was refused as off with the setting on: $(cat "$OUT_100/on-$index.err")"
done
[ -z "$(ls -A "$EMPTY")" ] || fail "a word wrote into $EMPTY: $(ls -A "$EMPTY")"
say "smoke: with headless on and no project, every word exited 2 and wrote nothing"
