import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { TooltipProvider } from "@/components/ui/tooltip";
import { AppShell } from "@/components/shell/AppShell";
import { StoreProvider, useAppState } from "@/app/store";
import { PREFS_KEY } from "@/app/prefs";
import type { AppState } from "@/app/state";
import { RETIRED_OAUTH2_LINE } from "@/app/settings";
import { calendarScopeLine } from "@/components/settings/SettingsView";
import { shellReady } from "@/test/render";
import { setWidth } from "@/test/setup";
import { CONFIG_INVALID_AT, CONFIG_INVALID_MESSAGE, emitEnvelope, mock, MOCK_CONFIG_PATH, REDACTED, resetMock, simulateConfigAbsent } from "@/test/tauri-mock";

const SECRET = "hunter2-correct-horse";

const callsOf = (cmd: string) => mock.calls.filter((c) => c.cmd === cmd).map((c) => c.args);

/** The app with a probe that reads the model, so a test can look for what must not be in it. */
async function openSettings() {
  resetMock();
  return openSettingsKeeping();
}

/** `openSettings` over the mock as the test left it. */
async function openSettingsKeeping() {
  setWidth(1400);
  const probe = {} as { state: AppState };
  function Probe() {
    probe.state = useAppState();
    return null;
  }
  const user = userEvent.setup();
  render(
    <StoreProvider>
      <TooltipProvider>
        <AppShell />
        <Probe />
      </TooltipProvider>
    </StoreProvider>,
  );
  await shellReady();
  await user.click(screen.getByRole("button", { name: /^Settings$/ }));
  const view = await screen.findByRole("region", { name: "Settings" });
  await within(view).findByText(MOCK_CONFIG_PATH);
  return { user, probe, view };
}

const card = (view: HTMLElement, name: string) => within(view).getByRole("article", { name });

