import { act, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { emitEnvelope, emitMenu, fixtures, mock } from "@/test/tauri-mock";
import { VIEW_KEYS } from "@/keymap/viewKeys";
import {
  BY_ACTION,
  bindingFor,
  DESKTOP_KEYS,
  GUI_ENTRIES,
  paletteEntries,
  SECTION_OVERRIDES,
  SECTIONS,
  type ActionId,
} from "@/keymap/catalog";
import { LINE_PX } from "@/keymap/useKeymap";
import { HALF_PAGE } from "@/app/actions";

function lastRow(list: HTMLElement): HTMLElement {
  const rows = within(list).getAllByRole("option");
  return rows[rows.length - 1];
}

function selectedSubject(): string | null {
  const row = document.querySelector('[role="option"][aria-selected="true"]');
  return row?.getAttribute("aria-label") ?? null;
}

describe("the catalog against the generated KEYMAP", () => {
  // A label with no row binds nothing, silently: the row a stale keymap.json
  // lacks, or a TUI description reworded without the catalog.
  it("names only descriptions that keymap.json has, in the section an override names", () => {
    const all = new Set(SECTIONS.flatMap((s) => s.bindings.map((b) => b.action)));
    expect(Object.keys(BY_ACTION).filter((label) => !all.has(label))).toEqual([]);
    expect(Object.keys(DESKTOP_KEYS).filter((label) => !all.has(label))).toEqual([]);
    const missing = Object.entries(SECTION_OVERRIDES).flatMap(([title, rows]) => {
      const section = SECTIONS.find((s) => s.title === title);
      return Object.keys(rows)
        .filter((label) => !section?.bindings.some((b) => b.action === label))
        .map((label) => `${title}: ${label}`);
    });
    expect(missing).toEqual([]);
  });
});

describe("keyboard routing", () => {
  it("ff opens the Server Search form, the TUI's Search all mail, and the help and palette name it", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("ff");
    expect(await screen.findByRole("dialog", { name: "Server Search" })).toBeInTheDocument();
    // While the form is open its fields own the keys: `j` is a letter, not a move.
    const before = selectedSubject();
    await waitFor(() => expect(screen.getByRole("textbox", { name: "From" })).toHaveFocus());
    await user.keyboard("j");
    expect(screen.getByRole("textbox", { name: "From" })).toHaveValue("j");
    expect(selectedSubject()).toBe(before);

    const all = paletteEntries();
    expect(all.find((e) => e.label === "Search all mail (sender, subject, body)")).toMatchObject({ keys: ["ff"], id: "open_server_search" });
    expect(bindingFor("SERVER SEARCH", "Close overlay")).toEqual({ badge: "key" });
    expect(GUI_ENTRIES.filter((e) => e.label.startsWith("Server Search form")).map((e) => e.keys)).toEqual([
      ["Tab", "Shift+Tab"],
      ["Space"],
      ["Enter"],
      ["Esc"],
    ]);
    expect(GUI_ENTRIES.find((e) => e.id === "search_local")?.keys).toEqual(["Cmd+Enter"]);
    expect(GUI_ENTRIES.find((e) => e.id === "search_server")?.keys).toEqual(["Shift+Enter"]);
  });

  it("j and k move the selection in the list and the reader follows", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    expect(selectedSubject()).toMatch(/Quarterly ledger review/);
    await user.keyboard("j");
    expect(selectedSubject()).toMatch(/Angebot Dachsanierung/);
    await user.keyboard("k");
    expect(selectedSubject()).toMatch(/Quarterly ledger review/);
    const reader = screen.getByRole("complementary", { name: "Reader" });
    expect(await within(reader).findByRole("heading", { name: "Quarterly ledger review" })).toBeInTheDocument();
    // The body follows on its own pace after a burst (bodyPace), not with the headers.
    expect(await within(reader).findByTitle("Message body: Quarterly ledger review")).toHaveAttribute(
      "src",
      "mpmsg://localhost/work/1001",
    );
  });

  it("Tab and Shift+Tab cycle focus through sidebar, list and reader", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    const pane = () => document.activeElement?.closest("[data-pane]")?.getAttribute("data-pane");
    expect(pane()).toBe("list");
    await user.keyboard("{Tab}");
    expect(pane()).toBe("reader");
    await user.keyboard("{Tab}");
    expect(pane()).toBe("sidebar");
    await user.keyboard("{Tab}");
    expect(pane()).toBe("list");
    await user.keyboard("{Shift>}{Tab}{/Shift}");
    expect(pane()).toBe("sidebar");
  });

  it("marks the pane holding the focus with data-focused, and gr or the palette's Go to reader focus the reader", async () => {
    const { user } = renderApp();
    await shellReady();
    const pane = () => document.activeElement?.closest("[data-pane]")?.getAttribute("data-pane");
    const marked = () => [...document.querySelectorAll('[data-pane][data-focused="true"]')].map((e) => e.getAttribute("data-pane"));
    expect(marked()).toEqual(["list"]);
    await user.keyboard("gm");
    expect(marked()).toEqual(["sidebar"]);
    await user.keyboard("gr");
    expect(marked()).toEqual(["reader"]);
    expect(pane()).toBe("reader");
    await user.keyboard("{Tab}");
    expect(marked()).toEqual(["sidebar"]);
    await user.keyboard(":");
    await user.keyboard("Go to reader");
    await user.keyboard("{Enter}");
    await waitFor(() => expect(marked()).toEqual(["reader"]));
    // Outside Mail there is no reader to mark, and the view's region takes the list's mark.
    await user.keyboard(" c");
    await screen.findByRole("region", { name: "Contacts" });
    expect(marked()).toEqual(["list"]);
  });

  it("gl focuses the message list from the sidebar and the reader, as the TUI's gl", async () => {
    const { user } = renderApp();
    await shellReady();
    const marked = () => [...document.querySelectorAll('[data-pane][data-focused="true"]')].map((e) => e.getAttribute("data-pane"));
    await user.keyboard("gm");
    expect(marked()).toEqual(["sidebar"]);
    await user.keyboard("gl");
    expect(marked()).toEqual(["list"]);
    await user.keyboard("gr");
    expect(marked()).toEqual(["reader"]);
    await user.keyboard("gl");
    expect(marked()).toEqual(["list"]);
    expect(document.activeElement?.closest("[data-pane]")?.getAttribute("data-pane")).toBe("list");
  });

  it("the sidebar cursor moves with j and Enter opens the mailbox", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("gm");
    await user.keyboard("jj");
    await user.keyboard("{Enter}");
    expect(await screen.findByRole("heading", { name: "Sent" })).toBeInTheDocument();
    expect(await screen.findByRole("listbox", { name: "Sent messages" })).toBeInTheDocument();
  });

  it("digits jump to a mailbox of the selected account", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("4");
    expect(await screen.findByRole("listbox", { name: "Archive messages" })).toBeInTheDocument();
  });

  it(":, Ctrl+p and Cmd+p open the palette, ? the key help", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard(":");
    expect(await screen.findByRole("dialog", { name: "Command palette" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.keyboard("{Control>}p{/Control}");
    expect(await screen.findByRole("dialog", { name: "Command palette" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await user.keyboard("{Meta>}p{/Meta}");
    expect(await screen.findByRole("dialog", { name: "Command palette" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    // Cmd+Shift+P is not the palette's.
    await user.keyboard("{Meta>}{Shift>}P{/Shift}{/Meta}");
    expect(screen.queryByRole("dialog", { name: "Command palette" })).toBeNull();
    await user.keyboard("?");
    expect(await screen.findByRole("dialog", { name: "Keys" })).toBeInTheDocument();
  });

  it("ignores keys while a text field has focus, except Escape", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("/");
    const input = screen.getByRole("searchbox", { name: /Filter this list/ });
    expect(input).toHaveFocus();
    await user.keyboard("j:");
    expect(selectedSubject()).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(input).toHaveValue("j:");
    // The palette's Ctrl+p and Cmd+p stay the field's, as `:` does.
    await user.keyboard("{Control>}p{/Control}{Meta>}p{/Meta}");
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(input).toHaveFocus();
    await user.keyboard("{Escape}");
    expect(input).not.toHaveFocus();
  });

  it("z zooms the focused list pane, hiding the reader", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("z");
    expect(screen.queryByRole("complementary", { name: "Reader" })).toBeNull();
    await user.keyboard("z");
    expect(screen.getByRole("complementary", { name: "Reader" })).toBeInTheDocument();
  });

  it("a native menu item runs the same action as its key", async () => {
    renderApp();
    await shellReady();
    emitMenu("key_help");
    expect(await screen.findByRole("dialog", { name: "Keys" })).toBeInTheDocument();
  });

  it("a key for a later milestone says so instead of doing nothing", async () => {
    const { user } = renderApp();
    await shellReady();
    // `gt`, the TUI's jump to date, which the desktop client does not have yet.
    await user.keyboard("gt");
    expect(await screen.findByText(/Jump to date \(e\.g\. last week\) arrives in the next M1 unit/)).toBeInTheDocument();
  });
});

const callsOf = (cmd: string) => mock.calls.filter((c) => c.cmd === cmd).map((c) => c.args);
const marked = () =>
  [...document.querySelectorAll('[role="option"][aria-selected="true"]')].map((e) => Number(e.getAttribute("data-row-id")));

/** The seeded hold fires, so `U` has nothing left to cancel. */
function fireSeededHold() {
  act(() => emitEnvelope("send.hold_fired", { ...fixtures.bootstrap.snapshot.holds[0], remaining_secs: 0 }));
}

describe("mutation keys (the TUI's)", () => {
  it("a asks first, and y archives the cursor row", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("a");
    const dialog = await screen.findByRole("dialog", { name: "Archive this email?" });
    expect(dialog).toHaveTextContent("Quarterly ledger review");
    expect(callsOf("message_archive")).toEqual([]);
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("message_archive")).toEqual([{ account: "work", row_ids: [1001] }]));
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("n cancels the confirmation and nothing is called", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("d");
    expect(await screen.findByRole("dialog", { name: "Delete this email?" })).toBeInTheDocument();
    await user.keyboard("n");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(callsOf("message_delete")).toEqual([]);
  });

  it("v marks and steps, and d with Enter deletes the marked rows in list order", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("vv");
    expect(marked()).toEqual([1001, 1002]);
    await user.keyboard("d");
    expect(await screen.findByRole("dialog", { name: "Delete 2 emails?" })).toBeInTheDocument();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(callsOf("message_delete")).toEqual([{ account: "work", row_ids: [1001, 1002] }]));
  });

  it("* flags the cursor row and unflags a flagged one", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j*");
    await waitFor(() => expect(callsOf("message_set_flag")).toEqual([{ account: "work", row_ids: [1001], flagged: true }]));
    await user.keyboard("jjj*");
    await waitFor(() => expect(callsOf("message_set_flag")[1]).toEqual({ account: "work", row_ids: [1004], flagged: false }));
  });

  it("over marks, * flags them all when any is unflagged, and the marks clear", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("jjjvj");
    // 1003 is unflagged, 1004 flagged: flagging wins.
    await user.keyboard("{ArrowUp}{ArrowUp}");
    expect(marked()).toEqual([1003]);
    await user.keyboard("jvk");
    expect(marked()).toEqual([1003, 1004]);
    await user.keyboard("*");
    await waitFor(() => expect(callsOf("message_set_flag")).toEqual([{ account: "work", row_ids: [1003, 1004], flagged: true }]));
    expect(screen.queryByText(/marked/)).toBeNull();
  });

  it("U cancels a held send while one counts down, and u stays toggle read (PERSO-447)", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("u");
    await waitFor(() => expect(callsOf("message_set_read")).toEqual([{ account: "work", row_ids: [1001], read: false }]));
    expect(callsOf("send_cancel_hold")).toEqual([]);
    await user.keyboard("U");
    await waitFor(() => expect(callsOf("send_cancel_hold")).toEqual([{ operation_id: "fixture-hold-seed" }]));
    expect(callsOf("message_set_read")).toHaveLength(1);
  });

  it("u toggles read and U cancels nothing once the hold has fired", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    fireSeededHold();
    await user.keyboard("U");
    await user.keyboard("u");
    await waitFor(() => expect(callsOf("message_set_read")).toEqual([{ account: "work", row_ids: [1001], read: false }]));
    expect(callsOf("send_cancel_hold")).toEqual([]);
  });

  it("X dismisses the newest notice, one per press", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j*");
    const area = screen.getByRole("region", { name: "Activity" });
    expect(await within(area).findByText("Flagged 1 message")).toBeInTheDocument();
    mock.failing.set("sync_trigger", { kind: "internal", message: "no route" });
    await user.keyboard("ss");
    expect(await within(area).findByRole("alert")).toHaveTextContent("Sync of work did not start: no route");
    await user.keyboard("X");
    expect(within(area).queryByRole("alert")).toBeNull();
    expect(within(area).getByText("Flagged 1 message")).toBeInTheDocument();
    await user.keyboard("X");
    expect(within(area).queryByText("Flagged 1 message")).toBeNull();
    // Nothing left: X is a no-op, and the held send stays.
    await user.keyboard("X");
    expect(within(area).getByRole("group", { name: /^Held send: / })).toBeInTheDocument();
  });

  it("M opens the mailbox picker, typing filters it and Enter moves", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("jj");
    await user.keyboard("M");
    const picker = await screen.findByRole("dialog", { name: "Move the message to" });
    await user.keyboard("arch");
    await waitFor(() =>
      expect([...picker.querySelectorAll("[data-testid='move-destination']")].map((e) => e.getAttribute("data-slug"))).toEqual(["archive"]),
    );
    await user.keyboard("{Enter}");
    await waitFor(() =>
      expect(callsOf("message_move")).toEqual([{ account: "work", row_ids: [1002], destination: "archive" }]),
    );
  });

  it("Ctrl+a marks every row, and Escape clears the marks before the selection", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("{Control>}a{/Control}");
    expect(marked()).toHaveLength(8);
    await user.keyboard("{Escape}");
    expect(marked()).toEqual([1001]);
    await user.keyboard("{Escape}");
    expect(marked()).toEqual([]);
  });

  it("d on a draft discards it after the confirmation", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("2");
    await screen.findByRole("listbox", { name: "Drafts messages" });
    await user.keyboard("d");
    expect(await screen.findByRole("dialog", { name: "Delete this email?" })).toBeInTheDocument();
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("draft_discard")).toEqual([{ account: "work", ids: ["angebot-antwort"] }]));
    expect(callsOf("message_delete")).toEqual([]);
  });

  it("d on a draft that does not parse discards it by its stem after the confirmation", async () => {
    // The listing names a skipped file by its stem, and draft.discard takes
    // that stem as the id, as the approve path does.
    const { user } = renderApp();
    await shellReady();
    mock.drafts.work.skipped = [{ path: "/fixture/work/drafts/broken.md", error: "line 2: mapping values are not allowed here" }];
    await user.keyboard("2");
    const list = await screen.findByRole("listbox", { name: "Drafts messages" });
    await waitFor(() => expect(lastRow(list)).toHaveAccessibleName(/broken/));
    await user.keyboard("G");
    await user.keyboard("d");
    expect(await screen.findByRole("dialog", { name: "Delete this email?" })).toBeInTheDocument();
    expect(screen.queryByText(/by hand/)).toBeNull();
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("draft_discard")).toEqual([{ account: "work", ids: ["broken"] }]));
    expect(callsOf("message_delete")).toEqual([]);

    // Marked with drafts that parse, the batch confirms once and discards
    // the skipped files by their stems beside the drafts that parse.
    mock.drafts.work.skipped = [
      { path: "/fixture/work/drafts/broken.md", error: "line 2: mapping values are not allowed here" },
      { path: "/fixture/work/drafts/torn.md", error: "line 1: did not find expected key" },
    ];
    act(() => emitEnvelope("draft.invalid", { account: "work", id: "torn", path: "/fixture/work/drafts/torn.md", diagnostics: [] }));
    await waitFor(() => expect(lastRow(list)).toHaveAccessibleName(/torn/));
    await user.keyboard("{Control>}a{/Control}");
    await user.keyboard("d");
    expect(await screen.findByRole("dialog", { name: /^Delete \d+ emails\?$/ })).toBeInTheDocument();
    expect(screen.queryByText(/by hand/)).toBeNull();
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("draft_discard")).toHaveLength(2));
    expect(callsOf("draft_discard")[1]).toEqual({ account: "work", ids: expect.arrayContaining(["broken", "torn"]) });
  });

  it("ss and sS start a quick and a full sync of the selected account", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("ss");
    await user.keyboard("sS");
    await waitFor(() =>
      expect(callsOf("sync_trigger")).toEqual([
        { account: "work", mode: "quick" },
        { account: "work", mode: "full" },
      ]),
    );
  });

  it("the message keys do nothing from the sidebar, as the TUI's", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("gm");
    await user.keyboard("*");
    expect(callsOf("message_set_flag")).toEqual([]);
  });
});

