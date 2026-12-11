# Scenario pickers/host/modal for feature 35-modal-minibuffer. Sourced by script/bongos/smoke after the
# base flow (the app is quit, final.png exists), inside the bwrap sandbox, with set -euo pipefail, RUN,
# HOME, DISPLAY, the proxy and the helpers of lib.sh.
#
# `minibuffer.style` is `modal` by default, so settings.json says nothing about `minibuffer`; it holds
# `"base_keymap": "Emacs"` and the theme. The scenario builds its own project, with Rectangle.kt open.
# For a dark theme (True Dark) and then a light one (The Inner Light) it captures, as full frames:
#   1. the calm window (design-calm-dark): no prompt, no strip row above the status bar;
#   2. C-x C-f and `inv svc`: the large go to file dialog (design-go-to-file-<theme>), then Esc, which
#      leaves the window as the calm frame was (the status bar is masked: its items vary);
#   3. M-x and `t`: the compact command dialog (design-command-<theme>), then C-g;
#   4. C-x C-f and `newdir/Scratch.kt` C-j: the yes/no question to create the directory
#      (design-yes-no-<theme>), then Enter, which takes the default answer, no: `newdir` is not made.
# Each frame must show a UI (frame_has_ui). The scenario leaves the app quit and restores settings.json;
# it never writes final.png.

if [ -n "${stock:-}" ]; then
  say "smoke: scenario 35-modal-minibuffer skipped under BONGOS_STOCK=1: the stock run has no modal minibuffer"
  return 0
fi

CONFIG_DIR="$HOME/$BONGOS_CONFIG_PATH"
SETTINGS_FILE="$CONFIG_DIR/settings.json"
PROJ="$RUN/modal-project"
BAR_ROWS=34

command -v import >/dev/null || { echo "bongos: ImageMagick is not installed; the scenario needs it" >&2; exit 1; }

fail() {
  echo "bongos: $*" >&2
  exit 1
}

write_settings() {
  cat >"$SETTINGS_FILE" <<JSON
{
  "base_keymap": "Emacs",
  "theme": "$1"
}
JSON
}

# The window's rows are the screen's: Xvfb is 1280x800 and the window fills it. The md5 of a frame
# with the bottom BAR_ROWS rows (the status bar, whose items vary) painted over.
masked_hash() {
  convert "$RUN/$1.png" -fill black -draw "rectangle 0,$((800 - BAR_ROWS)) 1279,799" rgb:- | md5sum
}

# The number of distinct colors in a column at the middle of the window, over the last <$2> rows of
# frame <$1>. The middle of the status bar holds no item, so one color means the status bar reaches
# the bottom edge and no strip row (with its own background and border) sits below it.
bottom_column_colors() {
  convert "$RUN/$1.png" -crop "1x$2+640+$((800 - $2))" +repage -format '%k' info:
}

# <$1> is the shot name. Capture a full frame and require it to show a UI.
capture() {
  shot "$1"
  frame_has_ui "$1" || fail "$1 shows no UI"
  say "smoke: screenshot $RUN/$1.png"
}

# The three dialogs in one theme. <$1> is "dark" or "light", <$2> the calm frame.
round() {
  local tone="$1" calm="$2"

  act keys ctrl+x ctrl+f
  act type_text "inv svc"
  capture "design-go-to-file-$tone"
  act keys Escape
  shot "after-esc-$tone"
  [ "$(masked_hash "after-esc-$tone")" = "$(masked_hash "$calm")" ] ||
    fail "$tone: Esc did not leave the window as the calm frame was"

  act keys alt+x
  act type_text t
  capture "design-command-$tone"
  act keys ctrl+g
  shot "after-cg-$tone"
  [ "$(masked_hash "after-cg-$tone")" = "$(masked_hash "$calm")" ] ||
    fail "$tone: C-g did not leave the window as the calm frame was"

  act keys ctrl+x ctrl+f
  act type_text "newdir/Scratch.kt"
  act keys ctrl+j
  capture "design-yes-no-$tone"
  act keys Return
  [ ! -e "$PROJ/newdir" ] || fail "$tone: Enter on the yes/no made newdir; the default answer is no"
  shot "after-no-$tone"
  [ "$(masked_hash "after-no-$tone")" = "$(masked_hash "$calm")" ] ||
    fail "$tone: answering no did not leave the window as the calm frame was"
}

# ---------------------------------------------------------------------------------------------
step "Modal minibuffer: go to file, M-x and a yes/no question in a dialog, True Dark and The Inner Light"
mkdir -p "$RUN/config-backup"
cp "$SETTINGS_FILE" "$RUN/config-backup/settings-35.json"

SERVICE="$PROJ/billing/src/main/kotlin/com/acme/billing/service"
mkdir -p "$SERVICE" "$PROJ/billing/src/test/kotlin/com/acme/billing/service" \
  "$PROJ/billing/src/main/kotlin/com/acme/billing/status"
cat >"$PROJ/Rectangle.kt" <<'KT'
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
printf 'package bongos.edit\n\nclass Region\n' >"$PROJ/Region.kt"
printf 'package bongos.edit\n\nclass KillRing\n' >"$PROJ/KillRing.kt"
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
printf 'package com.acme.billing\n\ninterface InvoiceService\n' >"$SERVICE/InvoiceService.kt"
printf 'package com.acme.billing\n\nclass InvoiceServiceTest\n' \
  >"$PROJ/billing/src/test/kotlin/com/acme/billing/service/InvoiceServiceTest.kt"
printf 'package com.acme.billing\n\nclass InvoiceStatusService\n' \
  >"$PROJ/billing/src/main/kotlin/com/acme/billing/status/InvoiceStatusService.kt"
git -C "$PROJ" init -q

write_settings "True Dark"
launch "$PROJ" "$PROJ/Rectangle.kt"
wait_for_window
wait_for_title 'Rectangle\.kt'
poll 60 "a rendered frame" ui_rendered
wait_for_settled

# The calm window: nothing is open, and the status bar reaches the bottom edge of the window.
capture design-calm-dark
[ "$(bottom_column_colors design-calm-dark 20)" = 1 ] ||
  fail "the calm frame has a strip row below the status bar: $(bottom_column_colors design-calm-dark 20) colors in the bottom rows"
round dark design-calm-dark

# The same in the light theme.
act write_settings "The Inner Light"
capture design-calm-light
[ "$(bottom_column_colors design-calm-light 20)" = 1 ] ||
  fail "the light calm frame has a strip row below the status bar"
round light design-calm-light

quit_app
[ ! -e "$PROJ/newdir" ] || fail "newdir was made"
if grep -q minibuffer "$SETTINGS_FILE"; then
  fail "settings.json mentions the minibuffer, but modal is its default: $(cat "$SETTINGS_FILE")"
fi
cp "$RUN/config-backup/settings-35.json" "$SETTINGS_FILE"
