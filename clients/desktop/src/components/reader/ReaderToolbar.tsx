import {
  Archive,
  Ban,
  ChevronDown,
  Copy,
  FileDown,
  FolderInput,
  Forward,
  Globe,
  Mail,
  MailOpen,
  Paperclip,
  Reply,
  ReplyAll,
  Star,
  StarOff,
  Trash2,
} from "lucide-react";
import { memo, useLayoutEffect, useRef, type RefObject } from "react";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import { copyFromMessage } from "@/app/interop";
import { openMessageTarget, runMutation, type MutationActionId } from "@/app/actions";
import * as compose from "@/app/compose";
import { exportMessage, openHtml } from "@/app/attachments";
import { openBlockSender } from "@/app/senders";
import { READER_MODE_LABELS, READER_MODES, saveReaderMode } from "@/app/readerMode";
import { useAppSelector, useDispatch, useGetState } from "@/app/store";
import { targetKey, type AppState } from "@/app/state";
import type { MessageMeta } from "@/lib/gui-types";

/**
 * The open message's actions, the same the keys run: Reply and Reply all
 * open the editor on the new draft, Forward and Forward as attachment ask
 * for the recipients first, Archive and Delete ask first, Move opens the
 * picker. They act on this message only, whatever the list has marked. Open
 * in browser hands the daemon's rendition to the default browser, and Export
 * .eml opens the Export dialog (`te`, PERSO-174), and Block sender the chooser
 * between its address and its domain (`B`, PERSO-261). Copy is a menu of the sender's
 * address, the `mp://` link (what `y` copies) and the subject. HTML | Text
 * is the reader mode (`tt`), the current one pressed.
 *
 * A move to the next message renders the toolbar and only the buttons whose
 * label changes with it (Flag, Mark read): every action reads the state, the
 * open message and its headers when it runs, so the other buttons keep their
 * props and are skipped.
 */
export const ReaderToolbar = memo(function ReaderToolbar({ meta }: { meta: MessageMeta }) {
  const busy = useAppSelector(targetBusy, Object.is);
  // The headers the Copy menu copies from: the ones shown, read when it runs.
  const shown = useRef(meta);
  useLayoutEffect(() => {
    shown.current = meta;
  });
  const read = meta.flags.includes("read");
  const flagged = meta.flags.includes("flagged");
  return (
    <div
      role="toolbar"
      aria-label="Message actions"
      aria-busy={busy || undefined}
      className="flex flex-wrap items-center gap-1 border-b border-border px-4 py-1.5"
    >
      <LeadActions />
      <FlagButton flagged={flagged} />
      <ReadButton read={read} />
      <TailActions />
      <ModeGroup />
      <CopyMenu meta={shown} />
    </div>
  );
});

/** A mutation of the open message is still running. */
function targetBusy(s: AppState): boolean {
  const target = openMessageTarget(s);
  return target !== null && targetKey(target) in s.pending;
}

/** Runs `id` on the open message as the state holds it now. */
function useRun(): (id: MutationActionId) => void {
  const getState = useGetState();
  const dispatch = useDispatch();
  return (id) => {
    const s = getState();
    const target = openMessageTarget(s);
    if (target) runMutation(id, [target], s, dispatch, false);
  };
}

