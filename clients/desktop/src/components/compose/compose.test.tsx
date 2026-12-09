import { act, screen, waitFor, within } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { renderApp, shellReady } from "@/test/render";
import { emitEnvelope, mock, MOCK_HOME, simulateDraftInvalid } from "@/test/tauri-mock";
import { draftName, fwdSubject, normalizeRecipients } from "@/app/compose";

const callsOf = (cmd: string) => mock.calls.filter((c) => c.cmd === cmd).map((c) => c.args);
const banner = () => document.querySelector('[data-slot="editing-banner"]') as HTMLElement;
const reader = () => screen.getByRole("complementary", { name: "Reader" });

type User = ReturnType<typeof renderApp>["user"];

async function drafts(user: User) {
  await user.keyboard("2");
  return screen.findByRole("listbox", { name: "Drafts messages" });
}

async function openWizard(user: User) {
  await user.keyboard("cn");
  const dialog = await screen.findByRole("dialog", { name: "New draft" });
  await waitFor(() => expect(within(dialog).getByLabelText("To")).toHaveFocus());
  await within(dialog).findByLabelText("Signature");
  return dialog;
}

/**
 * Contact completion off: a test that types a recipient and is not about
 * completion keeps Enter and Escape for the dialog, however slow the run.
 */
function noCompletion() {
  mock.failing.set("contact_search", new Error("off"));
}

/** A file the listing skipped because it does not parse. */
function brokenDraft() {
  mock.drafts.work.skipped = [{ path: "/fixture/work/drafts/broken.md", error: "line 2: mapping values are not allowed here" }];
}

