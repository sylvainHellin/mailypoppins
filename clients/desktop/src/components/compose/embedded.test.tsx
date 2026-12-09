// The embedded editor in the shell (ticket 0130, U3): the route, the exit
// paths, the navigate-away and window-close questions, and the discard
// order. The PTY is the mock's FakeBridge (`mock.terminal`), reached through
// the real `tauriBridge`, and xterm is a stand-in.

import { act, screen, waitFor, within } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { breakDraft, emitEnvelope, mock, requestClose, simulateDraftInvalid } from "@/test/tauri-mock";
import { terms } from "@/test/xterm-fake";

vi.mock("@xterm/xterm", () => import("@/test/xterm-fake"));
vi.mock("@xterm/addon-fit", () => import("@/test/xterm-fake"));
vi.mock("@xterm/addon-webgl", () => import("@/test/xterm-fake"));
vi.mock("@xterm/addon-unicode11", () => import("@/test/xterm-fake"));
vi.mock("@xterm/addon-clipboard", () => import("@/test/xterm-fake"));

type User = ReturnType<typeof renderApp>["user"];

const DRAFT = "/fixture/work/drafts/fixture-draft-1.md";
const nvim = () => mock.settings.set("editor", "nvim");
const banner = () => document.querySelector('[data-slot="editing-banner"]') as HTMLElement;
const line = () => banner().querySelector("[data-editing]") as HTMLElement | null;
const reader = () => screen.getByRole("complementary", { name: "Reader" });
const panes = () => [...document.querySelectorAll<HTMLElement>('[data-slot="terminal"]')];
const shownPane = () => panes().find((p) => !p.hidden) ?? null;
const cmds = (...names: string[]) => mock.calls.map((c) => c.cmd).filter((c) => names.includes(c));
const kills = () => mock.terminal.of("kill").map((k) => k.session);
/** The panes the model holds as focused (`data-focused`), and the pane the DOM focus sits in. */
const focusedPanes = () => [...document.querySelectorAll('[data-pane][data-focused="true"]')].map((e) => e.getAttribute("data-pane"));
const domPane = () => document.activeElement?.closest("[data-pane]")?.getAttribute("data-pane");
/** A row's identity: a draft's id, or a message row's element id. */
const rowKey = (el: Element | null | undefined) => el?.getAttribute("data-draft-id") ?? el?.id;
const selectedRow = () => rowKey(document.querySelector('[role="option"][aria-selected="true"]'));
const rowOf = (key: string) =>
  document.querySelector<HTMLElement>(`[role="option"][data-draft-id="${key}"]`) ?? document.getElementById(key);

beforeEach(() => {
  terms.length = 0;
});

/** Reply to the first inbox message in the embedded editor, until its spawn answered. */
async function replyEmbedded(user: User) {
  await user.keyboard("j");
  const message = (await within(reader()).findByRole("article")).getAttribute("aria-label");
  await user.keyboard("r");
  await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
  return message;
}

/** Edit the cursor draft of the Drafts list in the embedded editor. */
async function editDraftEmbedded(user: User, moves: string) {
  await user.keyboard("2");
  await screen.findByRole("listbox", { name: "Drafts messages" });
  await user.keyboard(moves);
  await user.keyboard("e");
  await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
}

/** Click another inbox row than the selected one. */
async function clickOtherRow(user: User) {
  const list = screen.getByRole("listbox");
  const other = within(list)
    .getAllByRole("option")
    .find((o) => o.getAttribute("aria-selected") !== "true");
  await user.click(other!);
  return rowKey(other);
}

