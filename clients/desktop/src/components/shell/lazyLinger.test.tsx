import { act, render, screen, waitFor } from "@testing-library/react";
import { useContext, useEffect } from "react";
import { describe, expect, it } from "vitest";
import { lazyOverlay } from "@/components/shell/lazy";
import { DialogSettledContext, type DialogSettled } from "@/components/shell/dialogSettled";
import { Dialog, DialogContent, DialogDescription, DialogTitle } from "@/components/ui/dialog";

// A closed lazy dialog stays mounted until its close has finished, then
// renders nothing (components/shell/lazy.tsx, dialogSettled.ts).

let told: DialogSettled | null = null;

/** Stands for ui/dialog: tells the wrapper it is mounted; the test says when it settles. */
function Probe({ open }: { open: boolean }) {
  const lazy = useContext(DialogSettledContext);
  told = lazy;
  useEffect(() => lazy?.mounted(), [lazy]);
  return <p>probe {open ? "open" : "closing"}</p>;
}

function Plain({ open }: { open: boolean }) {
  return <p>plain {open ? "open" : "closing"}</p>;
}

function Real({ open }: { open: boolean }) {
  return (
    <Dialog open={open}>
      <DialogContent>
        <DialogTitle>Real</DialogTitle>
        <DialogDescription>A dialog of ui/dialog.</DialogDescription>
      </DialogContent>
    </Dialog>
  );
}

describe("a closed lazy dialog", () => {
  it("stays mounted until its dialog reports the close finished, and a reopening before then keeps it", async () => {
    const Lazy = lazyOverlay(async () => Probe);
    const view = render(<Lazy open />);
    expect(await screen.findByText("probe open")).toBeInTheDocument();

    view.rerender(<Lazy open={false} />);
    expect(screen.getByText("probe closing")).toBeInTheDocument();
    view.rerender(<Lazy open />);
    act(() => told!.settled(true));
    view.rerender(<Lazy open={false} />);
    // A settle reported for the opening does not end the closing one.
    expect(screen.getByText("probe closing")).toBeInTheDocument();

    act(() => told!.settled(false));
    expect(screen.queryByText(/probe/)).toBeNull();
  });

  it("with no dialog in it, renders nothing as soon as it closes", async () => {
    const Lazy = lazyOverlay(async () => Plain);
    const view = render(<Lazy open />);
    expect(await screen.findByText("plain open")).toBeInTheDocument();
    view.rerender(<Lazy open={false} />);
    expect(screen.queryByText(/plain/)).toBeNull();
  });

  it("built on ui/dialog, leaves the page once its close has finished", async () => {
    const Lazy = lazyOverlay(async () => Real);
    const view = render(<Lazy open />);
    expect(await screen.findByRole("dialog", { name: "Real" })).toBeInTheDocument();
    view.rerender(<Lazy open={false} />);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  });
});