/** A server-only hit, as `message.server_hit` carries it. */
function serverOnlyHit(subject: string) {
  return {
    account: "work",
    mailbox: "Archive",
    message_id: "<server-only@fixture.example>",
    row_id: null,
    selector: null,
    from: "Old Friend <old@example.com>",
    to: "me@example.com",
    cc: "cc@example.com",
    reply_to: "reply@example.com",
    bcc: null,
    subject,
    date_display: "Mon, 3 Mar 2025 09:00:00 +0100",
    date_sort: "2025-03-03T08:00:00",
    flags: { seen: true, answered: false, forwarded: false, flagged: false },
    has_attachments: false,
    is_invite: false,
    body_text: "The old thread.",
    html_body: null,
  };
}

async function drafts(user: ReturnType<typeof renderApp>["user"]) {
  await user.keyboard("2");
  await screen.findByRole("listbox", { name: "Drafts messages" });
}

describe("compose keys (the TUI's)", () => {
  it("cn opens the new-draft wizard for the shown account", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("cn");
    expect(await screen.findByRole("dialog", { name: "New draft" })).toBeInTheDocument();
    await waitFor(() => expect(callsOf("signature_list")).toEqual([{ account: "work" }]));
  });

  it("r and cr reply to the cursor row and open the draft in the editor, ca replies to all", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("r");
    await waitFor(() => expect(mock.editorOpens).toEqual(["/fixture/work/drafts/fixture-draft-1.md"]));
    await user.keyboard("cr");
    await user.keyboard("ca");
    await waitFor(() =>
      expect(callsOf("draft_reply")).toEqual([
        { account: "work", row_id: 1001, all: false, headers: null },
        { account: "work", row_id: 1001, all: false, headers: null },
        { account: "work", row_id: 1001, all: true, headers: null },
      ]),
    );
    await waitFor(() => expect(mock.editorOpens).toHaveLength(3));
    expect(callsOf("draft_create")).toEqual([]);
  });

  it("cf on a stored message asks for the recipients first, with the forward's subject", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("jj");
    await user.keyboard("cf");
    const dialog = await screen.findByRole("dialog", { name: "Forward" });
    expect(within(dialog).getByLabelText("Subject")).toHaveValue("FW: Angebot Dachsanierung");
    expect(callsOf("draft_forward")).toEqual([]);
    await waitFor(() => expect(within(dialog).getByLabelText("To")).toHaveFocus());
    // Completion off: the test types a recipient and is not about it.
    mock.failing.set("contact_search", new Error("off"));
    await user.keyboard("kim@example.com{Control>}{Enter}{/Control}");
    await waitFor(() => expect(callsOf("draft_forward")).toHaveLength(1));
    expect(callsOf("draft_forward")[0]).toMatchObject({
      account: "work",
      source: { kind: "row", row_id: 1002 },
      headers: { to: "kim@example.com", cc: "", bcc: "", subject: "FW: Angebot Dachsanierung" },
    });
    await waitFor(() => expect(mock.editorOpens).toHaveLength(1));
  });

  it("cF forwards as attachment through the same wizard, draft_forward with as_attachment (PERSO-174)", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("jj");
    await user.keyboard("cF");
    const dialog = await screen.findByRole("dialog", { name: "Forward as attachment" });
    expect(within(dialog).getByLabelText("Subject")).toHaveValue("FW: Angebot Dachsanierung");
    await waitFor(() => expect(within(dialog).getByLabelText("To")).toHaveFocus());
    mock.failing.set("contact_search", new Error("off"));
    await user.keyboard("kim@example.com{Control>}{Enter}{/Control}");
    await waitFor(() => expect(callsOf("draft_forward")).toHaveLength(1));
    expect(callsOf("draft_forward")[0]).toMatchObject({
      account: "work",
      source: { kind: "row", row_id: 1002 },
      as_attachment: true,
      headers: { to: "kim@example.com", cc: "", bcc: "", subject: "FW: Angebot Dachsanierung" },
    });
    await waitFor(() => expect(mock.editorOpens).toHaveLength(1));
  });

  it("on a server-only hit, e, to and ts read the server's copy through the hit's address, with no fetch first (PERSO-155)", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.click(screen.getByRole("searchbox", { name: /Filter this list/ }));
    await user.keyboard("thread{Shift>}{Enter}{/Shift}");
    await waitFor(() => expect(callsOf("search_server_start")).toHaveLength(1));
    act(() => emitEnvelope("message.server_hit", { operation_id: "op-1", hit: serverOnlyHit("The old thread") }));
    await user.click(await screen.findByRole("option", { name: /The old thread/ }));
    const source = { kind: "hit", mailbox: "Archive", message_id: "<server-only@fixture.example>" };
    await user.keyboard("e");
    await waitFor(() => expect(callsOf("message_markdown_open")).toEqual([{ account: "work", source }]));
    await waitFor(() => expect(mock.editorOpens).toHaveLength(1));

    // One part opens at once, as a row's single attachment does.
    await user.keyboard("to");
    await waitFor(() => expect(callsOf("attachment_open")).toEqual([{ account: "work", source, part: 0 }]));
    expect(callsOf("message_attachments")).toEqual([{ account: "work", source }]);

    await user.keyboard("ts");
    const dialog = await screen.findByRole("dialog", { name: "Save attachment" });
    await waitFor(() => expect(within(dialog).getByRole("textbox", { name: "Directory" })).toHaveFocus());
    await user.keyboard("{Enter}");
    await waitFor(() =>
      expect(callsOf("attachment_save")).toEqual([{ account: "work", source, parts: [0], dest_dir: "~/Downloads" }]),
    );
    expect(callsOf("message_fetch")).toEqual([]);
  });

  it("B on a server-only hit says to fetch it first, as the TUI does, and opens no chooser", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.click(screen.getByRole("searchbox", { name: /Filter this list/ }));
    await user.keyboard("thread{Shift>}{Enter}{/Shift}");
    await waitFor(() => expect(callsOf("search_server_start")).toHaveLength(1));
    act(() => emitEnvelope("message.server_hit", { operation_id: "op-1", hit: serverOnlyHit("The old thread") }));
    await user.click(await screen.findByRole("option", { name: /The old thread/ }));
    await user.keyboard("B");
    expect(await screen.findByText("Not in the local store; press F to fetch it first")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("on a server-only hit, r and ca build the draft from the hit's own headers, and cf and cF ask for the recipients first (PERSO-155)", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.click(screen.getByRole("searchbox", { name: /Filter this list/ }));
    await user.keyboard("thread{Shift>}{Enter}{/Shift}");
    await waitFor(() => expect(callsOf("search_server_start")).toHaveLength(1));
    act(() => emitEnvelope("message.server_hit", { operation_id: "op-1", hit: serverOnlyHit("The old thread") }));
    const hit = await screen.findByRole("option", { name: /The old thread/ });
    await user.click(hit);
    expect(hit).toHaveAttribute("aria-selected", "true");
    const reader = screen.getByRole("complementary", { name: "Reader" });
    expect(await within(reader).findByText(/This message is on the server only/)).toBeInTheDocument();
    await user.keyboard("r");
    await user.keyboard("ca");
    const message = {
      from: "Old Friend <old@example.com>",
      to: "me@example.com",
      cc: "cc@example.com",
      reply_to: "reply@example.com",
      subject: "The old thread",
      message_id: "<server-only@fixture.example>",
      date_display: "Mon, 3 Mar 2025 09:00:00 +0100",
      body_text: "The old thread.",
      html_body: null,
    };
    await waitFor(() =>
      expect(callsOf("draft_from_message")).toEqual([
        { account: "work", kind: "reply", message },
        { account: "work", kind: "reply_all", message },
      ]),
    );
    expect(callsOf("draft_reply")).toEqual([]);
    await waitFor(() => expect(mock.editorOpens).toHaveLength(2));

    // A forward asks for the recipients first, as a stored message's does,
    // and the daemon builds it from the server's copy.
    const source = { kind: "hit", mailbox: "Archive", message_id: "<server-only@fixture.example>" };
    mock.failing.set("contact_search", new Error("off"));
    for (const [keys, name, attached] of [
      ["cf", "Forward", false],
      ["cF", "Forward as attachment", true],
    ] as const) {
      await user.keyboard(keys);
      const dialog = await screen.findByRole("dialog", { name });
      expect(within(dialog).getByLabelText("Subject")).toHaveValue("FW: The old thread");
      await waitFor(() => expect(within(dialog).getByLabelText("To")).toHaveFocus());
      await user.keyboard("kim@example.com{Control>}{Enter}{/Control}");
      await waitFor(() => expect(screen.queryByRole("dialog", { name })).toBeNull());
      expect(callsOf("draft_forward").slice(-1)[0]).toMatchObject({
        account: "work",
        source,
        headers: { to: "kim@example.com", cc: "", bcc: "", subject: "FW: The old thread" },
        ...(attached ? { as_attachment: true } : {}),
      });
    }
    expect(callsOf("draft_from_message")).toHaveLength(2);
    await waitFor(() => expect(mock.editorOpens).toHaveLength(4));
  });

  it("te on a server-only hit exports the server's .eml through message_export's hit source, without a fetch (PERSO-174)", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.click(screen.getByRole("searchbox", { name: /Filter this list/ }));
    await user.keyboard("thread{Shift>}{Enter}{/Shift}");
    await waitFor(() => expect(callsOf("search_server_start")).toHaveLength(1));
    act(() => emitEnvelope("message.server_hit", { operation_id: "op-1", hit: serverOnlyHit("The old thread") }));
    await user.click(await screen.findByRole("option", { name: /The old thread/ }));
    await user.keyboard("te");
    const dialog = await screen.findByRole("dialog", { name: "Export message" });
    await waitFor(() => expect(within(dialog).getByRole("textbox", { name: "Directory" })).toHaveFocus());
    await user.keyboard("{Enter}");
    const source = { kind: "hit", mailbox: "Archive", message_id: "<server-only@fixture.example>" };
    await waitFor(() => expect(callsOf("message_export")).toEqual([{ account: "work", source, dest_dir: "~/Downloads" }]));
    expect(callsOf("message_fetch")).toEqual([]);
    expect(await screen.findByText("Exported 2025-03-03_Server-only match.eml to ~/Downloads")).toBeInTheDocument();

    // The hit's own toolbar has both, as the open message's does.
    const toolbar = within(screen.getByRole("complementary", { name: "Reader" })).getByRole("toolbar", { name: "Message actions" });
    await user.click(within(toolbar).getByRole("button", { name: "Export .eml" }));
    const again = await screen.findByRole("dialog", { name: "Export message" });
    await user.click(within(again).getByRole("button", { name: "Export" }));
    await waitFor(() => expect(callsOf("message_export")).toHaveLength(2));
    await user.click(within(toolbar).getByRole("button", { name: "Forward as attachment" }));
    expect(await screen.findByRole("dialog", { name: "Forward as attachment" })).toBeInTheDocument();
  });

  it("e on a message opens its Markdown rendition in the editor and Enter focuses the reader; on a draft e edits it (PERSO-92)", async () => {
    // The mock's editor is the probed `code --wait`, a GUI editor: the external
    // route, as for a draft. A terminal editor's embedded route is in
    // components/compose/embedded.test.tsx.
    const { user } = renderApp();
    await shellReady();
    const pane = () => document.activeElement?.closest("[data-pane]")?.getAttribute("data-pane");
    await user.keyboard("j");
    await user.keyboard("e");
    await waitFor(() => expect(callsOf("message_markdown_open")).toHaveLength(1));
    const [opened] = callsOf("message_markdown_open");
    expect(opened).toMatchObject({ account: "work" });
    await waitFor(() =>
      expect(mock.editorOpens).toEqual([`/fixture/runtime/handles/h-${mock.nextHandle - 1}/message-${(opened?.source as { row_id: number } | undefined)?.row_id}.md`]),
    );
    expect(await screen.findByText(/^Opened the message read-only in code --wait/)).toBeInTheDocument();
    // The list keeps the focus: `e` hands the message to the editor, not to the reader.
    expect(pane()).toBe("list");
    expect(callsOf("draft_path")).toEqual([]);
    expect(callsOf("message_markdown_path")).toEqual([]);

    await user.keyboard("{Enter}");
    await waitFor(() => expect(pane()).toBe("reader"));
    expect(callsOf("message_markdown_open")).toHaveLength(1);

    await user.keyboard("{Escape}");
    await drafts(user);
    mock.editorOpens = [];
    await user.keyboard("e");
    await waitFor(() => expect(mock.editorOpens).toEqual(["/fixture/work/drafts/angebot-antwort.md"]));
    expect(callsOf("draft_path")).toEqual([{ account: "work", id: "angebot-antwort" }]);
  });

  it("y on a draft copies its file path, and on a message its mp:// selector (PERSO-100)", async () => {
    const { user } = renderApp();
    await shellReady();
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    try {
      await user.keyboard("j");
      await user.keyboard("y");
      expect(writeText).toHaveBeenLastCalledWith("mp://work/inbox/quarterly-ledger-review-1001@fixture.example");

      await drafts(user);
      await user.keyboard("y");
      expect(writeText).toHaveBeenLastCalledWith("/fixture/work/drafts/angebot-antwort.md");
      expect(await screen.findByText("Copied /fixture/work/drafts/angebot-antwort.md")).toBeInTheDocument();
      await user.keyboard("j");
      await user.keyboard("y");
      expect(writeText).toHaveBeenLastCalledWith("/fixture/work/drafts/offsite-note.md");
      expect(writeText).toHaveBeenCalledTimes(3);
      expect(callsOf("draft_path")).toEqual([]);
    } finally {
      Object.defineProperty(navigator, "clipboard", { configurable: true, value: undefined });
    }
  });

  it("ce, cA and cD act in Drafts only, and say so elsewhere", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("cA");
    expect(await screen.findByText("Approve (c A) is only available in Drafts")).toBeInTheDocument();
    await user.keyboard("ce");
    expect(await screen.findByText("Edit recipients (c e) is only available in Drafts")).toBeInTheDocument();
    expect(callsOf("draft_approve")).toEqual([]);
    expect(callsOf("draft_preview")).toEqual([]);
  });

  it("cA approves the cursor draft and cD puts it back", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    await user.keyboard("cA");
    await waitFor(() => expect(callsOf("draft_approve")).toEqual([{ account: "work", ids: ["angebot-antwort"] }]));
    const row = () => document.querySelector('[data-draft-id="angebot-antwort"]');
    await waitFor(() => expect(row()?.querySelector('[data-slot="draft-status"]')).toHaveTextContent("approved"));
    await user.keyboard("cD");
    await waitFor(() => expect(callsOf("draft_demote")).toEqual([{ account: "work", ids: ["angebot-antwort"] }]));
    await waitFor(() => expect(row()?.querySelector('[data-slot="draft-status"]')).toHaveTextContent("draft"));
  });

  it("cA over marked drafts asks first, with the TUI's words, and approves the batch", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    await user.keyboard("{Control>}a{/Control}");
    await user.keyboard("cA");
    expect(await screen.findByRole("dialog", { name: "Approve 2 drafts?" })).toBeInTheDocument();
    expect(callsOf("draft_approve")).toEqual([]);
    await user.keyboard("y");
    await waitFor(() =>
      expect(callsOf("draft_approve")).toEqual([{ account: "work", ids: ["angebot-antwort", "offsite-note"] }]),
    );
  });

  it("ce opens the recipients dialog filled from the listed draft, Bcc included", async () => {
    const { user } = renderApp(1400, () => {
      mock.drafts.work.drafts[0].bcc = "chef@example.com";
    });
    await shellReady();
    await drafts(user);
    await user.keyboard("ce");
    const dialog = await screen.findByRole("dialog", { name: "Edit recipients" });
    expect(within(dialog).getByLabelText("To")).toHaveValue("robin@example.com");
    expect(within(dialog).getByLabelText("Bcc")).toHaveValue("chef@example.com");
    expect(within(dialog).getByLabelText("Subject")).toHaveValue("Re: Angebot Dachsanierung");
  });

  it("the compose row keys do nothing from the sidebar", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("gm");
    await user.keyboard("cr");
    await user.keyboard("r");
    expect(callsOf("draft_reply")).toEqual([]);
  });
});