describe("the route", () => {
  it("e on a received message opens its read-only rendition in the reader area like a draft, and code 0 brings the message back (PERSO-92)", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await user.keyboard("j");
    const message = (await within(reader()).findByRole("article")).getAttribute("aria-label");
    await user.keyboard("e");
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
    expect(cmds("message_markdown_path")).toHaveLength(1);
    expect(cmds("message_markdown_open", "editor_open", "draft_path")).toEqual([]);
    expect(mock.editorOpens).toEqual([]);
    const [spawn] = mock.terminal.of("spawn").map((c) => c.req);
    expect(spawn).toMatchObject({ account: "work", theme: "dark" });
    expect(spawn?.id).toMatch(/^message\/\d+$/);
    expect(spawn?.path).toMatch(/^\/fixture\/runtime\/handles\/h-\d+\/message-\d+\.md$/);
    expect(line()).toHaveTextContent(/^Reading message-\d+\.md read-only in nvim '/);
    expect(line()).toHaveAttribute("data-route", "embedded");
    expect(shownPane()).not.toBeNull();
    expect(within(reader()).queryByRole("article")).toBeNull();

    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    expect(kills()).toEqual([1]);
    expect(panes()).toEqual([]);
    expect(await within(reader()).findByRole("article", { name: message! })).toBeInTheDocument();
    expect(cmds("draft_preview", "draft_discard", "send_draft")).toEqual([]);
  });

  it("a rendition's editor that fails keeps its pane, says nothing of a save, and Reopen writes the rendition again (PERSO-92)", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("e");
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
    act(() => mock.terminal.exit(1, { code: 1, signal: null }));
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "exited"));
    expect(line()?.querySelector("span")).toHaveTextContent(/^The editor of message-\d+\.md exited with status 1$/);
    await user.click(within(banner()).getByRole("button", { name: /^Reopen in editor: message-/ }));
    await waitFor(() => expect(mock.terminal.of("spawn")).toHaveLength(2));
    expect(cmds("message_markdown_path")).toHaveLength(2);
    const [first, second] = mock.terminal.of("spawn").map((c) => c.req.path);
    expect(second).not.toBe(first);
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
    expect(panes()).toHaveLength(1);
  });

  it("a terminal editor opens the reply in the reader area, and editor_open is not called", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    expect(mock.terminal.of("spawn").map((c) => c.req)).toEqual([
      expect.objectContaining({ account: "work", id: "fixture-draft-1", path: DRAFT, theme: "dark" }),
    ]);
    expect(mock.editorOpens).toEqual([]);
    expect(line()).toHaveTextContent(`Editing fixture-draft-1.md in nvim '${DRAFT}'; each save updates the list`);
    expect(line()).toHaveAttribute("data-route", "embedded");
    expect(shownPane()).not.toBeNull();
    expect(within(reader()).queryByRole("article")).toBeNull();
  });

  it("draws the editor in the terminal font stored in desktop.json", async () => {
    const { user } = renderApp(1400, () => {
      nvim();
      mock.settings.set("terminal_font_family", "JetBrainsMono Nerd Font Mono");
      mock.settings.set("terminal_font_size", "16");
    });
    await shellReady();
    await replyEmbedded(user);
    await waitFor(() => expect(terms[terms.length - 1]?.options).toMatchObject({ fontSize: 16 }));
    expect(terms[terms.length - 1]?.options.fontFamily).toMatch(/^"JetBrainsMono Nerd Font Mono", .+, "Symbols Nerd Font Mono"$/);
  });

  it("follows the setting: a GUI editor keeps editor_open, a terminal editor's full path spawns", async () => {
    const { user } = renderApp(1400, () => mock.settings.set("editor", "zed {path}"));
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("r");
    await waitFor(() => expect(mock.editorOpens).toEqual([DRAFT]));
    expect(mock.terminal.of("spawn")).toEqual([]);
    expect(line()).toHaveAttribute("data-route", "external");

    mock.settings.set("editor", "/opt/homebrew/bin/nvim");
    await user.click(within(banner()).getByRole("button", { name: /Done editing/ }));
    await user.keyboard("r");
    await waitFor(() => expect(mock.terminal.of("spawn")).toHaveLength(1));
    expect(mock.editorOpens).toEqual([DRAFT]);
  });

  it("a refused spawn is a failure notice, and the banner offers Reopen", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    mock.terminal.spawnFailure = { kind: "setup", message: "`nvim` from the editor setting was not found; set the editor setting to its full path." };
    await user.keyboard("j");
    await user.keyboard("r");
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "failed"));
    expect(line()).toHaveTextContent("fixture-draft-1.md did not open in the editor");
    expect(await screen.findByText(/The editor did not open fixture-draft-1\.md: .*full path/)).toBeInTheDocument();
    await user.click(within(banner()).getByRole("button", { name: /Reopen in editor/ }));
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
    expect(mock.terminal.of("spawn").map((c) => c.req.path)).toEqual([DRAFT, DRAFT]);
  });
});

