import { SidebarMenuItem } from "@/components/ui/sidebar";

/**
 * Why the account's last sync failed, under its mailboxes as in the TUI's
 * sidebar. What was changed here waits until the server can be reached, for
 * as long as that takes, so a fault only the user can mend (a certificate, a
 * host name) has to be readable. A TLS error names its cause last, hence the
 * eight lines. Nothing when the last sync worked.
 */
export function SyncFailure({ reason }: { reason: string | null }) {
  if (reason === null) return null;
  return (
    <SidebarMenuItem data-sync-failure="" className="px-2 py-1 text-xs">
      <p className="text-warning">Last sync failed</p>
      <p className="line-clamp-8 break-words text-muted-foreground" title={reason}>
        {reason}
      </p>
    </SidebarMenuItem>
  );
}
