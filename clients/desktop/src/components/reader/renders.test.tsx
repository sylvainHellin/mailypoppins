// What a cursor move and an unrelated change render under the reader (the
// desktop perf campaign, unit F3b): the reader's components read the slice
// they show, so a move renders the pane, its header, its body and its
// toolbar once each, and none of the toolbar's buttons whose state is the
// same for the next message; a read ahead of a neighbour, an operation's
// progress or a status tick renders nothing under the reader.

import { act, render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, type ReactNode } from "react";
import { describe, expect, it } from "vitest";
import App from "@/App";
import { initialState } from "@/app/state";
import { StoreProvider } from "@/app/store";
import { ReaderBody, ReaderText } from "@/components/reader/ReaderBody";
import { ReaderHeader } from "@/components/reader/ReaderHeader";
import type { MessageMeta } from "@/lib/gui-types";
import { renderApp, shellReady } from "@/test/render";
import { countRenders, type Renders } from "@/test/renders";
import { flatState } from "@/test/prefs";
import { setWidth } from "@/test/setup";
import { emitEnvelope, mock, resetMock } from "@/test/tauri-mock";

type Row = (typeof mock.rows)["work"]["inbox"][number];

/** `n` rows of `work/inbox`, each its own conversation, an hour apart. */
function bigInbox(n: number): void {
  const proto = mock.rows.work.inbox[0];
  const rows: Row[] = [];
  let t = Date.UTC(2030, 0, 1);
  for (let i = 1; i <= n; i++) {
    t -= 3_600_000;
    const d = new Date(t).toISOString().slice(0, 19);
    rows.push({
      ...proto,
      id: 60_000 + i,
      uid: 60_000 + i,
      message_id: `<reader-renders-${i}@fixture.example>`,
      selector: `mp://work/inbox/reader-renders-${i}@fixture.example`,
      from: `Sender ${i} <sender${i}@example.com>`,
      subject: `Message ${i}`,
      date_sort: d,
      date_display: d,
      flags: { seen: true, answered: false, forwarded: false, flagged: false },
      has_attachments: false,
      is_invite: false,
    } as Row);
  }
  mock.rows.work.inbox = [...rows, ...mock.rows.work.inbox];
}

const cursorPos = () => Number(document.querySelector('[role="option"][data-cursor="true"]')?.getAttribute("aria-posinset"));
const settle = () => act(() => new Promise((r) => setTimeout(r, 300)));
const reader = () => screen.getByRole("complementary", { name: "Reader" });

const MODES = [
  { mode: "flat", initial: flatState, label: () => `${mock.rows.work.inbox.length} messages` },
  { mode: "conversation", initial: () => initialState(), label: () => "208 conversations" },
] as const;

/** The app on a 200-row inbox, the cursor on a row whose message the reader shows. */
async function onTheList(mode: (typeof MODES)[number]) {
  resetMock();
  bigInbox(200);
  setWidth(1400);
  const user = userEvent.setup();
  render(<App initial={mode.initial()} />);
  await shellReady();
  await waitFor(() => expect(screen.getByText(mode.label())).toBeInTheDocument());
  await user.keyboard("j");
  await waitFor(() => expect(cursorPos()).toBeGreaterThan(0));
  await waitFor(() => expect(within(reader()).getByRole("toolbar", { name: "Message actions" })).toBeInTheDocument());
  await settle();
  return { user };
}

/** The renders of one `j`, until the reader has shown the new message and read ahead the next. */
async function oneMove(user: ReturnType<typeof userEvent.setup>): Promise<Renders> {
  const from = cursorPos();
  const stop = countRenders();
  await user.keyboard("j");
  await waitFor(() => expect(cursorPos()).toBe(from + 1));
  await waitFor(() => expect(within(reader()).getByRole("article", { name: `Message ${from + 1}` })).toBeInTheDocument());
  await settle();
  return stop();
}

/**
 * The toolbar's buttons that read the same for every message of the inbox,
 * by their icon. "Forward as attachment" is left out by its `Paperclip`: the
 * header shows the same icon by the next message's attachments, which a move
 * renders.
 */