describe("the exit", () => {
  it("0 frees the PTY and shows the draft's summary, whose Close brings the message back", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    const message = await replyEmbedded(user);
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(kills()).toContain(1));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    const summary = await within(reader()).findByRole("article", { name: /^Draft: / });
    expect(summary).toHaveTextContent(DRAFT);
    // The summary's read of the row and its preview's, each once under StrictMode.
    await within(summary).findByText("Valid");
    expect(mock.calls.filter((c) => c.cmd === "draft_preview" && c.args?.id === "fixture-draft-1")).toHaveLength(2);
    expect(panes()).toEqual([]);
    await user.click(within(summary).getByRole("button", { name: "Close" }));
    expect(await within(reader()).findByRole("article", { name: message! })).toBeInTheDocument();
  });

  it("x on the summary of a reply sends the reply, not the message the cursor is on", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await within(reader()).findByRole("article", { name: /^Draft: / });
    await user.keyboard("x");
    const confirm = await screen.findByRole("dialog", { name: "Draft is not approved. Approve and send?" });
    expect(confirm).toHaveTextContent(/To: .* - Re: /);
    expect(screen.queryByText("Send needs a draft; received mail has nothing to send")).toBeNull();
    await user.keyboard("y");
    await waitFor(() => expect(cmds("send_draft")).toHaveLength(1));
    expect(mock.calls.find((c) => c.cmd === "send_draft")?.args).toMatchObject({ account: "work", id: "fixture-draft-1" });
  });

  it("0 from a draft edited in the Drafts list gives the focus back to the list, on the draft's row (PERSO-124)", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await editDraftEmbedded(user, "j");
    const edited = selectedRow();
    await waitFor(() => expect(focusedPanes()).toEqual(["reader"]));
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    await waitFor(() => expect(focusedPanes()).toEqual(["list"]));
    await waitFor(() => expect(domPane()).toBe("list"));
    expect(selectedRow()).toBe(edited);
    await user.keyboard("k");
    expect(selectedRow()).not.toBe(edited);
  });

  it("0 from a message's rendition gives the focus back to the list too (PERSO-124)", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await user.keyboard("j");
    await within(reader()).findByRole("article");
    await user.keyboard("e");
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
    await waitFor(() => expect(focusedPanes()).toEqual(["reader"]));
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    await waitFor(() => expect(focusedPanes()).toEqual(["list"]));
    await waitFor(() => expect(domPane()).toBe("list"));
  });

  it("a nonzero code keeps the focus on the reader, where the pane and its output stay (PERSO-124)", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await editDraftEmbedded(user, "j");
    act(() => mock.terminal.exit(1, { code: 1, signal: null }));
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "exited"));
    expect(focusedPanes()).toEqual(["reader"]);
  });

  it("0 after a save that broke the frontmatter keeps the row in its place, selected as the invalid file (PERSO-382)", async () => {
    // A draft whose `id:` is not its file stem, second of three.
    const seed = () => {
      nvim();
      mock.drafts.work.drafts.splice(1, 0, {
        ...mock.drafts.work.drafts[0],
        id: "e6e30f29c08caafa",
        selector: "mp://work/drafts/e6e30f29c08caafa",
        path: "/fixture/work/drafts/mp-test-perso-382.md",
        subject: "mp test PERSO-382",
      });
    };
    const { user } = renderApp(1400, seed);
    await shellReady();
    await editDraftEmbedded(user, "j");
    expect(selectedRow()).toBe("e6e30f29c08caafa");
    act(() => simulateDraftInvalid("work", "e6e30f29c08caafa", "duplicated mapping key attachments"));
    await waitFor(() => expect(rowOf("mp-test-perso-382")).not.toBeNull());
    const exitAt = mock.calls.length;
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    const ids = () => [...document.querySelectorAll('[role="option"]')].map((o) => o.getAttribute("data-draft-id"));
    await waitFor(() => expect(selectedRow()).toBe("mp-test-perso-382"));
    expect(ids()).toEqual(["angebot-antwort", "mp-test-perso-382", "offsite-note"]);
    expect(await within(reader()).findByText("This draft does not parse")).toBeInTheDocument();
    // Nothing asks the daemon for the id it dropped once the editor closed.
    const byGoneId = () => mock.calls.slice(exitAt).filter((c) => c.args?.id === "e6e30f29c08caafa" && /^draft_(preview|validate|attachments)/.test(c.cmd));
    expect(byGoneId()).toEqual([]);
  });

  it("0 that comes before the watcher's news of the broken save reads Drafts again and selects the file by its path (PERSO-382)", async () => {
    const seed = () => {
      nvim();
      mock.drafts.work.drafts.splice(1, 0, {
        ...mock.drafts.work.drafts[0],
        id: "e6e30f29c08caafa",
        selector: "mp://work/drafts/e6e30f29c08caafa",
        path: "/fixture/work/drafts/mp-test-perso-382.md",
        subject: "mp test PERSO-382",
      });
    };
    const { user } = renderApp(1400, seed);
    await shellReady();
    await editDraftEmbedded(user, "j");
    expect(selectedRow()).toBe("e6e30f29c08caafa");
    // `:wq` wrote the broken file; the editor exits before the watcher speaks.
    const announce = breakDraft("work", "e6e30f29c08caafa", "duplicated mapping key attachments");
    const exitAt = mock.calls.length;
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    const ids = () => [...document.querySelectorAll('[role="option"]')].map((o) => o.getAttribute("data-draft-id"));
    await waitFor(() => expect(selectedRow()).toBe("mp-test-perso-382"));
    expect(ids()).toEqual(["angebot-antwort", "mp-test-perso-382", "offsite-note"]);
    expect(await within(reader()).findByText("This draft does not parse")).toBeInTheDocument();
    const announcedAt = mock.calls.length;
    act(() => announce());
    await waitFor(() => expect(mock.calls.slice(announcedAt).filter((c) => c.cmd === "list_messages" && c.args?.mailbox === "drafts")).not.toEqual([]));
    expect(selectedRow()).toBe("mp-test-perso-382");
    expect(ids()).toEqual(["angebot-antwort", "mp-test-perso-382", "offsite-note"]);
    const byGoneId = () => mock.calls.slice(exitAt).filter((c) => c.args?.id === "e6e30f29c08caafa" && /^draft_(preview|validate|attachments)/.test(c.cmd));
    expect(byGoneId()).toEqual([]);
  });

  it("0 while a Drafts read from before the broken save is in flight still selects the file by its path (PERSO-382)", async () => {
    const seed = () => {
      nvim();
      mock.drafts.work.drafts.splice(1, 0, {
        ...mock.drafts.work.drafts[0],
        id: "e6e30f29c08caafa",
        selector: "mp://work/drafts/e6e30f29c08caafa",
        path: "/fixture/work/drafts/mp-test-perso-382.md",
        subject: "mp test PERSO-382",
      });
    };
    const { user } = renderApp(1400, seed);
    await shellReady();
    await editDraftEmbedded(user, "j");
    expect(selectedRow()).toBe("e6e30f29c08caafa");
    // An earlier `:w` reloads Drafts; its answer, still naming the old id, is held.
    const draftReads = () => mock.calls.filter((c) => c.cmd === "list_messages" && c.args?.mailbox === "drafts").length;
    const before = draftReads();
    let open = () => {};
    mock.gates.set("list_messages", new Promise<void>((r) => (open = r)));
    act(() => emitEnvelope("draft.changed", { account: "work", id: "e6e30f29c08caafa", path: "/fixture/work/drafts/mp-test-perso-382.md" }));
    await waitFor(() => expect(draftReads()).toBe(before + 1));
    // `:wq` wrote the broken file and the editor exits before that answer lands.
    breakDraft("work", "e6e30f29c08caafa", "duplicated mapping key attachments");
    // The exit's own read is slower still: the old answer lands first.
    let openNewer = () => {};
    mock.gates.set("list_messages", new Promise<void>((r) => (openNewer = r)));
    const exitAt = mock.calls.length;
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    await waitFor(() => expect(draftReads()).toBe(before + 2));
    await act(async () => open());
    await act(async () => openNewer());
    const ids = () => [...document.querySelectorAll('[role="option"]')].map((o) => o.getAttribute("data-draft-id"));
    await waitFor(() => expect(ids()).toEqual(["angebot-antwort", "mp-test-perso-382", "offsite-note"]));
    await waitFor(() => expect(selectedRow()).toBe("mp-test-perso-382"));
    expect(await within(reader()).findByText("This draft does not parse")).toBeInTheDocument();
    const byGoneId = () => mock.calls.slice(exitAt).filter((c) => c.args?.id === "e6e30f29c08caafa" && /^draft_(preview|validate|attachments)/.test(c.cmd));
    expect(byGoneId()).toEqual([]);
  });

  it("0 after the edited file was removed selects nothing, not a draft whose id is that file's stem", async () => {
    // old.md holds the draft `edited`; other.md, an unrelated draft, holds `old`.
    const seed = () => {
      nvim();
      const base = mock.drafts.work.drafts[0];
      mock.drafts.work.drafts.splice(
        1,
        0,
        { ...base, id: "edited", selector: "mp://work/drafts/edited", path: "/fixture/work/drafts/old.md", subject: "Edited" },
        { ...base, id: "old", selector: "mp://work/drafts/old", path: "/fixture/work/drafts/other.md", subject: "Other" },
      );
    };
    const { user } = renderApp(1400, seed);
    await shellReady();
    await editDraftEmbedded(user, "j");
    expect(selectedRow()).toBe("edited");
    act(() => {
      mock.drafts.work.drafts.splice(1, 1);
      emitEnvelope("state.remove", { resource: "draft:work/edited" });
    });
    await waitFor(() => expect(rowOf("edited")).toBeNull());
    const exitAt = mock.calls.length;
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    expect(selectedRow()).toBeUndefined();
    expect(mock.calls.slice(exitAt).filter((c) => c.args?.id === "old")).toEqual([]);
    await user.keyboard("x");
    expect(screen.queryByRole("dialog", { name: /send/i })).toBeNull();
    expect(cmds("send_draft", "draft_discard")).toEqual([]);
  });

  it("0 on a draft that is gone shows the previous message", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    const message = await replyEmbedded(user);
    mock.failing.set("draft_preview", { kind: "not_found", message: "no draft matches", code: -32602 });
    act(() => mock.terminal.exit(1, { code: 0, signal: null }));
    expect(await within(reader()).findByRole("article", { name: message! })).toBeInTheDocument();
  });

  it("a nonzero code frees the PTY, keeps the draft and the pane, and Reopen spawns again on the same path", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    act(() => mock.terminal.exit(1, { code: 1, signal: null }));
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "exited"));
    expect(line()).toHaveTextContent("The editor of fixture-draft-1.md exited with status 1; the draft keeps what was saved");
    expect(kills()).toEqual([1]);
    expect(shownPane()).not.toBeNull();
    expect(cmds("draft_discard")).toEqual([]);

    await user.click(within(banner()).getByRole("button", { name: "Reopen in editor: fixture-draft-1.md" }));
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "editing"));
    expect(mock.terminal.of("spawn").map((c) => c.req.path)).toEqual([DRAFT, DRAFT]);
    expect(panes()).toHaveLength(1);
    expect(mock.editorOpens).toEqual([]);
  });

  it("a signal is a crash, with the signal in the banner", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    act(() => mock.terminal.exit(1, { code: null, signal: 9 }));
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "crashed"));
    expect(line()).toHaveTextContent("The editor of fixture-draft-1.md was ended by signal 9; the draft keeps what was saved");
    expect(kills()).toEqual([1]);
    await user.click(within(banner()).getByRole("button", { name: /Done editing/ }));
    expect(banner()).toBeEmptyDOMElement();
  });
});