describe("the compose wizard", () => {
  it("has the TUI's fields, the default signature preselected, and a none option", async () => {
    const { user } = renderApp();
    await shellReady();
    const dialog = await openWizard(user);
    for (const label of ["To", "Cc", "Bcc", "Subject"]) expect(within(dialog).getByLabelText(label)).toHaveValue("");
    const signature = within(dialog).getByLabelText("Signature") as HTMLSelectElement;
    expect(signature.value).toBe("work");
    expect([...signature.options].map((o) => o.textContent)).toEqual(["short", "work (default)", "none"]);
    // The TUI's inline body, empty: the draft then opens in the editor.
    expect(within(dialog).getByRole("textbox", { name: "Body" })).toHaveValue("");
  });

  it("an inline body is written by the daemon and the draft does not open in the editor", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    const dialog = await openWizard(user);
    await user.keyboard("kim@example.com");
    await user.click(within(dialog).getByRole("textbox", { name: "Body" }));
    await user.keyboard("Kurze Frage:{Enter}morgen um zehn?");
    expect(within(dialog).getByRole("textbox", { name: "Body" })).toHaveValue("Kurze Frage:\nmorgen um zehn?");
    expect(callsOf("draft_create")).toEqual([]);
    await user.click(within(dialog).getByRole("button", { name: /^Create/ }));
    await waitFor(() => expect(callsOf("draft_create")).toHaveLength(1));
    const args = callsOf("draft_create")[0] as Record<string, unknown>;
    expect(args).toMatchObject({ body: "Kurze Frage:\nmorgen um zehn?", headers: { to: "kim@example.com" } });
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "New draft" })).toBeNull());
    expect(await screen.findByText(`Created: ${String(args.name)}.md`)).toBeInTheDocument();
    expect(mock.editorOpens).toEqual([]);
    // The account default is spliced into the body, but only a named signature is recorded.
    expect(Object.values(mock.draftExtra).filter((d) => d.signature)).toEqual([]);
  });

  it("Enter moves to the next field, and Cmd+Enter creates the draft and opens it in the editor", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    const dialog = await openWizard(user);
    await user.keyboard("kim@example.com{Enter}");
    expect(within(dialog).getByLabelText("Cc")).toHaveFocus();
    await user.keyboard("{Enter}{Enter}Hello there{Enter}");
    expect(within(dialog).getByLabelText("Signature")).toHaveFocus();
    await user.selectOptions(within(dialog).getByLabelText("Signature"), "short");
    await user.keyboard("{Meta>}{Enter}{/Meta}");
    await waitFor(() => expect(callsOf("draft_create")).toHaveLength(1));
    const args = callsOf("draft_create")[0] as Record<string, unknown>;
    expect(args).toMatchObject({
      account: "work",
      signature: "short",
      no_signature: null,
      headers: { to: "kim@example.com", cc: "", bcc: "", subject: "Hello there" },
    });
    expect(String(args.name)).toMatch(/^draft-\d{4}-\d{2}-\d{2}-\d{6}-hello-there$/);
    // The fixture writes the `signature:` field the daemon writes for a named signature.
    expect(Object.values(mock.draftExtra).filter((d) => d.signature).map((d) => d.signature)).toEqual(["short"]);
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "New draft" })).toBeNull());
    await waitFor(() => expect(mock.editorOpens).toEqual([`/fixture/work/drafts/${String(args.name)}.md`]));
    await waitFor(() => expect(banner()).toHaveTextContent(`Editing ${String(args.name)}.md in code --wait`));
  });

  it("none carries no signature", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    const dialog = await openWizard(user);
    await user.keyboard("kim@example.com");
    await user.selectOptions(within(dialog).getByLabelText("Signature"), "none");
    await user.click(within(dialog).getByRole("button", { name: /Create and edit/ }));
    await waitFor(() => expect(callsOf("draft_create")).toHaveLength(1));
    expect(callsOf("draft_create")[0]).toMatchObject({ signature: null, no_signature: true });
    expect(Object.values(mock.draftExtra).filter((d) => d.signature)).toEqual([]);
  });

  it("the forward wizard picks a signature too, and none forwards without one", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    await user.keyboard("jj");
    await user.keyboard("cf");
    const dialog = await screen.findByRole("dialog", { name: "Forward" });
    const signature = (await within(dialog).findByLabelText("Signature")) as HTMLSelectElement;
    await waitFor(() => expect(signature.value).toBe("work"));
    await user.click(within(dialog).getByLabelText("To"));
    await user.keyboard("kim@example.com");
    await user.selectOptions(signature, "none");
    await user.click(within(dialog).getByRole("button", { name: /Forward and edit/ }));
    await waitFor(() => expect(callsOf("draft_forward")).toHaveLength(1));
    expect(callsOf("draft_forward")[0]).toMatchObject({ account: "work", source: { kind: "row", row_id: 1002 }, signature: null, no_signature: true });
  });

  it("an untouched signature select sends neither field, so the daemon resolves the account default", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    await user.keyboard("jj");
    await user.keyboard("cf");
    const dialog = await screen.findByRole("dialog", { name: "Forward" });
    const signature = (await within(dialog).findByLabelText("Signature")) as HTMLSelectElement;
    await waitFor(() => expect(signature.value).toBe("work"));
    await user.click(within(dialog).getByLabelText("To"));
    await user.keyboard("kim@example.com");
    await user.click(within(dialog).getByRole("button", { name: /Forward and edit/ }));
    await waitFor(() => expect(callsOf("draft_forward")).toHaveLength(1));
    expect(callsOf("draft_forward")[0]).toMatchObject({ account: "work", source: { kind: "row", row_id: 1002 }, signature: null, no_signature: null });
  });

  it("refuses a draft with no recipient, as the TUI does, and stays open", async () => {
    const { user } = renderApp();
    await shellReady();
    const dialog = await openWizard(user);
    await user.keyboard("{Control>}{Enter}{/Control}");
    expect(await within(dialog).findByText("Add a recipient in To, Cc or Bcc")).toBeInTheDocument();
    expect(callsOf("draft_create")).toEqual([]);
    expect(screen.getByRole("dialog", { name: "New draft" })).toBeInTheDocument();
  });

  it("shows the daemon's refusal in the dialog, which stays open", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    mock.failing.set("draft_create", {
      kind: "not_found",
      message: "draft.create: the daemon refused the call: A draft already exists at /fixture/work/drafts/x.md (-32602)",
      code: -32602,
    });
    const dialog = await openWizard(user);
    await user.keyboard("kim@example.com{Control>}{Enter}{/Control}");
    expect(await within(dialog).findByText(/A draft already exists/)).toBeInTheDocument();
    expect(mock.editorOpens).toEqual([]);
  });

  it("Escape cancels and writes nothing", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    await openWizard(user);
    await user.keyboard("kim@example.com{Escape}");
    await waitFor(() => expect(screen.queryByRole("dialog", { name: "New draft" })).toBeNull());
    expect(callsOf("draft_create")).toEqual([]);
  });
});