describe("the Settings view", () => {
  it("shows the daemon's configuration, read once on open, with the focus in the view", async () => {
    const { view } = await openSettings();
    expect(callsOf("config_get")).toHaveLength(1);
    expect(view.contains(document.activeElement)).toBe(true);
    expect(within(view).getByText("encrypted-file")).toBeInTheDocument();
    expect(within(view).getByText("10 seconds")).toBeInTheDocument();
    expect(within(view).getByText("Loaded")).toBeInTheDocument();
    const work = card(view, "work");
    expect(within(work).getByText("Password")).toBeInTheDocument();
    expect(within(work).getByText("Me <me@example.com>")).toBeInTheDocument();
    expect(within(work).getByText("smtp.work.example:465 as me@example.com")).toBeInTheDocument();
    expect(within(work).getByText("imap.work.example:993 as me@example.com")).toBeInTheDocument();
    const home = card(view, "home");
    expect(within(home).getByText("Microsoft 365 (Graph)")).toBeInTheDocument();
    expect(within(home).getByText("client 00000000-0000-0000-0000-00000000f1x7, tenant common")).toBeInTheDocument();
    // The editor setting of M3, in a labelled field.
    await waitFor(() => expect(within(view).getByLabelText("Editor command")).toHaveAttribute("placeholder", "code --wait {path}"));
  });

  it("the editor field says when drafts open in the embedded terminal editor", async () => {
    const { user, view } = await openSettings();
    const field = await within(view).findByLabelText("Editor command");
    await user.type(field, "nvim{Enter}");
    await waitFor(() =>
      expect(field).toHaveAccessibleDescription(
        "Drafts and received messages (e) open in the embedded terminal editor; config.toml and the log open in nvim. {path} stands for the file.",
      ),
    );
  });

  it("the editor colours follow the app until set, and the choice round-trips through desktop.json", async () => {
    const { user, view } = await openSettings();
    const group = within(view).getByRole("group", { name: "Editor colours" });
    const app = within(group).getByRole("button", { name: "Follow the app" });
    const own = within(group).getByRole("button", { name: "The editor's own" });
    await waitFor(() => expect(app).toHaveAttribute("aria-pressed", "true"));
    expect(own).toHaveAttribute("aria-pressed", "false");
    await user.click(own);
    await waitFor(() => expect(mock.settings.get("editor_colors")).toBe("editor"));
    expect(own).toHaveAttribute("aria-pressed", "true");
    expect(callsOf("setting_set")).toContainEqual({ key: "editor_colors", value: "editor" });
    await user.click(app);
    await waitFor(() => expect(mock.settings.get("editor_colors")).toBe("app"));
    expect(app).toHaveAttribute("aria-pressed", "true");
  });

  it("a stored choice of the editor's own colours shows pressed on open", async () => {
    resetMock();
    mock.settings.set("editor_colors", "editor");
    const { view } = await openSettingsKeeping();
    const group = within(view).getByRole("group", { name: "Editor colours" });
    await waitFor(() => expect(within(group).getByRole("button", { name: "The editor's own" })).toHaveAttribute("aria-pressed", "true"));
    expect(within(group).getByRole("button", { name: "Follow the app" })).toHaveAttribute("aria-pressed", "false");
  });

  it("the terminal font is the app's until set, and a family and a size round-trip through desktop.json into the model", async () => {
    const { user, probe, view } = await openSettings();
    const form = within(view).getByRole("form", { name: "Terminal font" });
    const family = within(form).getByLabelText("Terminal font family");
    const size = within(form).getByLabelText("Terminal font size");
    expect(family).toHaveValue("");
    expect(size).toHaveValue("");
    expect(probe.state.terminalFont).toEqual({ family: null, size: null });
    await user.type(family, "JetBrainsMono Nerd Font Mono");
    await user.type(size, "16");
    await user.click(within(form).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(probe.state.terminalFont).toEqual({ family: "JetBrainsMono Nerd Font Mono", size: 16 }));
    expect(mock.settings.get("terminal_font_family")).toBe("JetBrainsMono Nerd Font Mono");
    expect(mock.settings.get("terminal_font_size")).toBe("16");
    await user.clear(family);
    await user.clear(size);
    await user.click(within(form).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(probe.state.terminalFont).toEqual({ family: null, size: null }));
    expect(mock.settings.has("terminal_font_family")).toBe(false);
    expect(mock.settings.has("terminal_font_size")).toBe(false);
  });

  it("a stored terminal font shows on open and reaches the model at startup", async () => {
    resetMock();
    mock.settings.set("terminal_font_family", "Iosevka Term");
    mock.settings.set("terminal_font_size", "13.5");
    const { probe, view } = await openSettingsKeeping();
    const form = within(view).getByRole("form", { name: "Terminal font" });
    await waitFor(() => expect(within(form).getByLabelText("Terminal font family")).toHaveValue("Iosevka Term"));
    expect(within(form).getByLabelText("Terminal font size")).toHaveValue("13.5");
    expect(probe.state.terminalFont).toEqual({ family: "Iosevka Term", size: 13.5 });
  });

  it("a terminal font the rules refuse says why and writes neither key", async () => {
    const { user, probe, view } = await openSettings();
    const form = within(view).getByRole("form", { name: "Terminal font" });
    await user.type(within(form).getByLabelText("Terminal font family"), "Fira Code");
    await user.type(within(form).getByLabelText("Terminal font size"), "64");
    await user.click(within(form).getByRole("button", { name: "Save" }));
    expect(await within(form).findByRole("alert")).toHaveTextContent(/from 8 to 32/);
    await user.clear(within(form).getByLabelText("Terminal font size"));
    await user.type(within(form).getByLabelText("Terminal font family"), ", serif");
    await user.click(within(form).getByRole("button", { name: "Save" }));
    await waitFor(() => expect(within(form).getByRole("alert")).toHaveTextContent(/letters, digits, spaces/));
    expect(callsOf("setting_set").filter((a) => String((a as { key?: string }).key).startsWith("terminal_font"))).toEqual([]);
    expect(probe.state.terminalFont).toEqual({ family: null, size: null });
  });

  it("an account naming the retired Microsoft OAuth2 over IMAP says how to switch and offers no sign-in", async () => {
    resetMock();
    mock.config.accounts.push({ ...mock.config.accounts[0], name: "office", auth_method: "oauth2", oauth2: null });
    const { view } = await openSettingsKeeping();
    const office = card(view, "office");
    expect(within(office).getByText("Microsoft OAuth2 over IMAP (retired)")).toBeInTheDocument();
    expect(within(office).getByText(RETIRED_OAUTH2_LINE)).toBeInTheDocument();
    expect(within(office).queryByRole("button", { name: "Sign in" })).toBeNull();
    expect(within(office).queryByRole("button", { name: /password/ })).toBeNull();
  });

  it("an EWS calendar account shows its Exchange login and room calendars, as a Graph card shows its app registration", async () => {
    resetMock();
    mock.config.accounts.push({
      ...mock.config.accounts[0],
      name: "tum",
      calendar_backend: "ews",
      ews: {
        endpoint: "https://mail.example.com/ews/exchange.asmx",
        username: "ab12cde",
        password_from: "imap",
        delegate_calendars: ["room-1@example.com", "room-2@example.com"],
      },
    });
    const { view } = await openSettingsKeeping();
    const tum = card(view, "tum");
    expect(within(tum).getByText("https://mail.example.com/ews/exchange.asmx as ab12cde, with the IMAP password")).toBeInTheDocument();
    expect(within(tum).getByText("room-1@example.com, room-2@example.com")).toBeInTheDocument();
    expect(within(card(view, "work")).queryByText(/ews\/exchange/)).toBeNull();
  });

  it("a CalDAV calendar account shows its CalDAV login, as an EWS card shows its Exchange login", async () => {
    resetMock();
    mock.config.accounts.push({
      ...mock.config.accounts[0],
      name: "assistant",
      calendar_backend: "caldav",
      ews: null,
      caldav: {
        url: "https://dav.example.com/",
        username: "assistant@example.com",
        password_from: "imap",
      },
    });
    const { view } = await openSettingsKeeping();
    const assistant = card(view, "assistant");
    expect(within(assistant).getByText("https://dav.example.com/ as assistant@example.com, with the IMAP password")).toBeInTheDocument();
    expect(within(card(view, "work")).queryByText(/dav\.example/)).toBeNull();
  });

  it("offers Sign in on the Graph card and Add account below them, both live", async () => {
    const { user, view } = await openSettings();
    const home = card(view, "home");
    const signIn = within(home).getByRole("button", { name: "Sign in" });
    expect(signIn).toBeEnabled();
    expect(within(home).queryByRole("button", { name: /password/ })).toBeNull();
    const work = card(view, "work");
    expect(within(work).queryByRole("button", { name: "Sign in" })).toBeNull();
    expect(within(work).getByRole("button", { name: "Set password" })).toBeEnabled();
    expect(within(work).getByRole("button", { name: "Set SMTP password" })).toBeEnabled();
    expect(within(work).getByRole("button", { name: "Set IMAP password" })).toBeEnabled();

    // Sign in opens the device-code dialog directly, on a started sign-in.
    await user.click(signIn);
    const dialog = await screen.findByRole("dialog", { name: "Sign in home" });
    await waitFor(() => expect(callsOf("config_oauth2_login")).toEqual([{ account: "home" }]));
    expect(within(dialog).getByRole("status")).toHaveTextContent("Asking the provider for a device code");
    await user.click(within(dialog).getByRole("button", { name: "Cancel sign-in" }));
    await waitFor(() => expect(within(dialog).getByRole("button", { name: "Close" })).toBeInTheDocument());
    await user.click(within(dialog).getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Sign in home" })).toBeNull());

    const add = within(view).getByRole("button", { name: "Add account" });
    expect(add).toBeEnabled();
    await user.click(add);
    expect(await screen.findByRole("dialog", { name: "Add account" })).toBeInTheDocument();
  });

  it("Open config.toml hands the daemon's file to the editor", async () => {
    const { user, view } = await openSettings();
    await user.click(within(view).getByRole("button", { name: "Open config.toml" }));
    await waitFor(() => expect(mock.editorOpens).toEqual([MOCK_CONFIG_PATH]));
  });

  it("coming back to the window after Open config.toml reloads each saved edit once, as Reload says it (PERSO-325)", async () => {
    const { user, probe, view } = await openSettings();
    const focusWindow = async () => {
      const asked = callsOf("config_reload_if_changed").length;
      act(() => void window.dispatchEvent(new Event("focus")));
      await waitFor(() => expect(callsOf("config_reload_if_changed")).toHaveLength(asked + 1));
    };
    const reloaded = "Configuration reloaded: no account changed";
    mock.configSaved = true;
    await focusWindow();
    expect(mock.configRevision).toBe(0);
    await user.click(within(view).getByRole("button", { name: "Open config.toml" }));
    await waitFor(() => expect(mock.editorOpens).toEqual([MOCK_CONFIG_PATH]));
    await focusWindow();
    expect(mock.configRevision).toBe(0);
    mock.configSaved = true;
    await focusWindow();
    await waitFor(() => expect(probe.state.notice).toBe(reloaded));
    await waitFor(() => expect(probe.state.config.data?.revision).toBe(1));
    await focusWindow();
    expect(mock.configRevision).toBe(1);
    expect(probe.state.activityLog.filter((e) => e.text === reloaded)).toHaveLength(1);
    mock.configInvalid = true;
    mock.configSaved = true;
    await focusWindow();
    await waitFor(() => expect(probe.state.notice).toBe(`config.toml was not reloaded: ${CONFIG_INVALID_MESSAGE}`));
    expect(await screen.findByRole("alert", { name: "Configuration problem" })).toBeInTheDocument();
  });

  it("Reload says what the swap did, logs it once, and reads the configuration again", async () => {
    const { user, probe, view } = await openSettings();
    await user.click(within(view).getByRole("button", { name: "Reload" }));
    await waitFor(() => expect(probe.state.notice).toBe("Configuration reloaded: no account changed"));
    expect(screen.getAllByText("Configuration reloaded: no account changed").length).toBeGreaterThan(0);
    expect(probe.state.activityLog.filter((e) => e.text === "Configuration reloaded: no account changed")).toHaveLength(1);
    await waitFor(() => expect(callsOf("config_get")).toHaveLength(2));
    await waitFor(() => expect(probe.state.config.data?.revision).toBe(1));
  });

  it("a refused reload raises the banner with its line, which opens config.toml and goes with the next good reload", async () => {
    const { user, probe, view } = await openSettings();
    mock.configInvalid = true;
    await user.click(within(view).getByRole("button", { name: "Reload" }));
    const banner = await screen.findByRole("alert", { name: "Configuration problem" });
    expect(banner).toHaveTextContent(`config.toml was refused (${MOCK_CONFIG_PATH}, line ${CONFIG_INVALID_AT}): ${CONFIG_INVALID_MESSAGE}`);
    await waitFor(() => expect(probe.state.notice).toBe(`config.toml was not reloaded: ${CONFIG_INVALID_MESSAGE}`));
    expect(probe.state.activityLog.filter((e) => e.level === "error")).toHaveLength(1);
    // The daemon kept what it served: nothing is read again.
    expect(callsOf("config_get")).toHaveLength(1);
    await user.click(within(banner).getByRole("button", { name: "Open config.toml" }));
    await waitFor(() => expect(mock.editorOpens).toEqual([MOCK_CONFIG_PATH]));
    // Another view keeps the banner: it is the window's, not the view's.
    await user.click(screen.getByRole("button", { name: /^Mail/ }));
    expect(screen.getByRole("alert", { name: "Configuration problem" })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /^Settings$/ }));
    mock.configInvalid = false;
    await user.click(await screen.findByRole("button", { name: "Reload" }));
    await waitFor(() => expect(screen.queryByRole("alert", { name: "Configuration problem" })).toBeNull());
  });

  it("an event from another client raises and clears the banner too", async () => {
    await openSettings();
    act(() => emitEnvelope("config.invalid", { path: MOCK_CONFIG_PATH, line: null, message: "retention: body_horizon_days is negative" }));
    const banner = await screen.findByRole("alert", { name: "Configuration problem" });
    expect(banner).toHaveTextContent(`config.toml was refused (${MOCK_CONFIG_PATH}): retention: body_horizon_days is negative`);
    act(() => emitEnvelope("config.changed", { added: [], updated: [], removed: [], config_revision: 1 }));
    await waitFor(() => expect(screen.queryByRole("alert", { name: "Configuration problem" })).toBeNull());
  });

  it("a daemon that started on a bad file says it serves no configuration, with no event seen", async () => {
    resetMock();
    simulateConfigAbsent();
    mock.configState = "invalid";
    setWidth(1400);
    render(
      <StoreProvider>
        <TooltipProvider>
          <AppShell />
        </TooltipProvider>
      </StoreProvider>,
    );
    const banner = await screen.findByRole("alert", { name: "Configuration problem" });
    expect(banner).toHaveTextContent(`config.toml did not load (${MOCK_CONFIG_PATH}); the daemon serves no configuration until a reload loads it`);
  });
});