describe("navigating away from a running editor", () => {
  async function asked(user: User) {
    await replyEmbedded(user);
    const before = selectedRow();
    const target = await clickOtherRow(user);
    const dialog = await screen.findByRole("dialog", { name: "Leave the editor?" });
    expect(selectedRow()).toBe(before);
    return { dialog, target };
  }

  it("Keep editing in the background is the default; the editor keeps running and Show brings it back", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    const { dialog, target } = await asked(user);
    const keep = within(dialog).getByRole("button", { name: "Keep editing in the background" });
    await waitFor(() => expect(keep).toHaveFocus());
    await user.click(keep);
    await waitFor(() => expect(selectedRow()).toBe(target));
    expect(await within(reader()).findByRole("article")).toBeInTheDocument();
    expect(kills()).toEqual([]);
    expect(panes()).toHaveLength(1);
    expect(shownPane()).toBeNull();
    expect(line()).toHaveAttribute("data-status", "background");
    expect(line()).toHaveTextContent(`fixture-draft-1.md is open in nvim '${DRAFT}' in the background`);

    await user.click(within(banner()).getByRole("button", { name: "Show the editor: fixture-draft-1.md" }));
    await waitFor(() => expect(shownPane()).not.toBeNull());
    expect(line()).toHaveAttribute("data-status", "editing");
    expect(mock.terminal.of("spawn")).toHaveLength(1);
  });

  it("Close the editor kills the child, keeps the draft, then navigates", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    const { dialog, target } = await asked(user);
    await user.click(within(dialog).getByRole("button", { name: "Close the editor" }));
    await waitFor(() => expect(selectedRow()).toBe(target));
    expect(kills()).toContain(1);
    expect(banner()).toBeEmptyDOMElement();
    expect(cmds("draft_discard")).toEqual([]);
    expect(panes()).toEqual([]);
  });

  it("Stay cancels the navigation", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    const { dialog } = await asked(user);
    const before = selectedRow();
    await user.click(within(dialog).getByRole("button", { name: "Stay" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(selectedRow()).toBe(before);
    expect(shownPane()).not.toBeNull();
    expect(kills()).toEqual([]);
  });

  it("asks before a mailbox, a view or a search too", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    // A mailbox (a digit), a view (Space a, the Calendar) and a search (/ then Cmd+Enter in the filter).
    for (const keys of ["2", " a", "/ledger{Meta>}{Enter}{/Meta}"]) {
      await user.keyboard(keys);
      const dialog = await screen.findByRole("dialog", { name: "Leave the editor?" });
      await user.click(within(dialog).getByRole("button", { name: "Stay" }));
      await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
      expect(shownPane()).not.toBeNull();
    }
  });

  it("selecting the draft of a background editor brings it back without asking", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await editDraftEmbedded(user, "j");
    const first = selectedRow();
    // The editor has the keys; the list is clicked.
    const other = await clickOtherRow(user);
    const dialog = await screen.findByRole("dialog", { name: "Leave the editor?" });
    await user.click(within(dialog).getByRole("button", { name: "Keep editing in the background" }));
    await waitFor(() => expect(selectedRow()).toBe(other));
    expect(shownPane()).toBeNull();
    expect(await within(reader()).findByRole("article", { name: /^Draft: / })).toBeInTheDocument();
    await user.click(rowOf(first!)!);
    await waitFor(() => expect(shownPane()).not.toBeNull());
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(mock.terminal.of("spawn")).toHaveLength(1);
  });
});