describe("the recipients dialog", () => {
  it("rewrites the recipients and keeps the subject when it did not change", async () => {
    const { user } = renderApp();
    await shellReady();
    noCompletion();
    await drafts(user);
    await user.keyboard("ce");
    const dialog = await screen.findByRole("dialog", { name: "Edit recipients" });
    const to = within(dialog).getByLabelText("To");
    await waitFor(() => expect(to).toHaveFocus());
    await user.clear(to);
    await user.keyboard("kim@example.com, ");
    await user.type(within(dialog).getByLabelText("Bcc"), "boss@example.com");
    await user.click(within(dialog).getByRole("button", { name: "Save recipients" }));
    await waitFor(() =>
      expect(callsOf("draft_set_recipients")).toEqual([
        { account: "work", id: "angebot-antwort", to: "kim@example.com", cc: "", bcc: "boss@example.com", subject: null },
      ]),
    );
    expect(await screen.findByText("Recipients updated: mp://work/drafts/angebot-antwort")).toBeInTheDocument();
    expect(mock.editorOpens).toEqual([]);
    await waitFor(() => expect(within(reader()).getByText("boss@example.com")).toBeInTheDocument());
  });
});

describe("the editing banner", () => {
  it("names the draft and the editor; Reopen runs the editor again and Done ends the session", async () => {
    const { user } = renderApp();
    await shellReady();
    expect(banner()).toBeEmptyDOMElement();
    await user.keyboard("j");
    await user.keyboard("r");
    await waitFor(() => expect(banner()).toHaveTextContent("Editing fixture-draft-1.md in code --wait '/fixture/work/drafts/fixture-draft-1.md'"));
    await user.click(within(banner()).getByRole("button", { name: /Reopen in editor/ }));
    await waitFor(() => expect(mock.editorOpens).toHaveLength(2));
    await user.click(within(banner()).getByRole("button", { name: /Done editing/ }));
    expect(banner()).toBeEmptyDOMElement();
  });

  it("ends when the draft is removed, and shows the editing mark on its row until then", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    await user.keyboard("e");
    const row = () => document.querySelector('[data-draft-id="angebot-antwort"]');
    await waitFor(() => expect(row()?.querySelector('[data-slot="draft-editing"]')).not.toBeNull());
    expect(row()).toHaveAccessibleName(/open in the editor/);
    act(() => emitEnvelope("state.remove", { resource: "draft:work/angebot-antwort" }));
    await waitFor(() => expect(banner()).toBeEmptyDOMElement());
  });

  it("in fixture mode the notice says the editor was not launched and names the command", async () => {
    const { user } = renderApp();
    await shellReady();
    mock.editorFixture = true;
    await user.keyboard("j");
    await user.keyboard("r");
    expect(
      await screen.findByText(
        "Fixture mode: the editor was not launched; the command would have been code --wait '/fixture/work/drafts/fixture-draft-1.md'.",
      ),
    ).toBeInTheDocument();
  });

  it("an editor that started shows no fixture notice", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("j");
    await user.keyboard("r");
    await waitFor(() => expect(banner()).toHaveTextContent("Editing fixture-draft-1.md in code --wait"));
    expect(screen.queryByText(/Fixture mode: the editor was not launched/)).toBeNull();
  });

  it("an editor that did not start is a failure notice naming what to set", async () => {
    const { user } = renderApp();
    await shellReady();
    mock.editorFailure = {
      kind: "setup",
      message: "The editor did not start: could not start `nope`: not found; check MP_DESKTOP_EDITOR.",
    };
    await user.keyboard("j");
    await user.keyboard("r");
    const alert = await screen.findByRole("alert", { name: "" });
    await waitFor(() => expect(alert).toHaveTextContent(/The editor did not open fixture-draft-1\.md: .*MP_DESKTOP_EDITOR/));
    expect(banner().querySelector('[data-status="error"]')).toHaveTextContent("fixture-draft-1.md did not open in the editor");
  });
});

