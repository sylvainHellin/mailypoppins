# TUI design mockups

These scripts draw the figures of [../quiet.md](../quiet.md) cell by cell, from the demo fixture.
From the repo root, this command redraws the eight quiet figures into `docs/tui-design/figures/` and prints the WCAG contrast table:

```sh
uv run python docs/tui-design/mockups/quiet/build.py
```

The build exits with status 1 when a contrast pair or the list layout check fails.
Screen names as arguments redraw only those screens, for example `uv run python docs/tui-design/mockups/quiet/build.py 01-mail 07-mail-reader`.

## Contents

- `kit/tuikit.py` holds the cell buffer, the drawing calls and `render_png`; its docstring documents the API.
- `kit/fixture.py` holds the demo data (account, mailboxes, messages, conversation, reader, calendar week, command palette entries, hints), the icon table and the current TUI theme.
- `kit/test_fixture.py` and `kit/test_tuikit.py` test the kit: `cd docs/tui-design/mockups/kit && uv run python -m unittest test_fixture test_tuikit`.
- `kit/fonts/` holds JetBrains Mono 2.305 (upright and italic variable webfonts, SIL Open Font License 1.1) and Symbols Nerd Font Mono (MIT), each with its licence file.
- `quiet/build.py` draws every quiet screen.

## Rendering

`render_png` writes an HTML page of the cell grid to `/var/tmp/mp-tui-design/` and screenshots it with a headless Chromium.
The kit takes the browser from `$CHROME`, else the newest Playwright `chromium-headless-shell` under `~/.cache/ms-playwright/` (Linux) or `~/Library/Caches/ms-playwright/` (macOS).
The scripts need only the Python standard library.