describe("a running editor is never replaced", () => {
  it("e on its draft after the setting turned to a GUI editor shows the running editor and launches nothing", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await editDraftEmbedded(user, "j");
    const draft = selectedRow()!;
    mock.settings.set("editor", "zed {path}");
    // The list takes the keys back; the editor keeps the reader area.
    await user.click(rowOf(draft)!);
    await user.keyboard("e");
    await waitFor(() => expect(mock.calls.filter((c) => c.cmd === "draft_path")).toHaveLength(2));
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(mock.editorOpens).toEqual([]);
    expect(kills()).toEqual([]);
    expect(panes()).toHaveLength(1);
    expect(shownPane()).not.toBeNull();
    expect(line()).toHaveAttribute("data-route", "embedded");
    expect(line()).toHaveAttribute("data-status", "editing");
    expect(mock.terminal.of("spawn")).toHaveLength(1);
  });

  it("the same e from the background brings the editor back", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await editDraftEmbedded(user, "j");
    const draft = selectedRow()!;
    await clickOtherRow(user);
    const dialog = await screen.findByRole("dialog", { name: "Leave the editor?" });
    await user.click(within(dialog).getByRole("button", { name: "Keep editing in the background" }));
    await waitFor(() => expect(shownPane()).toBeNull());
    mock.settings.set("editor", "zed {path}");
    // Selecting the draft shows its editor; the list then takes the keys again.
    await user.click(rowOf(draft)!);
    await waitFor(() => expect(shownPane()).not.toBeNull());
    await user.click(rowOf(draft)!);
    await user.keyboard("e");
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(mock.editorOpens).toEqual([]);
    expect(kills()).toEqual([]);
    expect(shownPane()).not.toBeNull();
  });
});

