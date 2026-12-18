#!/usr/bin/env bash
# Regenerate the website's TUI screenshot (website/public/tui-screenshot.png,
# PERSO-187) from the TUI's own view code on a frozen fixture with made-up
# mail: the ignored test clients/tui/src/ui/website_screenshot.rs writes the
# frame as HTML, and headless Chromium captures it at twice the pixel density.
#
# Usage: scripts/tui-screenshot.sh [output.png]
# Needs Playwright's Chromium (~/.cache/ms-playwright, on macOS
# ~/Library/Caches/ms-playwright) or $CHROME.
#
# For a picture of a change to the TUI's look, written to another file:
# MP_TUI_SCREENSHOT_COLS sets the width in columns (the website's is 190),
# MP_TUI_SCREENSHOT_ROWS the height in rows (the website's is 50),
# MP_TUI_SCREENSHOT_FRAME another frame than the mail view (contacts,
# calendar, calendar-week, conversation for the mail view in an open
# conversation, palette for the command palette with a query typed, help
# for the help overlay, leader and contacts-leader for the mail and the
# contacts view with the g leader pending, quoted and quoted-open for a
# reply whose quoted letter is folded or shown, alert for two health check
# warnings in the activity log only, or calendar-alert for the week grid
# after an event failed to save), MP_TUI_SCREENSHOT_DEPTH a reduced
# colour depth (256, or none for NO_COLOR), MP_TUI_SCREENSHOT_THEME another
# theme than the default (a name `theme` takes in config.toml),
# MP_TUI_SCREENSHOT_GLYPHS=plain the
# plain glyphs of `glyphs = "plain"` for a terminal without a Nerd Font.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
out="${1:-website/public/tui-screenshot.png}"
work="$(mktemp -d /var/tmp/mp-tui-screenshot.XXXXXX)"
trap 'rm -rf "$work"' EXIT
cp website/public/fonts/JetBrainsMono-Variable.woff2 \
   clients/desktop/src/assets/fonts/symbols-nerd-font/SymbolsNerdFontMono-Regular.woff2 "$work/"
MP_TUI_SCREENSHOT_HTML="$work/frame.html" MP_TUI_SCREENSHOT_FONTS="$work" \
  cargo test -q -p mp-tui --lib website_screenshot_html -- --ignored >/dev/null
chrome="${CHROME:-$( (ls -d ~/.cache/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell \
  ~/Library/Caches/ms-playwright/chromium_headless_shell-*/*/chrome-headless-shell 2>/dev/null || true) | tail -1)}"
"$chrome" --no-sandbox --hide-scrollbars --force-device-scale-factor=2 \
  --window-size=1600,900 --virtual-time-budget=2000 \
  --screenshot="$work/shot.png" "file://$work/frame.html" >/dev/null 2>&1
# The page is black around the terminal, which is cropped out.
python3 -I - "$work/shot.png" "$out" <<'PY'
import sys
from PIL import Image
img = Image.open(sys.argv[1]).convert("RGB")
img.crop(img.point(lambda v: 255 if v else 0).getbbox()).save(sys.argv[2], optimize=True)
PY
echo "$out"