describe("approve and demote", () => {
  it("a draft that does not parse is refused, and the alert names why and where", async () => {
    const { user } = renderApp(1400, brokenDraft);
    await shellReady();
    const list = await drafts(user);
    const row = within(list).getByRole("option", { name: /invalid: line 2: mapping values/ });
    expect(row.querySelector('[data-slot="draft-status"]')).toHaveTextContent("invalid");
    expect(row).toHaveAttribute("title", "line 2: mapping values are not allowed here");
    await user.keyboard("G");
    await user.keyboard("cA");
    await waitFor(() => expect(callsOf("draft_approve")).toEqual([{ account: "work", ids: ["broken"] }]));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Could not approve 1 draft; it keeps its status");
    expect(alert).toHaveTextContent("does not parse: line 2: mapping values are not allowed here (/fixture/work/drafts/broken.md)");
    expect(row.querySelector('[data-slot="draft-status"]')).toHaveTextContent("invalid");
  });
});

describe("the Drafts count", () => {
  it("is the same in the header, the sidebar and the list when a row is invalid (PERSO-383)", async () => {
    // Seven drafts that parse and one file that does not.
    const seed = () => {
      const [first] = mock.drafts.work.drafts;
      for (let i = 1; i <= 5; i++) {
        const id = `mp-test-perso-383-${i}`;
        mock.drafts.work.drafts.push({ ...first, id, selector: `mp://work/drafts/${id}`, path: `/fixture/work/drafts/${id}.md` });
      }
      brokenDraft();
    };
    const { user } = renderApp(1400, seed);
    await shellReady();
    const list = await drafts(user);
    await waitFor(() => expect(within(list).getAllByRole("option")).toHaveLength(8));
    const pane = screen.getByRole("region", { name: "Message list" });
    expect(within(pane).getByText("8 drafts (1 invalid)")).toBeInTheDocument();
    const sidebar = () => document.querySelector<HTMLElement>('[data-mailbox="work/drafts"]');
    await waitFor(() => expect(sidebar()?.getAttribute("aria-label")).toMatch(/^Drafts, 8 drafts\b/));
  });

  it("counts a broken file whose stem is a valid draft's id, which the list does not show, in the header as in the sidebar", async () => {
    // other.md holds the draft `broken`; broken.md does not parse.
    const seed = () => {
      const [first] = mock.drafts.work.drafts;
      mock.drafts.work.drafts.push({ ...first, id: "broken", selector: "mp://work/drafts/broken", path: "/fixture/work/drafts/other.md" });
      brokenDraft();
    };
    const { user } = renderApp(1400, seed);
    await shellReady();
    const list = await drafts(user);
    await waitFor(() => expect(within(list).getAllByRole("option")).toHaveLength(3));
    // The only row named `broken` is the valid draft: the file's ambiguous id gets no row.
    expect(within(list).getAllByRole("option").filter((o) => o.getAttribute("data-draft-id") === "broken")).toHaveLength(1);
    const sidebar = () => document.querySelector<HTMLElement>('[data-mailbox="work/drafts"]');
    await waitFor(() => expect(sidebar()?.getAttribute("aria-label")).toMatch(/^Drafts, 4 drafts\b/));
    const pane = screen.getByRole("region", { name: "Message list" });
    expect(within(pane).getByText("4 drafts (1 invalid, 1 not listed)")).toBeInTheDocument();
  });
});