const LeadActions = memo(function LeadActions() {
  const getState = useGetState();
  const dispatch = useDispatch();
  const run = useRun();
  const src = () => {
    const s = getState();
    const target = openMessageTarget(s);
    return target ? compose.rowSource(s, target) : null;
  };
  return (
    <>
      <Button size="sm" variant="ghost" title="Reply (r)" onClick={() => compose.reply(src(), false, dispatch)}>
        <Reply aria-hidden="true" />
        Reply
      </Button>
      <Button size="sm" variant="ghost" title="Reply all (ca)" onClick={() => compose.reply(src(), true, dispatch)}>
        <ReplyAll aria-hidden="true" />
        Reply all
      </Button>
      <Button size="sm" variant="ghost" title="Forward (cf)" onClick={() => compose.forward(src(), dispatch)}>
        <Forward aria-hidden="true" />
        Forward
      </Button>
      <Button size="sm" variant="ghost" title="Forward as attachment (cF)" onClick={() => compose.forward(src(), dispatch, true)}>
        <Paperclip aria-hidden="true" />
        Forward as attachment
      </Button>
      <Button size="sm" variant="ghost" title="Archive (a)" onClick={() => run("archive")}>
        <Archive aria-hidden="true" />
        Archive
      </Button>
      <Button size="sm" variant="ghost" title="Delete (d)" onClick={() => run("delete")}>
        <Trash2 aria-hidden="true" />
        Delete
      </Button>
      <Button size="sm" variant="ghost" title="Move to mailbox (M)" onClick={() => run("move")}>
        <FolderInput aria-hidden="true" />
        Move
      </Button>
    </>
  );
});

const FlagButton = memo(function FlagButton({ flagged }: { flagged: boolean }) {
  const run = useRun();
  return (
    <Button size="sm" variant="ghost" title="Toggle flag (*)" onClick={() => run("toggle_flag")}>
      {flagged ? <StarOff aria-hidden="true" /> : <Star aria-hidden="true" />}
      {flagged ? "Unflag" : "Flag"}
    </Button>
  );
});

const ReadButton = memo(function ReadButton({ read }: { read: boolean }) {
  const run = useRun();
  return (
    <Button size="sm" variant="ghost" title="Toggle read (u)" onClick={() => run("toggle_read")}>
      {read ? <Mail aria-hidden="true" /> : <MailOpen aria-hidden="true" />}
      {read ? "Mark unread" : "Mark read"}
    </Button>
  );
});

const TailActions = memo(function TailActions() {
  const getState = useGetState();
  const dispatch = useDispatch();
  return (
    <>
      <Button size="sm" variant="ghost" title="Open HTML in browser (t b)" onClick={() => void openHtml(getState(), dispatch)}>
        <Globe aria-hidden="true" />
        Open in browser
      </Button>
      <Button size="sm" variant="ghost" title="Export message as .eml (t e)" onClick={() => exportMessage(getState(), dispatch)}>
        <FileDown aria-hidden="true" />
        Export .eml
      </Button>
      <Button size="sm" variant="ghost" title="Block the sender (B)" onClick={() => void openBlockSender(getState(), dispatch)}>
        <Ban aria-hidden="true" />
        Block sender
      </Button>
    </>
  );
});

const ModeGroup = memo(function ModeGroup() {
  const dispatch = useDispatch();
  const current = useAppSelector((s) => s.readerMode, Object.is);
  return (
    <div role="group" aria-label="Reader mode" className="flex">
      {READER_MODES.map((mode, i) => (
        <Button
          key={mode}
          size="sm"
          variant="outline"
          title={`${mode === "html" ? "Show the HTML version" : "Show the plain text"} (t t)`}
          aria-pressed={current === mode}
          className={i === 0 ? "rounded-r-none" : "-ml-px rounded-l-none"}
          onClick={() => void saveReaderMode(dispatch, mode)}
        >
          {READER_MODE_LABELS[mode]}
        </Button>
      ))}
    </div>
  );
});

const CopyMenu = memo(function CopyMenu({ meta }: { meta: RefObject<MessageMeta> }) {
  const dispatch = useDispatch();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger render={<Button size="sm" variant="ghost" title="Copy from this message" />}>
        <Copy aria-hidden="true" />
        Copy
        <ChevronDown aria-hidden="true" />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-auto">
        <DropdownMenuItem onClick={() => copyFromMessage(meta.current, "sender", dispatch)}>Copy sender address</DropdownMenuItem>
        <DropdownMenuItem onClick={() => copyFromMessage(meta.current, "link", dispatch)}>Copy link (mp://)</DropdownMenuItem>
        <DropdownMenuItem onClick={() => copyFromMessage(meta.current, "subject", dispatch)}>Copy subject</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
});
