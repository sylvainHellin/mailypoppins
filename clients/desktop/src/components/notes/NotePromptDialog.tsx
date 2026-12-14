// The note prompt (`n`, PERSO-315), the TUI's: one line of free text, the
// instruction the agent reads. A note still open or handed off opens on its
// text; a done note shows its result above an empty field, so what is typed
// is a new instruction. Enter saves, ⌘S (Ctrl+S) saves and then sends the
// open notes to the agent (PERSO-428), Escape cancels. Enter on an empty
// field clears the note the mail has, and is refused when it has none.

import { useEffect, useRef, useState } from "react";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Kbd } from "@/components/ui/kbd";
import { Dialog, DialogContent, DialogDescription, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { dropNote, handOffNotes, saveNote } from "@/app/noteActions";
import { noteInstruction } from "@/app/notes";
import type { NotePrompt } from "@/app/state";
import { useDispatch, useGetState } from "@/app/store";

export type NotePromptDialogProps = { prompt: NotePrompt | null };

export const NOTE_TEXT_ID = "mp-note-text";

/**
 * The dialog's field takes the keys while it is open. Escape closes, back to
 * the notes list when the prompt came from it; Backspace on an empty field
 * does nothing, so holding it on a pre-filled line never deletes the note.
 */
export function NotePromptDialog({ prompt }: NotePromptDialogProps) {
  const dispatch = useDispatch();
  const getState = useGetState();
  const textRef = useRef<HTMLInputElement>(null);
  const open = prompt !== null;
  const [text, setText] = useState(prompt?.text ?? "");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  // A new prompt starts from what it holds, the field focused.
  useEffect(() => {
    setText(prompt?.text ?? "");
    setBusy(false);
    setError(null);
    if (prompt) queueMicrotask(() => textRef.current?.focus());
  }, [prompt]);

  const close = () => dispatch({ type: "overlay", overlay: prompt?.returnTo ?? null });

  const latest = useRef({ prompt, busy });
  latest.current = { prompt, busy };

  const clear = async () => {
    const { prompt: p, busy: b } = latest.current;
    if (!p?.editing || b) return;
    setBusy(true);
    const out = await dropNote(p.editing, dispatch);
    setBusy(false);
    if (out.ok) close();
    else setError(out.error);
  };

  /** Saves the line; with `send`, then sends the open notes. An empty line clears the note, or is refused. */
  const save = async (line: string, send: boolean) => {
    const { prompt: p, busy: b } = latest.current;
    if (!p || b) return;
    const trimmed = line.trim();
    if (!trimmed) {
      if (!p.editing) return setError("Type the instruction, or Escape to cancel");
      if (send) return setError("Type the instruction to send; an empty Enter clears the note");
      return void clear();
    }
    setBusy(true);
    const out = await saveNote(p, trimmed, dispatch);
    setBusy(false);
    if (!out.ok) return setError(out.error);
    if (send) handOffNotes(getState(), dispatch);
  };

  const editing = prompt?.editing ?? null;
  const done = editing?.state === "done" ? editing : null;

  return (
    <Dialog open={open} onOpenChange={(o) => !o && close()}>
      <DialogContent initialFocus={textRef} data-slot="note-prompt" className="sm:max-w-lg">
        <DialogHeader>
          <DialogTitle>Note</DialogTitle>
          <DialogDescription>
            {prompt?.selectors.length === 0 && !editing?.selector ? "A note asking the agent for " : "A note for the agent on "}
            <span className="font-medium text-foreground">{prompt?.title}</span>
            {prompt && prompt.selectors.length > 1 ? ", the same note on each" : ""}. The agent drafts, never sends.
          </DialogDescription>
        </DialogHeader>
        <div className="flex flex-col gap-3">
          {done ? (
            <div data-slot="note-done" className="flex flex-col gap-2 text-sm">
              <p>
                <span className="text-muted-foreground">Instruction: </span>
                {noteInstruction(done) || "(none)"}
              </p>
              <p>
                <span className="text-muted-foreground">Done: </span>
                {done.result ?? ""}
              </p>
              <div className="flex items-center gap-2">
                <Button variant="outline" size="sm" disabled={busy} onClick={() => void clear()}>
                  Clear the note
                </Button>
                <span className="text-xs text-muted-foreground">or type a new instruction</span>
              </div>
            </div>
          ) : null}
          <Input
            id={NOTE_TEXT_ID}
            ref={textRef}
            value={text}
            disabled={busy}
            aria-label="Note text"
            placeholder="What the agent should do, then Enter"
            onChange={(e) => {
              setText(e.currentTarget.value);
              setError(null);
            }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing) return;
              if ((e.metaKey || e.ctrlKey) && !e.altKey && e.key.toLowerCase() === "s") {
                e.preventDefault();
                return void save(text, true);
              }
              if (e.key !== "Enter") return;
              e.preventDefault();
              void save(text, false);
            }}
          />
          <p data-slot="note-prompt-hint" className="flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
            <span>
              <Kbd aria-hidden="true">Enter</Kbd> save
            </span>
            <span>
              <Kbd aria-hidden="true">⌘S</Kbd> save and send
            </span>
            <span>
              <Kbd aria-hidden="true">Esc</Kbd> cancel
            </span>
            {editing ? (
              <span>
                <Kbd aria-hidden="true">Enter</Kbd> on an empty line clears the note
              </span>
            ) : null}
          </p>
        </div>
        <p role="alert" data-slot="note-prompt-error" className="min-h-5 text-sm text-destructive">
          {error}
        </p>
      </DialogContent>
    </Dialog>
  );
}
