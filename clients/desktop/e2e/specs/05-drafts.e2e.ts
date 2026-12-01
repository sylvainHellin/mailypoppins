// Drafts keep the order they were created in (PERSO-314): an editor save and
// an approval both rewrite the file, and neither the Drafts list nor a
// conversation moves the draft. A key written twice in the frontmatter
// (PERSO-343): the row and the refused approval name mp-core's reason and the
// line of the second copy, once.
//
// The fixture reads the files with mp-core's parser and words the refusal
// itself, the line inside the sentence (`Failed to parse frontmatter: line N:
// ...`), where the daemon's `draft.approve` puts it in front; the specs read
// the reason and the line, not where the line stands.

import { $, $$, browser, expect } from "@wdio/globals";
import { writeFileSync } from "node:fs";
import { draftFile, invoke, openMailbox, press, row, shot, simulate } from "../helpers.ts";

const OFFSITE = "<team-offsite-in-october-1007@fixture.example>";
const wizard = () => $('[data-slot="compose-wizard"][data-kind="new"]');
const draftRow = (id: string) => $(`[role="listbox"] [role="option"][data-draft-id="${id}"]`);

/** cn with an inline Body: a draft of `work` that skips the editor. */
async function create(subject: string): Promise<void> {
  await openMailbox("Inbox");
  await press("c", "n");
  await wizard().waitForDisplayed();
  await wizard().$('[data-field="to"]').setValue("kim@example.com");
  await wizard().$('[data-field="subject"]').setValue(subject);
  await wizard().$('[data-field="body"]').setValue("Body.");
  await wizard().$("[data-submit]").click();
  await wizard().waitForDisplayed({ reverse: true });
}

/** The id of the draft of the open Drafts list whose row names `subject`. */
async function idOf(subject: string): Promise<string> {
  const id = await row(subject).getAttribute("data-draft-id");
  if (!id) throw new Error(`no Drafts row names "${subject}"`);
  return id;
}

/** e on the draft `id` of the open Drafts list: the editor the next `editor_save` saves. */
async function edit(id: string): Promise<void> {
  await draftRow(id).click();
  await press("e");
  await $(`[data-slot="editing-banner"] [data-editing="${id}"]`).waitForExist();
}

/** The ids of the Drafts rows as the window shows them, top to bottom. */
function shown(): Promise<(string | null)[]> {
  return $$('[role="listbox"][aria-label="Drafts messages"] [role="option"]').map((r) => r.getAttribute("data-draft-id"));
}

/** The ids of the drafts `draft.list` answers for `work`, in its order. */
async function listed(): Promise<string[]> {
  const list = await invoke<{ listing: { drafts: { id: string }[] } }>("list_messages", { account: "work", mailbox: "drafts" });
  return list.listing.drafts.map((d) => d.id);
}

describe("drafts keep their creation order (PERSO-314)", () => {
  it("an editor save of one draft and the approval of another leave the Drafts list as it was", async () => {
    for (const name of ["a", "b", "c"]) {
      await create(`E2E order ${name}`);
      // The frontmatter date counts seconds, and the three are to differ by it.
      await browser.pause(1100);
    }
    await openMailbox("Drafts");
    const before = await listed();
    const [a, b, c] = await Promise.all(["a", "b", "c"].map((name) => idOf(`E2E order ${name}`)));
    expect(before.slice(0, 3)).toEqual([c, b, a]);
    await shot("PERSO-314-desktop-before");

    await edit(b);
    await simulate("editor_save");
    expect(draftFile("work", "E2E order b").text).toContain("A line the fixture's editor added.");
    await draftRow(a).click();
    await press("c", "A");
    await expect(draftRow(a)).toHaveAttribute("aria-label", ", approved, ", { containing: true });

    // The oldest file is now the last written, the middle one the second last.
    expect(await listed()).toEqual(before);
    await openMailbox("Inbox");
    await openMailbox("Drafts");
    expect((await shown()).slice(0, before.length)).toEqual(before);
    await shot("PERSO-314-desktop-after");
  });

  it("a draft written between two messages of a conversation stays between them after a save", async () => {
    // The canned thread's draft, dated after the question (26 Sep 13:15) and the
    // agenda (15:02) and before the reply (27 Sep 09:20).
    const note = draftFile("work", "id: offsite-note");
    writeFileSync(note.path, note.text.replace(/^date: .*$/m, "date: 2026-09-26T18:00:00Z"));
    const members = () => $$('[role="option"][data-member]').map((m) => m.getAttribute("data-member"));
    const expand = async () => {
      await openMailbox("Inbox");
      const header = $(`[role="option"][data-thread-id="${OFFSITE}"]`);
      await header.click();
      if ((await header.getAttribute("aria-expanded")) !== "true") await press("l");
      await $('[role="option"][data-member="draft:offsite-note"]').waitForExist();
    };
    const order = ["row:1000", "draft:offsite-note", "row:1010", "row:1007"];
    await expand();
    expect(await members()).toEqual(order);
    await shot("PERSO-314-desktop-thread-before");

    await openMailbox("Drafts");
    await edit("offsite-note");
    await simulate("editor_save");
    expect(draftFile("work", "id: offsite-note").text).toContain("A line the fixture's editor added.");
    await expand();
    expect(await members()).toEqual(order);
    await shot("PERSO-314-desktop-thread-after");
  });
});

describe("a key written twice in the frontmatter (PERSO-343)", () => {
  const REASON = 'the key "attachments" is written more than once';
  let stem = "";
  let line = "";

  it("marks the draft's row invalid with the reason and the line of the second copy", async () => {
    await create("E2E duplicate key");
    await openMailbox("Drafts");
    await edit(await idOf("E2E duplicate key"));
    const draft = draftFile("work", "E2E duplicate key");
    const twice = draft.text.replace(/^attachments:.*$/m, "attachments:\nattachments:");
    expect(twice).not.toEqual(draft.text);
    writeFileSync(draft.path, twice);
    await simulate("editor_save");
    stem = draft.stem;
    line = `line ${twice.split("\n").lastIndexOf("attachments:") + 1}`;

    const broken = draftRow(stem);
    await broken.waitForExist();
    const why = (await broken.getAttribute("title")) ?? "";
    expect(why).toContain("Failed to parse frontmatter");
    expect(why).toContain(REASON);
    expect(why.split(line)).toHaveLength(2);
    await expect(broken).toHaveAttribute("aria-label", `, invalid: ${why}`, { containing: true });
    await broken.click();
    await shot("PERSO-343-desktop-row");
  });

  it("refuses its approval with the same reason and line", async () => {
    await draftRow(stem).click();
    await press("c", "A");
    const alert = $('//*[@role="alert"][contains(., "Could not approve 1 draft")]');
    await alert.waitForDisplayed();
    const text = await alert.getText();
    expect(text).toContain("does not parse: ");
    expect(text).toContain("Failed to parse frontmatter");
    expect(text).toContain(REASON);
    expect(text.split(line)).toHaveLength(2);
    await expect(draftRow(stem)).toHaveAttribute("aria-label", ", invalid: ", { containing: true });
    await shot("PERSO-343-desktop-approve");
  });
});
