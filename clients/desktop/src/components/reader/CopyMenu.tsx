// The reader toolbar's Copy menu: the sender's address, the `mp://` link
// (what `y` copies) and the subject of the message shown. It loads with the
// rare views' chunk (ReaderToolbar.tsx), and `onCopy` comes from the toolbar,
// so the chunk shares no module with the first paint but the menu's own.

import { memo } from "react";
import { ChevronDown, Copy } from "lucide-react";
import { Button } from "@/components/ui/button";
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from "@/components/ui/dropdown-menu";
import type { CopyWhat } from "@/app/interop";

export const CopyMenu = memo(function CopyMenu({ onCopy }: { onCopy: (what: CopyWhat) => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger render={<Button size="sm" variant="ghost" title="Copy from this message" />}>
        <Copy aria-hidden="true" />
        Copy
        <ChevronDown aria-hidden="true" />
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="w-auto">
        <DropdownMenuItem onClick={() => onCopy("sender")}>Copy sender address</DropdownMenuItem>
        <DropdownMenuItem onClick={() => onCopy("link")}>Copy link (mp://)</DropdownMenuItem>
        <DropdownMenuItem onClick={() => onCopy("subject")}>Copy subject</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
});