describe("send keys (the TUI's x and cX)", () => {
  const draftRow = (id: string) => document.querySelector<HTMLElement>(`[role="option"][data-draft-id="${id}"]`)!;

  async function toDrafts(user: ReturnType<typeof renderApp>["user"]) {
    await user.keyboard("2");
    await screen.findByRole("listbox", { name: "Drafts messages" });
  }

  it("x on a draft asks the TUI's approve-and-send question, and y sends it with the hold", async () => {
    const { user } = renderApp();
    await shellReady();
    await toDrafts(user);
    await user.keyboard("x");
    const dialog = await screen.findByRole("dialog", { name: "Draft is not approved. Approve and send?" });
    expect(dialog).toHaveTextContent("To: robin@example.com - Re: Angebot Dachsanierung");
    expect(callsOf("send_draft")).toEqual([]);
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("send_draft")).toEqual([{ account: "work", id: "angebot-antwort", hold: true }]));
    await waitFor(() => expect(draftRow("angebot-antwort")).toHaveAttribute("data-sending", "true"));
    expect(draftRow("angebot-antwort")).toHaveAttribute("aria-busy", "true");
    expect(draftRow("angebot-antwort")).toHaveAccessibleName(/being sent/);
    const cards = await screen.findAllByRole("group", { name: "Held send: Re: Angebot Dachsanierung" });
    // The seeded hold of another client, and this window's own.
    expect(cards.map((c) => c.getAttribute("data-hold"))).toEqual(["fixture-hold-seed", "fixture-send-1"]);
    expect(cards[1]).toHaveTextContent("Sending in 20 s");
  });

  it("x on an approved draft asks Send this email?, sends the cursor draft only, and leaves the marks", async () => {
    const { user } = renderApp();
    await shellReady();
    mock.drafts.work.drafts[0].status = "approved";
    await toDrafts(user);
    await user.keyboard("v");
    // `v` marked angebot-antwort and stepped to offsite-note; back to the first.
    await user.keyboard("k");
    await user.keyboard("x");
    const dialog = await screen.findByRole("dialog", { name: "Send this email?" });
    await user.click(within(dialog).getByRole("button", { name: /Send/ }));
    await waitFor(() => expect(callsOf("send_draft")).toEqual([{ account: "work", id: "angebot-antwort", hold: true }]));
    expect(screen.getByText("1 marked")).toBeInTheDocument();
  });

  it("x on received mail says it needs a draft, and n cancels a send", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("jx");
    expect(await screen.findByText("Send needs a draft; received mail has nothing to send")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    await toDrafts(user);
    await user.keyboard("x");
    await screen.findByRole("dialog", { name: "Draft is not approved. Approve and send?" });
    await user.keyboard("n");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(callsOf("send_draft")).toEqual([]);
  });

  it("cX is Drafts only, and in Drafts sends every approved draft of the account", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("jcX");
    expect(await screen.findByText("Send all approved (c X) is only available in Drafts")).toBeInTheDocument();
    mock.drafts.work.drafts[1].status = "approved";
    await toDrafts(user);
    await user.keyboard("cX");
    const dialog = await screen.findByRole("dialog", { name: "Send all approved emails?" });
    expect(dialog).toHaveTextContent("In Drafts");
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("send_approved")).toEqual([{ account: "work", hold: true }]));
    // Only the approved draft the list shows is sending.
    await waitFor(() => expect(draftRow("offsite-note")).toHaveAttribute("data-sending", "true"));
    expect(draftRow("angebot-antwort")).not.toHaveAttribute("data-sending");
  });

  it("the palette runs both sends", async () => {
    const { user } = renderApp();
    await shellReady();
    await toDrafts(user);
    await user.keyboard(":");
    let palette = await screen.findByRole("dialog", { name: "Command palette" });
    await user.click(within(palette).getByText("Send current draft (approve + send)"));
    expect(await screen.findByRole("dialog", { name: "Draft is not approved. Approve and send?" })).toBeInTheDocument();
    await user.keyboard("n");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await user.keyboard(":");
    palette = await screen.findByRole("dialog", { name: "Command palette" });
    await user.click(within(palette).getByText("Send all approved drafts (Drafts only)"));
    expect(await screen.findByRole("dialog", { name: "Send all approved emails?" })).toBeInTheDocument();
  });
});

