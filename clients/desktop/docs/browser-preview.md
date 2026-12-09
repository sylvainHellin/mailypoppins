# Browser preview

The browser preview runs the frontend in an ordinary browser, with every Tauri command answered by the fixture backend the tests use.
It lets an agent with a browser, or Sylvain without a build, check the screens, the keys and the mouse paths of a change before a real window does.
What only the window can show stays for `MP_DESKTOP_FIXTURE=1 pnpm tauri dev` or the installed app: the native menu, the file and folder pickers, the embedded terminal, the updater, the reader's `mpmsg` scheme and its navigation guard, and every behaviour of a real daemon.

## Run

```sh
cd clients/desktop
pnpm preview:browser                          # http://localhost:1430
pnpm preview:browser --host 100.76.10.100     # on the Mac's tailnet address, for BrowserOS neo on the home server
```

The dev server listens on port 1430, beside `pnpm tauri dev` on 1420.
On the home server the file watchers can run out ("too many open files", EMFILE); `CHOKIDAR_USEPOLLING=1 CHOKIDAR_INTERVAL=2000 pnpm preview:browser` polls instead.
A reload starts from the fixtures again, with the preferences the page kept in its `localStorage`.

## How it is wired

`src/fixture/backend.ts` is the fixture backend: plain TypeScript that answers every command from `fixtures/*.json` the way `src-tauri/src/fixture.rs` does, holds the event Channel, and keeps its state in `mock`.
`src/test/tauri-mock.ts` is the vitest face of it, the entry points wrapped in `vi.fn`.
`src/fixture/preview.ts` is the preview's face: vite.config.ts aliases `@/lib/tauri` to it in the `browser` mode only.
The reader frame loads a blob of what the backend serves for the `mpmsg` URL, under the strict reader CSP, read from `csp_policy` in `crates/mp-core/src/parse.rs`, and with the bridge, read from `src-tauri/src/reader.rs`.
`server.fs.allow` in vite.config.ts names `crates/mp-core/src` for that one import, since the file lies outside the project.

Three guards keep the backend out of the app:

- the alias exists only in the `browser` mode, and vite.config.ts refuses `vite build` in that mode;
- `scripts/fixture-guard.ts`, a build-only plugin in vite.config.ts, fails `vite build` when any module under `src/fixture/` is loaded, an import of a single export included;
- `pnpm build`, which `tauri build` runs, ends with `scripts/check-bundle.ts`, which fails when `dist/` holds a string only the backend carries, a backstop for what the plugin misses.

## Driving the fixture

`window.mpFixture` is the backend module, for the browser console or an agent's `evaluate`.
The fixture's long operations wait until their driver settles them, as in the tests; fixture.rs settles them on its own timers instead.

```js
mpFixture.mock                                   // the state: rows, drafts, holds, outbox, settings, ...
mpFixture.emitEnvelope("state.invalidate", { resource: "mailbox:work/inbox", scope: { query: "counts" } })
mpFixture.emit({ type: "connection", status: { state: "failed", error: { kind: "version_mismatch", why: "...", socket: "", log: "", daemon_version: "0.9.0", daemon_protocol: { min: 1, max: 1 } } } })
mpFixture.emitMenu("settings")                   // a native menu item, by its id in src-tauri/src/menu.rs
mpFixture.settleRebuild()                        // the oldest contact rebuild; { saved: "refused_shrunk" } or { fail: "..." }
mpFixture.settleSync()                           // the oldest sync, succeeded; { silent: true } ends it with no finish, so a Cancel comes too late
mpFixture.settleRsvp()                           // the oldest event_respond answer; { fail: true } or { delivered: false }
mpFixture.settleInvite()                         // the oldest invitation sent
mpFixture.settleEventCreate()                    // the oldest event_create; { fail: true }
mpFixture.settleEventChange()                    // the oldest event_update, event_cancel or event_delete; { fail: true }, or { dropped: true } for one that landed before the daemon restarted, whose retry counts as done
mpFixture.reportDeviceCode(); mpFixture.settleSignIn()
mpFixture.simulateInvite(false)                  // invite_update; true for invite_cancel
mpFixture.simulateSignatureChanged()
mpFixture.simulateDraftInvalid("home", "<draft id>", "<parse error>")   // a save broke that draft's frontmatter (PERSO-382)
mpFixture.mock.picked = "/home/fixture/Documents/report.pdf"   // what the next Browse answers
```

The fixture's calendar events sit in the week of 12 October 2099: in the Calendar view, `g t`, `2099-10-14` and Enter go there.

State the app reads at startup (a calendar-only account, a refused login, outbox rows, a failing connection) has to be in `mock` before the app renders, which a change after the page loaded is too late for.
A driver sets it with an init script that traps the assignment of `window.mpFixture` and runs its setup on the module before `preview.ts` returns:

```js
Object.defineProperty(window, "mpFixture", {
  configurable: true,
  set(fx) {
    Object.defineProperty(window, "mpFixture", { value: fx, writable: true, configurable: true });
    fx.mock.accounts[0].calendar_only = true;     // the setup, before the first render
  },
});
```

Holds never fire on their own: Cancel ends one, and `mpFixture.mock.holds` lists them.
An editor open is journaled in `mpFixture.mock.editorOpens` and launches nothing, as fixture mode does.
