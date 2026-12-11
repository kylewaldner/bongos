# Scenario for feature 62-canonical-strip-picker. Sourced by script/bongos/smoke after the base flow (the
# app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN, HOME, DISPLAY,
# the proxy and the helpers of lib.sh.
#
# global_settings.json pins `"minibuffer": {"style": "minibuffer"}` (the default style is modal);
# settings.json holds the Emacs base keymap and both theme names, with the mode dark and then light.
# A small Kotlin project is opened on Rectangle.kt and the scenario captures, as full frames:
#   design-strip-calm-dark       the calm window with the strip empty.
#   design-strip-open-dark       C-x C-f with "inv svc" typed: the file list above the status bar.
#   design-strip-open-cmd-dark   M-x with "t" typed: the command list above the status bar.
#   design-strip-open-yn-dark    C-x C-f, "newdir/Scratch.kt", C-j: the create-directory yes/no line.
#   design-strip-open-light      the file list again, in the light theme.
# Checked: every shot shows a UI; the open frame differs from the calm frame above the status bar; the
# status bar band is the same in the calm and open frames; Esc returns to the calm frame; answering RET
# (the default, no) to the yes/no line creates no directory. The status bar's right end (cursor
# position, language, settings button) is masked out of every comparison.
# The scenario leaves the app quit and restores both settings files; it never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 62-canonical-strip-picker skipped under BONGOS_STOCK=1: the stock run has no strip"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
GLOBAL_FILE="$CONFIG_DIR/global_settings.json"
PROJ="$RUN/strip-project"
SERVICE="$PROJ/billing/src/main/kotlin/com/acme/billing/service"
# Rows of the window (1280x800): the status bar band, and the part of the frame above it.
BAR_TOP=743
BAR_HEIGHT=22
# The status bar items that may change by themselves, masked out of comparisons.
MASK_X=1100

command -v convert >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

# <$1> is the mode, "dark" or "light". Both theme names are explicit.
write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "theme": {"mode": "$1", "light": "The Inner Light", "dark": "True Dark"}
}
JSON
}

build_project() {
  rm -rf "$PROJ"
  mkdir -p "$SERVICE/status" "$PROJ/billing/src/test/kotlin/com/acme/billing/service" "$PROJ/editor/src/main/kotlin/bongos/edit"
  cat >"$SERVICE/InvoiceServiceImpl.kt" <<'KT'
package com.acme.billing

class InvoiceServiceImpl(
    private val repo: InvoiceRepo,
    private val clock: Clock,
) {

    fun issue(order: Order): Invoice {
        val lines = order.lines.map { price(it) }
        return repo.save(Invoice(lines, clock.now()))
    }
}
KT
  cat >"$SERVICE/InvoiceService.kt" <<'KT'
package com.acme.billing

interface InvoiceService {
    fun issue(order: Order): Invoice
}
KT
  cat >"$PROJ/billing/src/test/kotlin/com/acme/billing/service/InvoiceServiceTest.kt" <<'KT'
package com.acme.billing

class InvoiceServiceTest {
    fun issuesOneInvoicePerOrder() {
        check(InvoiceServiceImpl(FakeRepo(), FixedClock()).issue(Order.sample()).lines.isNotEmpty())
    }
}
KT
  cat >"$SERVICE/status/InvoiceStatusService.kt" <<'KT'
package com.acme.billing.status

class InvoiceStatusService {
    fun statusOf(id: String): String = "open"
}
KT
  cat >"$PROJ/editor/src/main/kotlin/bongos/edit/Rectangle.kt" <<'KT'
package bongos.edit

data class Rectangle(
    val top: Int, val left: Int,
    val bottom: Int, val right: Int,
) {
    fun contains(row: Int, col: Int): Boolean =
        row in top..bottom && col in left..right

    // C-x SPC starts a rectangle mark; M-w copies it
    val width = right - left + 1
}
KT
}

# <$1> is the shot name. Capture a full frame and require it to show a UI.
capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
}

# The number of pixels that differ between frames <$1> and <$2> in the rows from <$3>, <$4> rows high, with
# the masked right end of the status bar painted black. A fuzz of 10% absorbs the tone of the status bar text, which is a few levels dimmer while the strip is open, and the
# antialiasing noise; every item stays at the same place.
band_diff() {
  local mask="rectangle $MASK_X,$BAR_TOP 1279,$((BAR_TOP + BAR_HEIGHT))"
  convert "$RUN/$1.png" -fill black -draw "$mask" -crop "1280x$4+0+$3" +repage "$RUN/band-a.png"
  convert "$RUN/$2.png" -fill black -draw "$mask" -crop "1280x$4+0+$3" +repage "$RUN/band-b.png"
  compare -fuzz 10% -metric AE "$RUN/band-a.png" "$RUN/band-b.png" null: 2>&1 || true
}

# Open the file picker in the strip and type <$1>.
open_files() {
  act keys ctrl+x ctrl+f
  act type_text "$1"
}

# ---------------------------------------------------------------------------------------------
step "Canonical strip picker: file list, command list and yes/no line above the status bar"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-62.json"
cp "$GLOBAL_FILE" "$RUN/config-backup/global-62.json"
# The default style is modal; the strip is under test, so pin it.
sed -i '1s/^{$/{\n  "minibuffer": { "style": "minibuffer" },/' "$GLOBAL_FILE"
grep -q '"style": "minibuffer"' "$GLOBAL_FILE" || fail "the strip style pin is missing from $GLOBAL_FILE (its first line is not a bare {)"
build_project
write_settings dark

launch "$PROJ" "$PROJ/editor/src/main/kotlin/bongos/edit/Rectangle.kt"
wait_for_window
wait_for_title 'Rectangle\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled
xdo mousemove 700 400 click 1
wait_for_settled

capture design-strip-calm-dark

open_files "inv svc"
capture design-strip-open-dark
act keys Escape
capture strip-after-escape-dark

act keys alt+x
act type_text "t"
capture design-strip-open-cmd-dark
act keys ctrl+g

open_files "newdir/Scratch.kt"
act keys ctrl+j
capture design-strip-open-yn-dark
act keys Return
wait_for_settled
[ ! -e "$PROJ/newdir" ] || fail "answering RET (the default, no) created $PROJ/newdir"

act write_settings light
open_files "inv svc"
capture design-strip-open-light
act keys Escape

quit_app
cp "$RUN/config-backup/settings-62.json" "$SETTINGS_FILE"
cp "$RUN/config-backup/global-62.json" "$GLOBAL_FILE"

for name in calm-dark open-dark open-cmd-dark open-yn-dark open-light; do
  [ -f "$RUN/design-strip-$name.png" ] || fail "design-strip-$name.png was not written"
done
[ "$(band_diff design-strip-calm-dark design-strip-open-dark 0 "$BAR_TOP")" -gt 0 ] ||
  fail "the open frame equals the calm frame above the status bar: the list did not rise"
[ "$(band_diff design-strip-calm-dark design-strip-open-dark "$BAR_TOP" "$BAR_HEIGHT")" = 0 ] ||
  fail "the status bar band differs between the calm and the open frame"
[ "$(band_diff design-strip-calm-dark strip-after-escape-dark 0 800)" = 0 ] ||
  fail "after Esc the frame is not the calm frame"
say "smoke: strip picker: the list rises above the status bar, which does not change; Esc restores the calm frame"