describe("an invalid row's place", () => {
  it("two neighbouring drafts that break one after the other both keep their places (PERSO-382)", async () => {
    // z.md lists before a.md, whose path the skipped files sort first by.
    const seed = () => {
      const [first] = mock.drafts.work.drafts;
      mock.drafts.work.drafts.splice(
        1,
        0,
        { ...first, id: "zeta", selector: "mp://work/drafts/zeta", path: "/fixture/work/drafts/z.md", subject: "Zeta" },
        { ...first, id: "alpha", selector: "mp://work/drafts/alpha", path: "/fixture/work/drafts/a.md", subject: "Alpha" },
      );
    };
    const { user } = renderApp(1400, seed);
    await shellReady();
    const list = await drafts(user);
    const ids = () => within(list).getAllByRole("option").map((o) => o.getAttribute("data-draft-id"));
    await waitFor(() => expect(ids()).toEqual(["angebot-antwort", "zeta", "alpha", "offsite-note"]));
    act(() => simulateDraftInvalid("work", "zeta", "line 1: bad"));
    await waitFor(() => expect(ids()).toEqual(["angebot-antwort", "z", "alpha", "offsite-note"]));
    act(() => simulateDraftInvalid("work", "alpha", "line 1: bad"));
    await waitFor(() => expect(ids()).toContain("a"));
    expect(ids()).toEqual(["angebot-antwort", "z", "a", "offsite-note"]);
  });
});

describe("the draft preview", () => {
  it("shows the headers, the status, the validation and the body of the selected draft", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    const preview = await within(reader()).findByRole("article", { name: "Draft: Re: Angebot Dachsanierung" });
    expect(await within(preview).findByText("robin@example.com")).toBeInTheDocument();
    expect(within(preview).getByText("Valid")).toBeInTheDocument();
    expect(preview.querySelector('[data-slot="draft-status"]')).toHaveTextContent("draft");
    // A draft opens on its Markdown, whatever the reader mode; `tt` shows the send's HTML (PERSO-136).
    expect(preview.querySelector('[data-slot="draft-body"]')).toHaveTextContent("vielen Dank für das Angebot");
    expect(preview.querySelector('[data-slot="reader-frame"]')).toBeNull();
    expect(callsOf("draft_validate")).toContainEqual({ account: "work", id: "angebot-antwort" });

    await user.keyboard("j");
    const other = await within(reader()).findByRole("article", { name: "Draft: (no subject)" });
    expect(await within(other).findByText(/Not sendable: no recipient/)).toBeInTheDocument();
    expect(within(other).getByRole("list", { name: "Warnings" })).toHaveTextContent("the subject is empty");
  });

  it("reads a draft once under StrictMode, whose remount joins the reads on their way", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    const preview = await within(reader()).findByRole("article", { name: "Draft: Re: Angebot Dachsanierung" });
    await within(preview).findByText("Valid");
    const shown = { account: "work", id: "angebot-antwort" };
    for (const cmd of ["draft_preview", "draft_validate", "draft_attachments"]) {
      expect(callsOf(cmd).filter((c) => c?.id === shown.id), cmd).toEqual([shown]);
    }
  });

  it("Enter opens a draft's preview in the reader", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    await user.keyboard("{Enter}");
    await waitFor(() => expect(document.activeElement?.closest("[data-pane]")?.getAttribute("data-pane")).toBe("reader"));
    expect(await within(reader()).findByRole("article", { name: "Draft: Re: Angebot Dachsanierung" })).toBeInTheDocument();
    expect(callsOf("draft_preview")).toContainEqual({ account: "work", id: "angebot-antwort" });
  });

  it("a draft that does not parse shows why instead of a preview", async () => {
    const { user } = renderApp(1400, brokenDraft);
    await shellReady();
    await drafts(user);
    await user.keyboard("G");
    const preview = await within(reader()).findByRole("article", { name: "Draft: broken" });
    expect(within(preview).getByText("This draft does not parse")).toBeInTheDocument();
    expect(within(preview).getByText("line 2: mapping values are not allowed here")).toBeInTheDocument();
    // The top draft, selected when Drafts opened, was previewed; the broken one never is.
    expect(callsOf("draft_preview").some((c) => c?.id === "broken")).toBe(false);
  });

  it("Approve acts on the draft it shows, not on the marked drafts, and asks nothing", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    await user.keyboard("jv");
    expect(document.querySelector('[data-draft-id="offsite-note"]')).toHaveAttribute("aria-selected", "true");
    expect(document.querySelector('[data-draft-id="angebot-antwort"]')).toHaveAttribute("aria-selected", "false");
    await user.keyboard("k");
    const preview = await within(reader()).findByRole("article", { name: "Draft: Re: Angebot Dachsanierung" });
    await user.click(within(preview).getByRole("button", { name: "Approve" }));
    await waitFor(() => expect(callsOf("draft_approve")).toEqual([{ account: "work", ids: ["angebot-antwort"] }]));
    expect(screen.queryByRole("dialog")).toBeNull();
  });
});