describe("conflict resolve keys (the TUI's cL and cS, PERSO-395)", () => {
  const draftRow = (id: string) => document.querySelector<HTMLElement>(`[role="option"][data-draft-id="${id}"]`)!;

  /** angebot-antwort in conflict with its copy, the local text the watcher kept. */
  function inConflict() {
    const [draft] = mock.drafts.work.drafts;
    draft.server = { state: "conflict", synced_at: null };
    mock.drafts.work.drafts.push({
      ...draft,
      id: "angebot-antwort-c",
      path: "/fixture/work/drafts/angebot-antwort.conflict.md",
      server: { state: "conflict", synced_at: null },
    });
  }

  async function toDrafts(user: ReturnType<typeof renderApp>["user"]) {
    await user.keyboard("2");
    await screen.findByRole("listbox", { name: "Drafts messages" });
  }

  it("cL asks the TUI's question naming the text that goes, and y keeps the local text", async () => {
    const { user } = renderApp(1400, inConflict);
    await shellReady();
    await toDrafts(user);
    await user.keyboard("cL");
    const dialog = await screen.findByRole("dialog", { name: "Keep the local text?" });
    expect(dialog).toHaveTextContent("The server's text of 'Re: Angebot Dachsanierung' goes to drafts/.retired/");
    expect(callsOf("draft_resolve")).toEqual([]);
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("draft_resolve")).toEqual([{ account: "work", id: "angebot-antwort", keep: "local" }]));
    // The copy stays under its own id; its draft left the list.
    await waitFor(() => expect(document.querySelector('[data-draft-id="angebot-antwort"]')).toBeNull());
    expect(draftRow("angebot-antwort-c")).toBeInTheDocument();
  });

  it("cS on a draft that is not in conflict says so and asks nothing", async () => {
    const { user } = renderApp(1400, inConflict);
    await shellReady();
    await toDrafts(user);
    await user.keyboard("j");
    await user.keyboard("cS");
    expect(await screen.findByText("mp://work/drafts/offsite-note is not in conflict")).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("cL and cS are Drafts only, and say so elsewhere", async () => {
    const { user } = renderApp(1400, inConflict);
    await shellReady();
    await user.keyboard("jcL");
    expect(await screen.findByText("Resolve conflict (c L) is only available in Drafts")).toBeInTheDocument();
    expect(callsOf("draft_resolve")).toEqual([]);
  });

  it("the conflict row's Keep server button asks the same question as cS, and only conflict rows have one", async () => {
    const { user } = renderApp(1400, inConflict);
    await shellReady();
    await toDrafts(user);
    expect(within(draftRow("offsite-note")).queryByRole("button", { name: /Keep server/ })).toBeNull();
    await user.click(within(draftRow("angebot-antwort")).getByRole("button", { name: /Keep server/ }));
    const dialog = await screen.findByRole("dialog", { name: "Keep the server's text?" });
    expect(dialog).toHaveTextContent("The local text of 'Re: Angebot Dachsanierung' (the conflict copy) goes to drafts/.retired/");
    await user.keyboard("y");
    await waitFor(() => expect(callsOf("draft_resolve")).toEqual([{ account: "work", id: "angebot-antwort", keep: "server" }]));
    await waitFor(() => expect(document.querySelector('[data-draft-id="angebot-antwort-c"]')).toBeNull());
  });
});