describe("a removed draft", () => {
  it("keeps a running editor mounted and kills nothing, as when a save broke the frontmatter", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await editDraftEmbedded(user, "j");
    const draft = selectedRow()!;
    // StrictMode's first mount of the pane already disposed its xterm, before it spawned
    // (terminal.test.tsx, "spawns once under StrictMode"): the removal must dispose nothing more.
    const [editor, ...others] = terms.filter((t) => !t.disposed);
    expect(others).toEqual([]);
    const disposedBefore = terms.filter((t) => t.disposed);
    act(() => emitEnvelope("state.remove", { resource: `draft:work/${draft}` }));
    await act(() => new Promise((r) => setTimeout(r, 20)));
    expect(kills()).toEqual([]);
    expect(mock.terminal.of("spawn")).toHaveLength(1);
    expect(panes()).toHaveLength(1);
    expect(shownPane()).not.toBeNull();
    expect(line()).toHaveAttribute("data-status", "editing");
    expect(editor.disposed).toBe(false);
    expect(terms.filter((t) => t.disposed)).toEqual(disposedBefore);
  });
});

describe("discard", () => {
  it("d on a draft open in the editor confirms, kills the editor, then discards", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await editDraftEmbedded(user, "j");
    await user.keyboard("d");
    const dialog = await screen.findByRole("dialog", { name: "Delete this email?" });
    expect(kills()).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: /Delete/ }));
    await waitFor(() => expect(cmds("draft_discard")).toHaveLength(1));
    expect(cmds("terminal_kill", "draft_discard")[0]).toBe("terminal_kill");
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
    expect(panes()).toEqual([]);
  });
});