describe("the reader toolbar", () => {
  it("Reply, Reply all and Forward act on the open message", async () => {
    const { user } = renderApp();
    await shellReady();
    await user.keyboard("jj{Enter}");
    const toolbar = await within(reader()).findByRole("toolbar", { name: "Message actions" });
    await user.click(within(toolbar).getByRole("button", { name: "Reply all" }));
    await waitFor(() => expect(callsOf("draft_reply")).toEqual([{ account: "work", row_id: 1002, all: true, headers: null }]));
    await user.click(within(toolbar).getByRole("button", { name: "Forward" }));
    expect(await screen.findByRole("dialog", { name: "Forward" })).toBeInTheDocument();
  });
});

describe("compose helpers", () => {
  it("names a new draft after the time and the subject, as the TUI wizard does", () => {
    const at = new Date(2026, 8, 30, 9, 5, 7);
    expect(draftName("Re: Angebot / Dach?", at)).toBe("draft-2026-09-30-090507-re-angebot-dach");
    expect(draftName("", at)).toBe("draft-2026-09-30-090507");
  });

  it("builds the forward subject by mp_core's rule and trims recipient separators", () => {
    expect(fwdSubject("Hello")).toBe("FW: Hello");
    for (const kept of ["FW: Hello", "fwd: Hello", "Fwd:Hello", "WG: Hallo"]) expect(fwdSubject(kept)).toBe(kept);
    expect(fwdSubject("Fwdx")).toBe("FW: Fwdx");
    expect(normalizeRecipients("a@example.com, b@example.com, ")).toBe("a@example.com, b@example.com");
  });
});

describe("while a draft is being sent", () => {
  const BUSY = "That draft is being sent; it cannot change until the send ends";

  async function sending(user: User) {
    await drafts(user);
    await user.keyboard("x");
    await screen.findByRole("dialog", { name: "Draft is not approved. Approve and send?" });
    await user.keyboard("y");
    await waitFor(() => expect(document.querySelector('[data-draft-id="angebot-antwort"]')).toHaveAttribute("data-sending", "true"));
  }

  it.each(["d", "cA", "cD", "e", "ce", "x"])("%s on the sending draft is refused with a notice", async (keys) => {
    const { user } = renderApp();
    await shellReady();
    await sending(user);
    expect(screen.queryByText(BUSY)).toBeNull();
    await user.keyboard(keys);
    expect(await screen.findByText(BUSY)).toBeInTheDocument();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(callsOf("draft_discard")).toEqual([]);
    expect(callsOf("draft_approve")).toEqual([]);
    expect(callsOf("draft_demote")).toEqual([]);
    expect(callsOf("draft_path")).toEqual([]);
    expect(mock.editorOpens).toEqual([]);
    expect(callsOf("send_draft")).toHaveLength(1);
  });

  it("the other draft is not held up, and the settle frees the sent one", async () => {
    const { user } = renderApp();
    await shellReady();
    await sending(user);
    await user.keyboard("j");
    await user.keyboard("cA");
    await waitFor(() => expect(callsOf("draft_approve")).toEqual([{ account: "work", ids: ["offsite-note"] }]));
    act(() => emitEnvelope("operation.finished", { operation_id: "fixture-send-1", state: "cancelled", error: { code: -32008, message: "operation_cancelled" } }));
    await user.keyboard("k");
    await user.keyboard("e");
    await waitFor(() => expect(mock.editorOpens).toEqual(["/fixture/work/drafts/angebot-antwort.md"]));
  });
});