describe("attachment keys (the TUI's t family) and F", () => {
  it("to, ts and tb act on the cursor message from the list and the reader, never from the sidebar", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("to");
    await waitFor(() => expect(callsOf("attachment_open")).toEqual([{ account: "work", source: { kind: "row", row_id: 1001 }, part: 0 }]));
    await user.keyboard("{Tab}");
    await waitFor(() => expect(document.activeElement?.closest("[data-pane]")).toHaveAttribute("data-pane", "reader"));
    await user.keyboard("tb");
    await waitFor(() => expect(callsOf("html_open")).toEqual([{ account: "work", row_id: 1001 }]));
    await user.keyboard("ts");
    expect(await screen.findByRole("dialog", { name: "Save attachment" })).toBeInTheDocument();
    await user.keyboard("{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await user.keyboard("gm");
    for (const combo of ["to", "ts", "tb", "ta", "F"]) await user.keyboard(combo);
    expect(callsOf("attachment_open")).toHaveLength(1);
    expect(callsOf("html_open")).toHaveLength(1);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("F off a search says what it fetches, and the palette runs the attachment rows with their arguments", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("F");
    expect(await screen.findByText("Fetch works on a server-only search result")).toBeInTheDocument();
    expect(callsOf("message_fetch")).toEqual([]);
    await user.keyboard(":");
    let dialog = await screen.findByRole("dialog", { name: "Command palette" });
    await user.click(within(dialog).getAllByText("Open attachment")[0]);
    await waitFor(() => expect(callsOf("attachment_open")).toEqual([{ account: "work", source: { kind: "row", row_id: 1001 }, part: 0 }]));
    await user.keyboard(":");
    dialog = await screen.findByRole("dialog", { name: "Command palette" });
    await user.click(within(dialog).getAllByText("Open HTML in browser")[0]);
    await waitFor(() => expect(callsOf("html_open")).toEqual([{ account: "work", row_id: 1001 }]));
    await user.keyboard(":");
    dialog = await screen.findByRole("dialog", { name: "Command palette" });
    const fetchRow = within(dialog).getByText("Fetch a server-only hit into the store").closest("[data-testid='palette-item']");
    expect(fetchRow).not.toHaveAttribute("data-disabled", "true");
    expect(fetchRow).toHaveTextContent("F");
  });
});

describe("views (the TUI's Space m, Space c, Space a)", () => {
  const region = (name: string) => screen.findByRole("region", { name });

  it("Space c, Space a and Space m switch the view, and Escape comes back to Mail", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard(" c");
    expect(await region("Contacts")).toBeInTheDocument();
    expect(screen.queryByRole("complementary", { name: "Reader" })).toBeNull();
    expect(document.activeElement?.closest("[data-pane]")?.getAttribute("data-view")).toBe("contacts");
    await user.keyboard(" a");
    expect(await region("Calendar")).toBeInTheDocument();
    await user.keyboard(" m");
    expect(await screen.findByRole("listbox", { name: "Inbox messages" })).toBeInTheDocument();
    await user.keyboard(" c");
    await region("Contacts");
    await user.keyboard("{Escape}");
    expect(await screen.findByRole("listbox", { name: "Inbox messages" })).toBeInTheDocument();
    expect(screen.queryByRole("region", { name: "Contacts" })).toBeNull();
  });

  it("in Contacts c copies and arms no compose prefix, so c then n composes to the contact, and Mail's cn still opens a blank draft", async () => {
    const { user } = renderApp();
    await shellReady();
    const writeText = vi.fn(async () => {});
    Object.defineProperty(navigator, "clipboard", { configurable: true, value: { writeText } });
    await user.keyboard(" c");
    await screen.findByRole("listbox", { name: "Contacts" });
    await user.keyboard("tv");
    expect(screen.queryByRole("dialog")).toBeNull();
    await user.keyboard("cn");
    expect(writeText).toHaveBeenCalledWith("robin@example.com");
    const wizard = await screen.findByRole("dialog", { name: "New draft" });
    expect(within(wizard).getByLabelText("To")).toHaveValue("Robin Meyer <robin@example.com>");
    expect(screen.queryByText(/arrives in M4/)).toBeNull();
    await user.keyboard("{Escape}");
    await user.keyboard(" m");
    await user.keyboard("cn");
    expect(within(await screen.findByRole("dialog", { name: "New draft" })).getByLabelText("To")).toHaveValue("");
  });

  it("a view's own key runs before any prefix arms, and the prefix arms again in Mail", async () => {
    const keys = VIEW_KEYS.contacts.keys as Record<string, ActionId>;
    const own = keys.c;
    keys.c = "toggle_help";
    try {
      const { user } = renderApp();
      await shellReady();
      await user.keyboard(" c");
      await region("Contacts");
      await user.keyboard("c");
      expect(await screen.findByRole("dialog", { name: "Keys" })).toBeInTheDocument();
      await user.keyboard("{Escape}");
      await user.keyboard(" m");
      await user.keyboard("cn");
      expect(await screen.findByRole("dialog", { name: "New draft" })).toBeInTheDocument();
    } finally {
      keys.c = own;
    }
  });

  it("ss syncs from Calendar", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard(" a");
    await region("Calendar");
    await user.keyboard("ss");
    await waitFor(() => expect(callsOf("sync_trigger")).toEqual([{ account: "work", mode: "quick" }]));
  });

  it("U cancels a held send from Contacts, and the mail keys do nothing there", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard(" c");
    await region("Contacts");
    await user.keyboard("U");
    await waitFor(() => expect(callsOf("send_cancel_hold")).toEqual([{ operation_id: "fixture-hold-seed" }]));
    fireSeededHold();
    await user.keyboard("u*adyx2");
    expect(callsOf("message_set_read")).toEqual([]);
    expect(callsOf("message_set_flag")).toEqual([]);
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(await region("Contacts")).toBeInTheDocument();
  });

  it("r in Calendar does not reply", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard(" a");
    await region("Calendar");
    await user.keyboard("r");
    expect(callsOf("draft_reply")).toEqual([]);
    expect(callsOf("editor_open")).toEqual([]);
  });

  it("Tab cycles the sidebar and the view, and Enter on a mailbox brings Mail back", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard(" c");
    await region("Contacts");
    const pane = () => document.activeElement?.closest("[data-pane]")?.getAttribute("data-pane");
    await user.keyboard("{Tab}");
    expect(pane()).toBe("sidebar");
    await user.keyboard("{Tab}");
    expect(pane()).toBe("list");
    await user.keyboard("{Shift>}{Tab}{/Shift}");
    await user.keyboard("j{Enter}");
    expect(await screen.findByRole("listbox", { name: "Drafts messages" })).toBeInTheDocument();
  });

  it("the palette's action on the mailbox selection says to go back to Mail first, and Open settings shows Settings", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard(" c");
    await region("Contacts");
    await user.keyboard(":");
    await user.keyboard("Archive");
    await user.keyboard("{Enter}");
    expect(await screen.findByText("Go back to Mail first (Escape): this acts on the mailbox selection")).toBeInTheDocument();
    expect(screen.queryByRole("dialog", { name: /Archive/ })).toBeNull();
    await user.keyboard(":");
    await user.keyboard("Open settings");
    await user.keyboard("{Enter}");
    expect(await region("Settings")).toBeInTheDocument();
  });

  it("the app menu's Settings item (Cmd+,) shows Settings from any view", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard(" c");
    await region("Contacts");
    act(() => emitMenu("settings"));
    expect(await region("Settings")).toBeInTheDocument();
  });
});