describe("closing the window", () => {
  it("closes at once with no editor running", async () => {
    renderApp(1400, nvim);
    await shellReady();
    await waitFor(() => expect(mock.closeHandler).not.toBeNull());
    await act(() => requestClose());
    expect(mock.windowDestroyed).toBe(true);
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("asks with Close the editor as the default; Stay keeps the window and the editor", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    await act(() => requestClose());
    expect(mock.windowDestroyed).toBe(false);
    const dialog = await screen.findByRole("dialog", { name: "Close the window?" });
    expect(dialog).toHaveTextContent("fixture-draft-1.md is still open in the editor");
    expect(within(dialog).queryByRole("button", { name: "Keep editing in the background" })).toBeNull();
    await waitFor(() => expect(within(dialog).getByRole("button", { name: "Close the editor" })).toHaveFocus());
    await user.click(within(dialog).getByRole("button", { name: "Stay" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(mock.windowDestroyed).toBe(false);
    expect(kills()).toEqual([]);
  });

  it("Close the editor kills every editor, then destroys the window", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    await act(() => requestClose());
    const dialog = await screen.findByRole("dialog", { name: "Close the window?" });
    await user.click(within(dialog).getByRole("button", { name: "Close the editor" }));
    await waitFor(() => expect(mock.windowDestroyed).toBe(true));
    expect(kills()).toContain(1);
  });

  it("an editor that already ended does not hold the close", async () => {
    const { user } = renderApp(1400, nvim);
    await shellReady();
    await replyEmbedded(user);
    act(() => mock.terminal.exit(1, { code: 1, signal: null }));
    await waitFor(() => expect(line()).toHaveAttribute("data-status", "exited"));
    await act(() => requestClose());
    expect(mock.windowDestroyed).toBe(true);
  });
});