describe("a draft's attachments", () => {
  it("ta opens the path dialog, which keeps a missing file open and attaches an existing one", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    await within(reader()).findByRole("article", { name: "Draft: Re: Angebot Dachsanierung" });
    await user.keyboard("ta");
    const dialog = await screen.findByRole("dialog", { name: "Attach file" });
    expect(dialog).toHaveAccessibleDescription("To the draft Re: Angebot Dachsanierung");
    const field = within(dialog).getByRole("textbox", { name: "File" });
    await waitFor(() => expect(field).toHaveFocus());
    expect(field).toHaveAccessibleDescription(/Browse opens the system picker/);
    await user.keyboard("~/nope.pdf{Enter}");
    expect(await within(dialog).findByRole("alert")).toHaveTextContent("No such file: ~/nope.pdf");
    await user.clear(field);
    await user.keyboard("~/Documents/report.pdf{Enter}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(callsOf("draft_attach")).toEqual([
      { account: "work", id: "angebot-antwort", path: "~/nope.pdf" },
      { account: "work", id: "angebot-antwort", path: "~/Documents/report.pdf" },
    ]);
    const activity = screen.getByRole("region", { name: "Activity" });
    expect(activity).toHaveTextContent("Attached ~/Documents/report.pdf to angebot-antwort");
    // The watcher's draft.changed reads the list again.
    const list = await within(reader()).findByRole("list", { name: "Attachments" });
    expect(within(list).getAllByRole("listitem").map((li) => li.textContent)).toEqual(["~/Documents/report.pdf"]);
  });

  it("Browse attaches a file the native picker chose, under ~ as the draft keeps it, and a path outside home as picked", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    await within(reader()).findByRole("article", { name: "Draft: Re: Angebot Dachsanierung" });
    await user.keyboard("ta");
    const dialog = await screen.findByRole("dialog", { name: "Attach file" });
    const field = within(dialog).getByRole("textbox", { name: "File" });
    mock.picked = `${MOCK_HOME}/Documents/report.pdf`;
    await user.click(within(dialog).getByRole("button", { name: "Browse for a file" }));
    await waitFor(() => expect(field).toHaveValue("~/Documents/report.pdf"));
    expect(mock.pickerCalls).toEqual([{ directory: false, multiple: false, title: "Attach file", defaultPath: undefined }]);
    expect(within(dialog).getByRole("button", { name: "Attach" })).toHaveFocus();
    await user.keyboard("{Enter}");
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(callsOf("draft_attach")).toEqual([{ account: "work", id: "angebot-antwort", path: "~/Documents/report.pdf" }]);

    await user.keyboard("ta");
    const again = await screen.findByRole("dialog", { name: "Attach file" });
    mock.picked = "/gone/old.pdf";
    await user.click(within(again).getByRole("button", { name: "Browse for a file" }));
    await waitFor(() => expect(within(again).getByRole("textbox", { name: "File" })).toHaveValue("/gone/old.pdf"));
  });

  it("the preview lists the entries in order, opens one, flags a missing one and removes one", async () => {
    const { user } = renderApp(1400, () => {
      mock.draftAttachments["work/angebot-antwort"] = ["~/Documents/report.pdf", "/gone/old.pdf", `${MOCK_HOME}/Documents/plan.pdf`];
    });
    await shellReady();
    await drafts(user);
    const list = await within(reader()).findByRole("list", { name: "Attachments" });
    const rows = within(list).getAllByRole("listitem");
    expect(rows.map((li) => li.querySelector(".font-mono")?.textContent)).toEqual([
      "~/Documents/report.pdf",
      "/gone/old.pdf",
      `${MOCK_HOME}/Documents/plan.pdf`,
    ]);
    expect(rows[1].querySelector('[data-slot="attachment-missing"]')).toHaveTextContent("missing");
    expect(within(rows[1]).getByRole("button", { name: "Open /gone/old.pdf" })).toBeDisabled();
    await user.click(within(rows[2]).getByRole("button", { name: `Open ${MOCK_HOME}/Documents/plan.pdf` }));
    await waitFor(() => expect(callsOf("draft_attachment_open")).toEqual([{ account: "work", id: "angebot-antwort", index: 2 }]));
    expect(mock.opened).toEqual([`${MOCK_HOME}/Documents/plan.pdf`]);
    await user.click(within(rows[1]).getByRole("button", { name: "Remove /gone/old.pdf" }));
    await waitFor(() => expect(callsOf("draft_attachment_remove")).toEqual([{ account: "work", id: "angebot-antwort", index: 1 }]));
    // The watcher's draft.changed reads the list again, into a new element.
    await waitFor(() =>
      expect(
        within(within(reader()).getByRole("list", { name: "Attachments" }))
          .getAllByRole("listitem")
          .map((li) => li.querySelector(".font-mono")?.textContent),
      ).toEqual([
        "~/Documents/report.pdf",
        `${MOCK_HOME}/Documents/plan.pdf`,
      ]),
    );
  });

  it("to on a draft picks among its files; ta outside Drafts and ts on a draft say why not", async () => {
    const { user } = renderApp(1400, () => {
      mock.draftAttachments["work/angebot-antwort"] = ["~/Documents/report.pdf", "~/Documents/plan.pdf"];
    });
    await shellReady();
    await user.keyboard("ta");
    expect(await screen.findByText("Attach file (t a) is only available in Drafts")).toBeInTheDocument();
    await drafts(user);
    await within(reader()).findByRole("list", { name: "Attachments" });
    await user.keyboard("ts");
    expect(await screen.findByText("A draft's attachments are files already; t o opens one")).toBeInTheDocument();
    await user.keyboard("to");
    const picker = await screen.findByRole("dialog", { name: "Open attachment" });
    await user.click(within(picker).getByRole("button", { name: "Open ~/Documents/plan.pdf" }));
    await waitFor(() => expect(callsOf("draft_attachment_open")).toEqual([{ account: "work", id: "angebot-antwort", index: 1 }]));
    expect(callsOf("attachment_open")).toEqual([]);
  });

  it("the preview shows a folder entry as a folder of the files its send attaches and opens one (PERSO-215)", async () => {
    const folder = `${MOCK_HOME}/Documents/anlagen`;
    const { user } = renderApp(1400, () => {
      mock.files.add(`${folder}/a.txt`);
      mock.files.add(`${folder}/b.txt`);
      mock.draftAttachments["work/angebot-antwort"] = ["~/Documents/anlagen"];
    });
    await shellReady();
    await drafts(user);
    const list = await within(reader()).findByRole("list", { name: "Attachments" });
    const [row] = within(list).getAllByRole("listitem");
    expect(row.querySelector('[data-slot="attachment-missing"]')).toBeNull();
    expect(row.querySelector('[data-slot="attachment-folder"]')).toHaveTextContent("2 files");
    expect(within(row).getByLabelText("Folder")).toBeInTheDocument();
    await user.click(within(row).getByRole("button", { name: "Open ~/Documents/anlagen" }));
    const picker = await screen.findByRole("dialog", { name: "Open attachment" });
    await user.click(within(picker).getByRole("button", { name: "Open ~/Documents/anlagen/b.txt" }));
    await waitFor(() => expect(callsOf("draft_attachment_open")).toEqual([{ account: "work", id: "angebot-antwort", index: 0, file: 1 }]));
    expect(mock.opened).toEqual([`${folder}/b.txt`]);
  });

  it("the preview's Attach file button opens the same dialog", async () => {
    const { user } = renderApp();
    await shellReady();
    await drafts(user);
    const preview = await within(reader()).findByRole("article", { name: "Draft: Re: Angebot Dachsanierung" });
    await user.click(within(preview).getByRole("button", { name: "Attach file" }));
    expect(await screen.findByRole("dialog", { name: "Attach file" })).toBeInTheDocument();
  });
});