describe("the conversation view switch", () => {
  it("shows each account's choice and flips it, stored with the prefs", async () => {
    const { user, probe, view } = await openSettings();
    // The tests start with the fixture accounts listed flat (src/test/setup.ts).
    const work = within(card(view, "work")).getByRole("switch", { name: "Conversation view" });
    const home = within(card(view, "home")).getByRole("switch", { name: "Conversation view" });
    expect(work).toHaveAttribute("aria-checked", "false");
    expect(home).toHaveAttribute("aria-checked", "false");
    await user.click(work);
    expect(work).toHaveAttribute("aria-checked", "true");
    expect(home).toHaveAttribute("aria-checked", "false");
    expect(probe.state.prefs.flatListAccounts).toEqual(["home"]);
    await waitFor(() => expect(JSON.parse(localStorage.getItem(PREFS_KEY) ?? "{}").flatListAccounts).toEqual(["home"]));
    await user.click(work);
    expect(work).toHaveAttribute("aria-checked", "false");
    expect(probe.state.prefs.flatListAccounts).toEqual(["home", "work"]);
  });
});

describe("the password dialog", () => {
  it("takes a masked, unremembered value in a labelled field, focused on open", async () => {
    const { user, view } = await openSettings();
    await user.click(within(card(view, "work")).getByRole("button", { name: "Set SMTP password" }));
    const dialog = await screen.findByRole("dialog", { name: "Set SMTP password" });
    expect(dialog).toHaveAccessibleDescription(/For work \(me@example.com\); stored in the encrypted-file secrets backend/);
    const field = within(dialog).getByLabelText("Password");
    expect(field).toHaveAttribute("type", "password");
    expect(field).toHaveAttribute("autocomplete", "off");
    await waitFor(() => expect(field).toHaveFocus());
    expect(within(dialog).getByRole("form", { name: "SMTP password for work" })).toBeInTheDocument();
    expect(within(dialog).getByRole("button", { name: "Store password" })).toBeDisabled();
  });

  it("stores the password, says so without the value, and keeps it nowhere in the model", async () => {
    const { user, probe, view } = await openSettings();
    await user.click(within(card(view, "work")).getByRole("button", { name: "Set IMAP password" }));
    const dialog = await screen.findByRole("dialog", { name: "Set IMAP password" });
    await user.type(within(dialog).getByLabelText("Password"), SECRET);
    expect(JSON.stringify(probe.state)).not.toContain(SECRET);
    await user.keyboard("{Enter}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Set IMAP password" })).toBeNull());
    // Recorded as fixture.rs records it: the value redacted, so the browser preview journals no password.
    expect(callsOf("config_set_password")).toEqual([{ account: "work", kind: "imap", value: REDACTED }]);
    expect(JSON.stringify(mock.calls)).not.toContain(SECRET);
    expect(mock.passwords).toEqual([{ account: "work", kind: "imap", value: REDACTED }]);
    expect(probe.state.notice).toBe("Stored the IMAP password for work");
    expect(JSON.stringify(probe.state)).not.toContain(SECRET);
    expect(document.body.innerHTML).not.toContain(SECRET);
    // Opened again, the field starts empty.
    await user.click(within(card(view, "work")).getByRole("button", { name: "Set IMAP password" }));
    const again = await screen.findByRole("dialog", { name: "Set IMAP password" });
    expect(within(again).getByLabelText("Password")).toHaveValue("");
  });

  // PERSO-297: one password for both logins is the default, as `mp config set-password` without a kind.
  it("stores one password as both the IMAP and the SMTP password by default", async () => {
    const { user, probe, view } = await openSettings();
    await user.click(within(card(view, "work")).getByRole("button", { name: "Set password" }));
    const dialog = await screen.findByRole("dialog", { name: "Set password" });
    expect(dialog).toHaveAccessibleDescription(/For work \(me@example.com\); one password for IMAP and SMTP, stored in the encrypted-file secrets backend/);
    await user.type(within(dialog).getByLabelText("Password"), SECRET);
    await user.keyboard("{Enter}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Set password" })).toBeNull());
    expect(callsOf("config_set_password")).toEqual([{ account: "work", kind: null, value: REDACTED }]);
    expect(mock.passwords).toEqual([{ account: "work", kind: null, value: REDACTED }]);
    expect(probe.state.notice).toBe("Stored the IMAP and SMTP password for work");
    expect(JSON.stringify(probe.state)).not.toContain(SECRET);
  });

  it("says whether each password and token is stored, and reads it again once a password is stored", async () => {
    // With no account check up, nothing but Settings reads them (PERSO-296).
    resetMock();
    mock.bootstrap.snapshot.diagnostics = [];
    const { user, view } = await openSettingsKeeping();
    const work = card(view, "work");
    const field = (c: HTMLElement, label: string) => within(c).getByText(label).nextElementSibling;
    await waitFor(() => expect(field(work, "SMTP password")).toHaveTextContent("not set"));
    expect(field(work, "IMAP password")).toHaveTextContent("not set");
    const home = card(view, "home");
    expect(within(home).queryByText("SMTP password")).toBeNull();
    expect(field(home, "Token")).toHaveTextContent("signed in");
    expect(within(home).queryByText("Calendar")).toBeNull();
    expect(callsOf("account_credentials")).toHaveLength(1);

    await user.click(within(work).getByRole("button", { name: "Set SMTP password" }));
    const dialog = await screen.findByRole("dialog", { name: "Set SMTP password" });
    await user.type(within(dialog).getByLabelText("Password"), SECRET);
    await user.keyboard("{Enter}");
    await waitFor(() => expect(field(card(view, "work"), "SMTP password")).toHaveTextContent("stored"));
    expect(field(card(view, "work"), "IMAP password")).toHaveTextContent("uses the SMTP password");
    expect(callsOf("account_credentials")).toHaveLength(2);
  });

  it("asks for a new sign-in when the token lacks the calendar scope", () => {
    const graph = { account: "home", auth_method: "graph", smtp_password: null, imap_password: null, shared_password: null, token: "valid" as const, rejected_logins: [] };
    expect(calendarScopeLine({ ...graph, missing_scopes: ["Calendars.ReadWrite"] })).toBe("needs a new sign-in to grant calendar access");
    expect(calendarScopeLine({ ...graph, missing_scopes: [] })).toBeNull();
    expect(calendarScopeLine(undefined)).toBeNull();
  });

  it("a store that answers after the dialog closed leaves the overlay opened since alone", async () => {
    const { user, probe, view } = await openSettings();
    let release = () => {};
    mock.gates.set("config_set_password", new Promise<void>((r) => (release = r)));
    await user.click(within(card(view, "work")).getByRole("button", { name: "Set SMTP password" }));
    const dialog = await screen.findByRole("dialog", { name: "Set SMTP password" });
    await user.type(within(dialog).getByLabelText("Password"), SECRET);
    await user.keyboard("{Enter}");
    await waitFor(() => expect(callsOf("config_set_password")).toHaveLength(1));
    await user.click(within(dialog).getByRole("button", { name: "Cancel" }));
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Set SMTP password" })).toBeNull());
    await user.click(screen.getByRole("button", { name: "Activity log, key s l" }));
    await screen.findByRole("dialog", { name: "Activity log" });
    await act(async () => release());
    await waitFor(() => expect(probe.state.notice).toBe("Stored the SMTP password for work"));
    expect(probe.state.overlay).toBe("activity");
    expect(screen.getByRole("dialog", { name: "Activity log" })).toBeInTheDocument();
  });

  it("clears the value when it closes, and shows a refusal with the field empty for a retry", async () => {
    const { user, probe, view } = await openSettings();
    await user.click(within(card(view, "work")).getByRole("button", { name: "Set SMTP password" }));
    let dialog = await screen.findByRole("dialog", { name: "Set SMTP password" });
    await user.type(within(dialog).getByLabelText("Password"), SECRET);
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "Set SMTP password" })).toBeNull());
    expect(document.body.innerHTML).not.toContain(SECRET);
    expect(probe.state.passwordDialog).toBeNull();

    mock.failing.set("config_set_password", { kind: "internal", message: "storing the smtp password of work: the keyring is locked" });
    await user.click(within(card(view, "work")).getByRole("button", { name: "Set SMTP password" }));
    dialog = await screen.findByRole("dialog", { name: "Set SMTP password" });
    const field = within(dialog).getByLabelText("Password");
    expect(field).toHaveValue("");
    await user.type(field, SECRET);
    await user.click(within(dialog).getByRole("button", { name: "Store password" }));
    await waitFor(() => expect(within(dialog).getByRole("alert")).toHaveTextContent("the keyring is locked"));
    expect(field).toHaveValue("");
    await waitFor(() => expect(field).toHaveFocus());
    expect(JSON.stringify(probe.state)).not.toContain(SECRET);
  });
});