describe("the reader frame's keys (PERSO-81)", () => {
  const reader = () => screen.getByRole("complementary", { name: "Reader" });
  const scrollPane = () => document.getElementById("mp-reader-scroll") as HTMLElement;

  /** Open the first message, focus the reader pane, and spy on the frame's window. */
  async function openFrame(user: ReturnType<typeof renderApp>["user"]) {
    await user.keyboard("j");
    const frame = (await within(reader()).findByTitle("Message body: Quarterly ledger review")) as HTMLIFrameElement;
    const target = frame.contentWindow;
    if (!target) throw new Error("the frame has no window");
    const post = vi.spyOn(target, "postMessage").mockImplementation(() => {});
    act(() => scrollPane().focus());
    return { frame, target, post };
  }

  /** A message to this window from `source`, as a postMessage would deliver it. */
  function deliver(data: unknown, source: Window | null) {
    act(() => {
      window.dispatchEvent(new MessageEvent("message", { data, source }));
    });
  }

  const key = (k: string, mods: Partial<Record<"ctrlKey" | "metaKey" | "altKey" | "shiftKey", boolean>> = {}) => ({
    type: "key",
    key: k,
    code: "",
    ctrlKey: false,
    metaKey: false,
    altKey: false,
    shiftKey: false,
    ...mods,
  });

  it("in html mode j, k, Ctrl+d, Ctrl+u, G and gg post to the frame's window with target *", async () => {
    const { user } = renderApp();
    await shellReady();
    const { post } = await openFrame(user);
    await user.keyboard("j");
    await user.keyboard("k");
    await user.keyboard("{Control>}d{/Control}");
    await user.keyboard("{Control>}u{/Control}");
    await user.keyboard("G");
    await user.keyboard("gg");
    expect(post.mock.calls).toEqual([
      [{ type: "scroll", dy: LINE_PX }, "*"],
      [{ type: "scroll", dy: -LINE_PX }, "*"],
      [{ type: "scroll", dy: HALF_PAGE * LINE_PX }, "*"],
      [{ type: "scroll", dy: -HALF_PAGE * LINE_PX }, "*"],
      [{ type: "scrollTo", y: "bottom" }, "*"],
      [{ type: "scrollTo", y: "top" }, "*"],
    ]);
    // The keys scrolled the body: the selection and the pane stayed.
    expect(selectedSubject()).toMatch(/Quarterly ledger review/);
    expect(scrollPane().scrollTop).toBe(0);
  });

  it("in text mode the same keys scroll the reader's pane, and gg goes back to its top", async () => {
    const { user } = renderApp(1400, () => mock.settings.set("reader_mode", "text"));
    await shellReady();
    await user.keyboard("j");
    await within(reader()).findByLabelText(/^Message text: /);
    expect(reader().querySelector("iframe")).toBeNull();
    act(() => scrollPane().focus());
    await user.keyboard("jj");
    expect(scrollPane().scrollTop).toBe(2 * LINE_PX);
    await user.keyboard("k");
    expect(scrollPane().scrollTop).toBe(LINE_PX);
    await user.keyboard("{Control>}d{/Control}");
    expect(scrollPane().scrollTop).toBe(LINE_PX + HALF_PAGE * LINE_PX);
    await user.keyboard("gg");
    expect(scrollPane().scrollTop).toBe(0);
    expect(selectedSubject()).toMatch(/Quarterly ledger review/);
  });

  it("a key the frame forwards runs as the same key pressed in the app", async () => {
    const { user } = renderApp();
    await shellReady();
    const { frame, target, post } = await openFrame(user);
    act(() => frame.focus());
    expect(document.activeElement).toBe(frame);
    deliver(key("j"), target);
    expect(post.mock.calls).toEqual([[{ type: "scroll", dy: LINE_PX }, "*"]]);
    deliver(key("d", { ctrlKey: true }), target);
    expect(post.mock.calls[1]).toEqual([{ type: "scroll", dy: HALF_PAGE * LINE_PX }, "*"]);
    // A prefix arms and resolves across two forwarded keys.
    deliver(key("g"), target);
    deliver(key("g"), target);
    expect(post.mock.calls[2]).toEqual([{ type: "scrollTo", y: "top" }, "*"]);
    // J moves the selection, as it does from the app.
    deliver(key("J", { shiftKey: true }), target);
    await waitFor(() => expect(selectedSubject()).toMatch(/Angebot Dachsanierung/));
  });

  it("a forwarded key acts as the reader's even when another pane was the recorded one", async () => {
    const { user } = renderApp();
    await shellReady();
    const { frame, target, post } = await openFrame(user);
    // Back to the list, then the focus enters the frame without the reader
    // pane hearing it.
    await user.keyboard("{Tab}{Tab}");
    expect(document.activeElement?.closest("[data-pane]")).toHaveAttribute("data-pane", "list");
    const active = vi.spyOn(document, "activeElement", "get").mockReturnValue(frame);
    deliver(key("j"), target);
    active.mockRestore();
    expect(post.mock.calls).toEqual([[{ type: "scroll", dy: LINE_PX }, "*"]]);
    expect(selectedSubject()).toMatch(/Quarterly ledger review/);
    expect(document.querySelector('[data-pane][data-focused="true"]')).toHaveAttribute("data-pane", "reader");
  });

  it("ignores a message from another window, one that is not a key, and a key while the frame has no focus", async () => {
    const { user } = renderApp();
    await shellReady();
    const { frame, target, post } = await openFrame(user);
    const other = document.createElement("iframe");
    document.body.appendChild(other);
    act(() => frame.focus());
    deliver(key("j"), window);
    deliver(key("j"), other.contentWindow);
    deliver(key("j"), null);
    deliver({ type: "scroll", dy: 48 }, target);
    deliver({ type: "key" }, target);
    deliver({ type: "key", key: "x".repeat(40) }, target);
    deliver("j", target);
    expect(post).not.toHaveBeenCalled();
    expect(selectedSubject()).toMatch(/Quarterly ledger review/);
    // The focus back on the pane: the frame cannot send keys it did not get.
    act(() => scrollPane().focus());
    deliver(key("J", { shiftKey: true }), target);
    expect(selectedSubject()).toMatch(/Quarterly ledger review/);
    other.remove();
  });
});