const STEADY = ["Reply", "ReplyAll", "Forward", "Archive", "Trash", "FolderInput", "Globe", "FileDown", "Ban", "Copy", "ChevronDown"];
/** What sits under the reader and shows no message's own value. */
const STEADY_PARTS = ["NoteBand", "DropdownMenu", "DropdownMenuTrigger", "DropdownMenuContent", "MenuRoot"];
const READER = ["ReaderPane", "ReaderToolbar", "ReaderHeader", "ReaderBody", "NoteBand", "InviteCard", "EventCard"];

describe.each(MODES)("a cursor move in the $mode list", (mode) => {
  it("renders the reader's content once each, and not twice for the read ahead", async () => {
    const { user } = await onTheList(mode);
    const r = await oneMove(user);
    for (const name of ["ReaderPane", "ReaderToolbar", "ReaderHeader", "ReaderBody"]) {
      expect([name, r.count(name)]).toEqual([name, 1]);
    }
  });

  it("renders none of the toolbar's buttons whose state did not change", async () => {
    const { user } = await onTheList(mode);
    const r = await oneMove(user);
    for (const name of [...STEADY, ...STEADY_PARTS]) {
      expect([name, r.count(name)]).toEqual([name, 0]);
    }
  });

  it("renders nothing under the reader when only an operation's progress changes", async () => {
    await onTheList(mode);
    const stop = countRenders();
    act(() => emitEnvelope("operation.progress", { operation_id: "op-reader", phase: "fetch", done: 3, total: 10 }));
    await settle();
    const r = stop();
    for (const name of READER) expect([name, r.count(name)]).toEqual([name, 0]);
  });
});

// The pane renders on a move and on a change of its own slice; its header
// and body, given the same props, stay as they are. The tests above cannot
// tell: a move hands them new props, and a change outside the pane's slice
// does not render the pane.
describe("the reader's header and body, given the same props as before", () => {
  const META: MessageMeta = {
    row_id: 1,
    html_url: "mpmsg://localhost/work/1",
    selector: "mp://work/inbox/1",
    account: "work",
    mailbox: "INBOX",
    message_id: "<1@x.example>",
    from: "Jane Doe <jane@x.example>",
    to: "robin@y.example",
    cc: null,
    subject: "Angebot",
    date: null,
    flags: [],
    invite: false,
    attachments: [],
  };
  let again = () => {};
  /** Renders `draw()` afresh each time `again()` is called. */
  function Parent({ draw }: { draw: () => ReactNode }) {
    const [, rerender] = useState(0);
    again = () => rerender((n) => n + 1);
    return <>{draw()}</>;
  }

  it.each([
    ["ReaderHeader", () => <ReaderHeader meta={META} />],
    ["ReaderBody", () => <ReaderBody htmlUrl={META.html_url} bodyRev={0} subject={META.subject} />],
    [
      "ReaderText",
      () => <ReaderText instance="fixture-instance-1" account="work" rowId={1} messageId={META.message_id} version={1} bodyRev={0} subject={META.subject} />,
    ],
  ])("%s does not render again when its parent does", async (name, draw) => {
    resetMock();
    render(
      <StoreProvider>
        <Parent draw={draw} />
      </StoreProvider>,
    );
    await settle();
    const stop = countRenders();
    act(() => again());
    await settle();
    const r = stop();
    expect(r.count("Parent")).toBe(1);
    expect([name, r.count(name)]).toEqual([name, 0]);
  });
});

describe("the invitation card", () => {
  it("renders nothing when only an operation's progress changes", async () => {
    resetMock();
    const { user } = renderApp(1400);
    await shellReady();
    await user.keyboard("G");
    await within(reader()).findByRole("region", { name: "Invitation" });
    await settle();
    const stop = countRenders();
    act(() => emitEnvelope("operation.progress", { operation_id: "op-invite", phase: "fetch", done: 3, total: 10 }));
    await settle();
    const r = stop();
    for (const name of READER) expect([name, r.count(name)]).toEqual([name, 0]);
  });
});
