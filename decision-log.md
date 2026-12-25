# Decision log

Durable decisions settled with Sylvain, newest at the bottom.
Architecture records with their own evidence live under `docs/baselines/decisions/`.

## 2026-10-19 - The conversation list filter matches a conversation by its participants and newest message only

Why: members carry no subject of their own and the five listed senders cover most cases; the gap is a conversation whose only match is an older member from a sixth sender.
Rejected: matching expanded members as well (results would depend on what is expanded); having the daemon return every member's sender and subject for filtering (complete, but a protocol change for a rare case).
Source: chat, PERSO-146 follow-ups.
Status: accepted

## 2026-10-19 - The Graph sync backend stays parked; Graph threading and Graph reply headers wait for it

Why: IMAP covers both accounts in daily use, so PERSO-144 (Graph sends carry no In-Reply-To or References) and PERSO-147 (thread Graph and Gmail rows by server conversation id) are postponed rather than unparking #0042 and #0055 for them.
Rejected: unparking the Graph backend now.
Source: chat.
Status: superseded by 2026-10-21

## 2026-10-21 - The Graph backend is unparked with the EVOQS Exchange account as its first live account

Why: EVOQS mail stays on Microsoft 365 (the Proton move, PERSO-73, is cancelled), Sylvain administers that tenant and can consent to Graph himself, and the Graph paths have never met a live server, which only a real account fixes; the gaps it shows (no scheduled tick, no reply headers on Graph sends, no Graph threading, no invitation answers) are unbuilt, not inherent to Graph, and PERSO-144 comes early.
Rejected: OAuth2 over IMAP and SMTP for EVOQS (works with the tested path today but leaves Graph untested); Exchange Web Services (being retired in Exchange Online).
Source: chat.
Status: accepted

## 2026-10-21 - mailypoppins gets its own Microsoft Entra tenant and one multi-tenant app registration, published by EVOQS GmbH

Why: an app registration cannot move between tenants, so a dedicated tenant keeps the client ID with mailypoppins whatever happens to EVOQS; one registration for any Entra tenant plus personal Microsoft accounts lets users sign in without registering their own app, and EVOQS GmbH is the legal entity for publisher verification.
Rejected: registering the app inside the EVOQS tenant (fastest, but tied to EVOQS for good); every user registering their own app (no verification work, but the whole portal procedure for each user).
Source: chat.
Status: accepted

## 2026-10-21 - Graph sends go as MIME through sendMail so replies carry In-Reply-To, References and our Message-ID

Why: one request with the bytes the SMTP path already builds threads a reply for every recipient and keeps the Message-ID the outbox and the local sent copy are keyed on; a message whose base64 MIME exceeds 3.5 MB (Graph caps the request near 4 MB) falls back to the JSON payload without threading, logged as a warning.
Rejected: createReply, PATCH and send (no control over the Message-ID, four round trips, a draft left in Drafts on failure, and it may mark the parent read); internetMessageHeaders on the JSON payload (Graph accepts only x- headers there).
Source: .agents/research/2026-10-21-graph-reply-threading.md, chat of 2026-10-21 (PERSO-144).
Status: accepted

## 2026-10-22 - Graph and Gmail rows thread by In-Reply-To and References first and by the server's conversation id second

Why: the headers are what IMAP rows and the outbox's own Sent rows thread by, so a conversation threads the same whichever backend brought each message; the server's conversation id, Graph's `conversationId` and since PERSO-211 Gmail's `X-GM-THRID` on an IMAP server that offers `X-GM-EXT-1`, exists only on those accounts' rows and threads what the headers cannot, a parent stored after its reply or a reply whose parent the store never held. It is kept in a new nullable `messages.conversation_id` column added on open, `NULL` for never asked and empty for asked and none, so the one-shot re-thread of stored rows needs no schema bump and no re-download. The headers come from the MAPI properties `String 0x1042` and `String 0x1039` through `$expand`, about 0.4 KB a message, not from `internetMessageHeaders`, about 9 KB.
Rejected: `conversationId` as the only signal (Graph and IMAP copies of one conversation would split); `conversationId` first (Exchange groups by its own rules, and a header match is exact); `internetMessageHeaders` (twenty times the payload for the same two values); a schema version bump (drops every store and re-downloads every body).
Source: PERSO-147 brief from Vera's session, live probe of the EVOQS mailbox on 2026-10-22 (`examples/graph_thread_probe.rs`); PERSO-211 for Gmail, verified against the fake IMAP server only.
Status: accepted

## 2026-10-22 - The desktop prefix chord waits 5 s by default for its second key, configurable in Settings

Why: the 1.2 s wait was too short, so a late second key fired its flat action (`a` after `c` archived instead of replying to all); 5 s leaves room for a slow second key while an accidental prefix still lapses on its own. Ticket #0148, plan `.agents/plans/chord-timeout.md`.
Rejected: no timeout by default (an accidental prefix keeps the which-key overlay up until Escape; it stays a choice in Settings); 3 s (less room for the second key).
Source: chat with Sylvain, 2026-10-22.
Status: superseded by the 2026-10-22 entry "The desktop prefix chord never times out"

## 2026-10-22 - The TUI sidebar keeps showing only the active account; collapsing the other accounts is desktop only

Why: the TUI sidebar never lists the other accounts, so the request is already met there, and the `ga` picker covers switching. Ticket #0147, plan `.agents/plans/account-picker.md` (Decision 6).
Rejected: collapsed header rows for the other accounts in the TUI sidebar (extra work for the same result).
Source: chat with Sylvain, 2026-10-22.
Status: accepted

## 2026-10-22 - mp gets named profiles; the demo mailbox and its fake data live outside the repo

Why: a profile (its own config, data, store and daemon) is useful beyond demos, for testing or a separate work setup, and is the only thing a demo needs from mp; the made-up corpus and its seed script talk to mp only through IMAP and `.eml`, so they cannot drift with mp's internals and stay off the public repo. The demo account is a real Zimbra mailbox, `demo@mailypoppins.com`, seeded over IMAP APPEND from a local repo on the home server (`~/code/side-projects/mailypoppins-demo`); live replies on stage go to one of Sylvain's real addresses.
Rejected: a local fake IMAP/SMTP server (mp needs CONDSTORE, QRESYNC, IDLE, MOVE and UIDPLUS, so it means installing Stalwart or Dovecot, against a real mailbox that needs nothing); a store seeded without a server (archive, send and sync would fail on camera); a `demo/` folder in this repo (fake data in the public repo for no gain).
Source: chat with Sylvain, 2026-10-22.
Status: accepted

## 2026-10-22 - The TUI's default theme is `mailypoppins`, the Mac app's dark palette

Why: the TUI, the Mac app and the website should read as one product, and there are hardly any outside users whose colours an update would change; `theme = "catppuccin-mocha"` brings the old look back.
Rejected: keeping `catppuccin-mocha` as the default with `mailypoppins` as an opt-in (every new user would start on a look the rest of the product dropped).
Source: chat with Sylvain, 2026-10-22.
Status: accepted

## 2026-10-22 - Attachments carry their Content-ID and an inline flag as two additive columns on `message_blobs`

Why: the attachment listings, the paperclip and the forward need a per-reference yes or no they can read in SQL, and the renderer needs the id to turn a `cid:` URL into a stored blob on a Graph row, which has no raw message; two nullable columns added on open keep every stored body, with `is_inline` `NULL` as the "never classified" marker the readers fall back on and the backfill picks up. Inline means an image whose Content-ID the HTML body references, since Exchange gives every attachment an id.
Rejected: one `content_id` column with the inline verdict derived from the HTML at read time (every listing would read every HTML body); not storing inline parts as attachments at all (the renderer needs their bytes, and a misjudged part would be lost rather than hidden); a schema version bump (drops every store and re-downloads every body).
Source: PERSO-165 and #0145 brief from Vera's session; live backfill on a copy of the EVOQS store, 2026-10-22 (`examples/graph_inline_probe.rs`).
Status: accepted, amended by the 2026-10-22 entry "Inline images stay reachable"

## 2026-10-22 - Inline images stay reachable: listed in their own group, saveable, left out only of the forward and the paperclip (amends the PERSO-165 entry)

Why: an iPhone photo, an Outlook pasted screenshot and every other `cid:`-referenced image are sent the same way as a signature logo, so dropping inline references from `read::attachments_for` made them unreachable for `mp save`, `mp open`, the TUI and desktop lists, `message.materialise_attachment` and hooks, and a Graph image above the 8 MB inline cap was then neither rendered nor saved. `attachments_for` lists every reference with an `inline` flag, the `part` index is the position in that full stored-order list (stable before and after the backfill classifies a row), the readers show inline images after the real attachments, and only the forward and the paperclip skip them. On Graph the paperclip also keeps the server's own `hasAttachments`, which is false for inline-only mail, so an attached Outlook item or cloud link beside a logo keeps it.
Rejected: excluding inline references from every listing (the first cut, unreachable photos); a `part` index over the real attachments only (it shifts when the backfill classifies a row a client holds); a new `mp save` flag for inline images (`mp save` already saves every part).
Source: orchestrator review of PERSO-165, 2026-10-22.
Status: accepted

## 2026-10-22 - The account picker follows its plan's five recommendations

Why: a plain list with the digits 1 to 9 and no filter field keeps `j` and `k` as navigation; each row shows new mail as the inbox unread count in the desktop and as a dot in the TUI, which keeps no per-account unread count; a desktop account expanded or collapsed by hand stays so until the app quits, and every start shows only the selected account expanded; in the desktop sidebar `j` and `k` skip collapsed accounts and `ga` is the keyboard path to another account, and picking the current account there expands it again after a hand collapse, since its header takes no key; a row of an account that is not serving says so in both pickers (the runtime state in the desktop, `not ready` in the TUI, which has one flag for opening and blocked); the unreachable `Ctrl+1..9` account jump leaves the TUI code. Ticket #0147, plan `.agents/plans/account-picker.md`.
Rejected: a type-to-filter field (it would swallow `j` and `k`); a TUI unread count per account (new state for a cosmetic gain); remembering the expand state across restarts; a cursor stop on every account header with Enter to toggle it (a second keyboard model for the picker's job).
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 1, answered 2026-10-22.
Status: accepted, amended by the 2026-10-22 entry "Both account pickers say opening, blocked or sync failed"

## 2026-10-22 - The desktop prefix chord never times out, as in the TUI

Why: a pending prefix waits for its second key with no timer and no setting, so `c`, a pause of any length, then `a` replies to all in both clients; Escape cancels the prefix and does nothing else, a click drops it so an abandoned chord never resolves with a much later key, and the which-key popup appears at once. Ticket #0148, plan `.agents/plans/chord-timeout.md`.
Rejected: a 5 s default with four presets in Settings (the earlier entry of the same day; two behaviours between the clients and a setting changed once); a show delay before the popup.
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 1, answered 2026-10-22.
Status: accepted

## 2026-10-22 - Server drafts link by Message-ID, then by a single matching draft, and the mirror is on for Proton too

Why: the probe of 2026-10-20 showed that no foreign edit keeps the UID, that Outlook and the Proton Mail app keep the Message-ID while Apple Mail mints a new one, and that `X-Mailypoppins-Draft-Id` never survives; Message-ID first, then a single draft with the same recipients, subject and reply target, is the only rule the probe supports that also catches an Apple Mail edit, and a wrong guess costs a duplicate, never a lost draft. A draft that links to nothing comes back as a second copy and the old file moves to `drafts/.retired/`, which the reconcile prunes after 30 days. Bridge keeps the Message-ID and the attachment, so the link holds on Proton and its switch defaults to on like TUM's; a reply draft sent from the Proton Mail app loses its threading because Bridge drops `In-Reply-To`, while mp's own sends keep it from the local file. An agent may delete the probe's leftover drafts from the TUM and Proton Drafts and Deleted Items folders once it has listed them in the ticket. Ticket PERSO-139.
Rejected: Message-ID only (every Apple Mail edit would produce a second copy); the mirror off by default for Proton; keeping retired files for 7 days or for ever.
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 2, answered 2026-10-22; probe dumps in `.sync/draft-probe/`.
Status: accepted

## 2026-10-22 - A newly discovered user folder syncs every tick like Inbox, and discovery lands before the server drafts

Why: a counts-only default would bring back the Spesen problem, local search missing every message of a folder never opened; the cost is five more folder visits per tick on TUM and some disk. Junk, Trash and Proton's label folders get counts only, since the labels repeat messages that live in real folders; Exchange's calendar and contact folders and Proton's All Mail and Starred are ignored. The catalogue and the folder roles come first, and the server drafts reuse the `drafts` role. Ticket #0141.
Rejected: counts only for user folders until pinned in the config (the ticket's first proposal); the server drafts first with the Drafts folder found by name.
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 3, answered 2026-10-22.
Status: accepted

## 2026-10-22 - Named profiles follow four design points and show the active profile in both clients

Why: a profile together with an explicit config or data folder variable is refused with an error naming both; the login service stays for the default profile, and a profile's daemon starts on demand and stops once its last window closes; a profile name holds letters, digits, `-` and `_`, at most 12 characters, because the Mac's socket path limit leaves 12 characters beside the user name; the default profile keeps its folders with no migration. The active profile shows at the foot of the desktop sidebar, in the window title and in the TUI status line, which prevents archiving real mail while believing to be in the demo; the sidebar foot carries it on the Mac, where the title bar is hidden. Plane PERSO-176.
Rejected: showing the profile nowhere (a demo video would show nothing unusual, at the cost of that mistake); a setting to hide it.
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 4, answered 2026-10-22.
Status: accepted

## 2026-10-22 - v0.12.0 is tagged now, and auto-update stage 2 is the quiet daemon restart plus two stage-1 fixes

Why: the first in-app update needs a second release with the updater in it, and over 230 commits of features since v0.11.0 make a minor version. Stage 2 restarts the old daemon quietly after an update, stops the release job from marking a prerelease tag as the latest release, and has a manual check after Later say that a restart is pending. Issue PERSO-209 (#0139), with PERSO-102 and PERSO-107.
Rejected: v0.11.1 (the number follows the content); tagging after the account picker and the prefix wait land; the Settings toggle that installs updates silently at quit (it replaces the app unseen, so it waits until a few manual updates have gone through cleanly).
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 5, answered 2026-10-22.
Status: accepted

## 2026-11-06 - Checks that need a desktop window run as WebdriverIO specs in the app's own webview, and what needs the whole desktop runs through Cua in a Lume macOS VM

Why: `pnpm test:e2e` drives the real WKWebView of a debug build on the fixtures through the WebDriver server `tauri-plugin-wdio-webdriver` embeds (the `e2e` cargo feature, refused in a release build and caught by `pnpm bundle`), and keeps the app in the background, so an agent runs it while Sylvain works on the same Mac; the browser preview on the fixture backend stays for quick checks before a build.
What WebDriver cannot reach (native menus, file and folder pickers, the terminal editor, logging out for the login service, Gatekeeper, the DMG install) goes to Cua Driver in a Lume macOS VM (PERSO-271, part B, set up 2026-11-06, `clients/desktop/README.md` "Whole-desktop checks in a macOS VM"); Lume runs with its telemetry left on (Sylvain: they provide the tool free, pseudonymous usage data is fine) and without its login background service, started only while a VM check runs; what neither reaches stays on a one-page checklist Sylvain works through, and each ticket closes as its items come back ticked.
Rejected: terminal-mac (too young); Tart (runs the VMs but has no GUI control of its own); Claude Code computer use (takes over the user's screen and apps); the CrabNebula WebDriver for Tauri (paid); Sylvain running every check from the checklist (leaves work an agent can do); granting the terminal the macOS Accessibility permission for an unattended agent (it could control every app meanwhile).
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 6, answered 2026-10-22; Paseo session of 2026-11-05 approving PERSO-271 after the research in `.agents/research/2026-11-05-tauri-macos-gui-testing.md` and `.agents/research/2026-11-05-macos-vm-agent-sandboxes.md`.
Status: accepted

## 2026-10-22 - The server half of `mp search` runs on the daemon's server search, which takes over the PERSO-175 semantics

Why: it is the last command off the daemon path, and one server search serves the CLI, the TUI and the desktop. The CLI keeps its three visible behaviours, fed by the daemon: a failed mailbox prints the same `Search in <mailbox> failed` line, at the end of the search; `--mailbox` accepts any folder the server lists, the rule discovery brings; on plain IMAP the `has:attachment` notice stays on stderr, in the result header and in the JSON. The limit counts results across every mailbox and the answer says when it was cut (PERSO-175), and the CLI's own IMAP search path goes. Parity row LST-06.
Rejected: the per-mailbox failure line printed as the search runs; refusing a folder the account does not declare; dropping the `has:attachment` notice.
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 9, answered 2026-10-22.
Status: accepted

## 2026-10-22 - The six daemon leftovers are all built or removed, none parked

Why: `spikes/ipc-bench` is deleted, since the last phase re-ran its workloads through the product binaries; a daemon method answers whether each password and token is present, never the value, so `mp config show` stops reading the keychain in the CLI; `-s`, `--no-signature` and `-A` are scoped to the commands they mean something for; the CLI setup wizards move onto the daemon, as the desktop wizard already has; `mp fetch` is retired as a duplicate of `mp search --mailbox`; the five daemon gaps the desktop works around are built (a `signature.removed` event and the remaining signature methods, a vCard method, a contacts-changed event, a visible notice when contact search refuses a rebuild) and the desktop workarounds go.
Rejected: leaving the CLI wizards in the client because they run once per account; keeping `mp fetch` because it already runs through the daemon; parking the five gaps until one causes a visible bug (all three were the page's recommendations).
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, section 10, answered 2026-10-22.
Status: accepted

## 2026-10-22 - The codebase is kept clean as it is worked on, and every mailbox operation goes through the daemon with one set of calls for all clients

Why: something sub-optimal noticed in passing is fixed in the same pass instead of parked as a leftover, which is what grew the daemon follow-up lists; the CLI, the TUI and the desktop make the same daemon calls and offer the same capabilities, so a fix or a feature lands once. Both are stated in `AGENTS.md`, and the second also in `docs/architecture.md`, "Project invariants".
Rejected: parking follow-ups in the backlog until one causes a visible bug.
Source: decisions page `.sync/2026-10-22-mailypoppins-open-decisions.html`, comments, 2026-10-22.
Status: accepted

## 2026-10-22 - Both account pickers say opening, blocked or sync failed (amends the account picker entry)

Why: the TUI reads the daemon's account state from the bootstrap and from `account.state_changed`, so its picker tells an opening account from a blocked one as the desktop's does, where it had one `not ready` flag for both; both pickers also mark an account whose last sync failed, the TUI from its own sync outcomes and from the bootstrap's `sync_health`, so a failure from before the TUI started shows too.
Rejected: keeping the single `not ready` tag (the two pickers would say different things about the same account).
Source: the review of the 2026-10-22 cleanup batch, under the same-capabilities principle above.
Status: accepted

## 2026-10-22 - The trash and junk folders show the server's counts and download their newest 50 messages each tick, on IMAP and Graph alike

Why: a message another client moves to the trash is the newest there, so a 50-message tail lets the move land as a row in the pass that prunes its source row (#0072), without downloading the folder's history; the counts come from `STATUS` on IMAP and from the folder tree on Graph. The tail is the newest 50 of the folder whether the store holds them or not, and it never owes a backlog, so back to back passes do not drain the whole folder. Label folders download nothing.
Rejected: counts only (a moved message would lose its row); a full sync of the trash and junk folders; on Graph, capping the new messages at 50, which took the next older 50 on every pass.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - The server's Drafts folder is catalogued with the drafts role and hidden until #0143 mirrors it

Why: the sidebar's Drafts row is the local drafts directory, and listing the server copy beside it would show two Drafts for the same thing; #0143 reuses the role when it adds the reconcile.
Rejected: syncing the server Drafts as a received folder now.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - Opening a counts-only folder does not download it in full

Why: for a Proton label every message would be stored a second time, and the trash and junk tails already keep a moved message's row; `mp sync --mailbox <folder>` downloads one in full when it is wanted.
Rejected: a full fetch on open, which the ticket suggested.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - A folder whose name would read back as a role key or the local Drafts is ignored and refused everywhere

Why: a plain `Sent` beside the `\Sent` folder, or a server `Drafts`, would file rows under the role's key and show them in the wrong mailbox; `[accounts.mailboxes.<role>]` maps such a folder when it is the role's.
Rejected: a renamed store key for the colliding folder, which no selector a person types would reach.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - A folder policy override is `[[accounts.mailboxes.override]]` with `match` and `policy`, first match wins

Why: `match` is a case-insensitive glob over the server name where `*` crosses the hierarchy delimiter, `policy` is `sync`, `status-only` or `ignore`, and the order of the entries is the precedence; an override cannot unpin a configured folder or sync one that cannot be selected. The CLI and desktop setup wizards write the same entries.
Rejected: a per-folder table keyed by name, which a glob cannot express.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - A mailbox name matches a store key, then a label, then a server name, in every client

Why: matching every name of one row before the next let the `\Trash` folder, labelled `Trash` and sorted first, capture a pinned extra called `Trash`. One function (`mp_protocol::state::pick_mailbox`) serves the daemon, `mp`, the TUI and the search targets.
Rejected: label first, the old order.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - On Graph a config name for a well-known folder designates the localized folder the listing carries

Why: Graph resolves `Inbox` or `Sent Items` to the well-known folder whatever the mailbox's language, so an English config on a German mailbox pinned a second folder and synced `Posteingang` twice. Graph display names are never decoded as modified UTF-7.
Rejected: matching config names by display name alone.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - The setup wizards stop pinning extra folders and ask for the drafts, trash and junk folders and the overrides

Why: the daemon syncs every folder the server lists, so an `extra` entry only freezes a folder's key and keeps it synced against a later override. Each role folder is left empty for the one the server marks. `mp config show` lists every discovered folder with its policy, ignored ones included.
Rejected: keeping the extra-folder prompt for familiarity.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22; Sylvain may veto any of them.
Status: accepted

## 2026-10-22 - A renamed folder keeps its rows: Graph by folder id, IMAP only when the server keeps UIDVALIDITY

Why: Graph's folder id survives a rename, so the listing stores it and a new name with a known id moves the folder's rows, cursor and delta token to the new key; a pinned old name is left alone and logged. IMAP has no folder id, so a folder gained in the listing that lost a synced one is its rename only when it carries the lost folder's UIDVALIDITY, a UIDNEXT above the highest UID already fetched, and the stored Message-IDs at the sampled UIDs (none differing, at least half still there). The rename probe of 2026-11-13 showed Proton Bridge 3.27.1 keeps UIDVALIDITY across `RENAME`, while both OVH accounts (Zimbra) raise it by 2 and keep the UIDs; TUM Exchange was not probed, its login being refused that day. On OVH a renamed folder therefore still syncs from scratch and the old one stays missing with its rows (PERSO-185).
Rejected: building the IMAP half on an assumption about the servers; pairing folders on Message-ID overlap alone when UIDVALIDITY changed, which two folders holding copies of the same mail would satisfy.
Source: the #0141 implementation and its review, orchestrator brief of 2026-10-22, the live probe and the PERSO-185 reviews of 2026-11-13; Sylvain may veto any of them.
Status: accepted

## 2026-10-23 - The dark theme's warning colour is #FF7212

Why: the previous orange failed the contrast check against the grey panels; #FF7212 passes it with the panels unchanged, in the TUI and the desktop app.
Rejected: keeping the old orange and darkening the grey panels instead.
Source: Sylvain, chat of 2026-10-23.
Status: accepted

## 2026-10-23 - A draft's approval travels to mp on the other machine through its server copy

Why: a draft approved on the Mac should be sendable from the home server without approving it twice.
The status rides inside the draft file the copy carries, so it is taken only from a copy mp pushed and nobody edited since.
A pull or an import takes it only when the carried source reproduces the pushed file, and every attachment is here or carried by the copy; an attachment file that is here must hold the bytes of the copy's part of the same name.
An edit in Outlook, Apple Mail or the Proton app demotes the draft to `status: draft` on both machines.
On Proton it does not travel, because Bridge drops the headers that carry the file and the copy's HTML holds no validated status.
Ticket PERSO-139.
Rejected: approval staying local (the build's provisional default, never logged as a decision); a status header of its own, which a copy mp never wrote could carry too; the status in the HTML mark for Proton, which nothing validates and which would approve a body converted from HTML.
Source: Sylvain, chat of 2026-10-23.
Status: accepted

## 2026-10-23 - Microsoft 365 accounts always go through Microsoft Graph, and the OAuth2 sign-in over IMAP and SMTP is retired

Why: one way to reach Microsoft 365 keeps the design simple, and no account uses the retired mode (TUM is password IMAP on the on-premises LRZ Exchange, EVOQS is Graph, Proton, OVH and Gmail are password accounts, checked in both machines' configs).
The XOAUTH2 paths in IMAP and SMTP, the IMAP and SMTP scopes and the wizards' Microsoft 365 IMAP preset are removed; the Graph sign-in, its token cache and the Entra app stay.
Password IMAP and SMTP stay for every server, on-premises Exchange included.
A config that still says `auth_method = "oauth2"` loads, and only that account is blocked with a sentence naming both ways out: `auth_method = "graph"` for Microsoft 365, a password for on-premises Exchange.
Rejected: keeping the mode behind a flag; failing the whole config on the retired value, which would stop every other account.
Source: Sylvain, chat of 2026-10-23.
Status: accepted

## 2026-10-23 - A forward from mp is laid out as Outlook writes it

Why: a forward should read like one written in Outlook, which Sylvain uses at TUM; his own Outlook mobile forward on the TUM account is the reference.
The subject takes `FW: `, and a subject that already opens with `FW:`, `Fwd:` or `WG:` keeps its prefix.
Above the original stand an empty line and the signature.
The original opens with a block under a 1pt solid #B5C4DF top border with a little top padding, holding bold English labels one per line: `From:`, `Sent:`, `To:`, `Cc:` (left out when the original had none) and `Subject:`; a blank line and the original body follow.
The date label is `Sent:`, which Outlook desktop and Outlook on the web write in English; Outlook mobile writes `Date:` in the same bordered block.
The date reads as Outlook writes it, such as `Wednesday, October 21, 2026 8:12 PM`, in the local time zone of the machine that writes the draft.
The plain-text part carries the same labels, one per line, without bold.
The block is one `parse::draft_reply_boundary` already takes for the start of a quote, so a copy edited in Outlook imports with the original below the quote marker.
Rejected: Gmail's `Fwd:` prefix and its `---------- Forwarded message ----------` header, mp's layout until now; Outlook mobile's `Date:` label.
Source: Sylvain, chat of 2026-10-23.
Status: accepted

## 2026-10-23 - A forward as attachment carries the signature alone in its body

Why: the attached `.eml` already holds the whole message, and Outlook writes a forward as attachment with an empty body above the signature.
The draft of `mp forward --as-attachment`, of `cF` in the TUI and of Forward as attachment in the desktop app holds the signature and nothing else: no quote marker, no header block, no companion HTML.
Its subject takes `FW: ` like every forward.
Rejected: the quoted body of an inline forward, which PERSO-174 shipped and which repeated the attachment's content.
Source: Sylvain, chat of 2026-10-23.
Status: accepted

## 2026-10-25 - The draft_sync row records each server copy's Message-ID and restores it into a file that lost it

Why: a draft file rewritten without `server_message_id` was taken for sent elsewhere, retired, and its send skipped the claim that keeps the other machine from sending it too (PERSO-192).
The row is the authority the file's edits cannot reach: the push, the reconcile and the daemon's send put the key back from it before reading the draft, and a row with a copy but no recorded Message-ID refuses the send until the next reconcile learns it.
The column is added additively; a row an earlier build wrote learns the Message-ID from the file's key, or from the copy its UID names.
Rejected: fetching the copy by the row's UID and reading its `Message-ID` header on every recovery, which costs an IMAP round trip each time and fails offline.
Source: Sylvain, chat of 2026-10-25.
Status: accepted

## 2026-10-26 - Open work lives in Plane, project PERSO, module Mailypoppins; BACKLOG.md and docs/tickets/ are retired

Why: Plane is the single issue tracker for every code repo Sylvain maintains, so the repo stops keeping a second, plain-text one; each open ticket became a PERSO issue whose title keeps its number (PERSO-139 is "Two-way server drafts (#0143)"), the daemon follow-up lists of the backlog became one issue per phase, and the settled daemon-migration deferrals moved to the "Settled deferrals" section of `.agents/plans/native-gui.md`.
Docs and comments cite an issue by its identifier (`PERSO-139`); a four-digit number (`#0143`) names a retired ticket, which git keeps (last in the tree at `ed93905f`).
Rejected: keeping BACKLOG.md as an index beside Plane (two trackers drift); moving the done tickets into Plane too (git history holds them).
Source: Sylvain, decision of 2026-10-26; migration tracked in PERSO-194.
Status: accepted

## 2026-10-27 - A draft the daemon creates gets its server_message_id at creation, not at its first push

Why: every client opens a new draft in an editor at once, and the first push seconds later wrote the key under the editor's open buffer, so saving dropped the key and not saving dropped the edits (PERSO-231).
The daemon writes the key in the one helper every creation method ends in, before the path goes out, on an account that mirrors; from then on no push writes a draft mp created, and a file written outside mp still gets its key at its first push.
A new draft therefore reads `pending` rather than `local` until its first push, and a send before that push claims on the server, which finds nothing and goes ahead; with the Drafts folder unreachable that send is refused, as for any mirrored draft, since a draft with no row cannot be told apart from one whose row a store rebuild dropped while its copy sits on the server.
Rejected: keeping the key in the `draft_sync` row only, which a store rebuild drops; holding the write while an editor has the file open, which depends on the editor and misses the desktop app.
Source: Sylvain, chat of 2026-10-27.
Status: accepted

## 2026-10-28 - The server-side calendar is built against Graph first, then EWS for TUM, then CalDAV

Why: Graph is the cheapest API to build the shared engine, event store and views against, on the EVOQS account whose tenant Sylvain administers; TUM carries most meetings and room bookings and follows next; the personal calendar waits on its move to a CalDAV provider.
The plan is `.agents/plans/calendar.md`, with one Plane issue per phase (PERSO-200, PERSO-255, PERSO-256, PERSO-257).
Rejected: Graph, then CalDAV, then EWS (TUM waits longest); EWS first (TUM sooner, but the engine is built against the hardest API).
Source: report comment export of 2026-10-28 on `.sync/calendar-scoping`.
Status: accepted

## 2026-10-28 - On-prem Exchange accounts reach their calendar through EWS, and an account's calendar backend is set independently of its mail transport

Why: TUM runs on-prem Exchange at LRZ (`xmail.mwn.de`), which Graph cannot reach and which exposes no CalDAV, and cal-cli proves that password EWS works there.
TUM mail stays on IMAP and SMTP, which LRZ supports and which works; only its calendar, and later its contacts, go through EWS with the same account and credentials.
A Graph account uses Graph for mail and calendar, and if LRZ moves TUM to Exchange Online the account switches to Graph for everything.
The entry of 2026-10-21 rejected EWS only as the transport of the EVOQS Microsoft 365 account and stands.
Rejected: staying Graph-only and leaving TUM to iMIP invitation mails (TUM events without an invitation mail stay invisible); moving TUM mail to EWS along with the calendar (replaces a working transport for nothing).
Source: report comment export of 2026-10-28 on `.sync/calendar-scoping`.
Status: accepted

## 2026-10-28 - mp builds generic CalDAV only and no Google Calendar backend; the personal calendar moves to a CalDAV provider with server-side scheduling

Why: staying on Google needs a Google OAuth client, app verification for the calendar scope, and Google-specific work as a fourth backend, while a provider with RFC 6638 scheduling is served by the generic CalDAV backend.
Choosing the provider and migrating the events and the address book is Sylvain's task (PERSO-254), and the CalDAV phase waits on it.
Rejected: staying on Google with the Google Calendar API or Google CalDAV.
Source: report comment export of 2026-10-28 on `.sync/calendar-scoping`.
Status: accepted

## 2026-10-28 - mp absorbs cal-cli's calendar capabilities, and cal-cli retires once mp covers TUM and the personal calendar

Why: free/busy, rooms booked by inviting the room mailbox, and creating and answering events then live in one tool with one credential store, and agents use mp; cal-cli's TUM part retires with the EWS phase and the rest with the CalDAV phase.
Rejected: keeping cal-cli as a separate agent tool beside mp (two code bases and two credential stores).
Source: report comment export of 2026-10-28 on `.sync/calendar-scoping`.
Status: accepted

## 2026-10-28 - The first calendar release covers views, responses with comment and proposed time, events with attendees including single occurrences, free/busy and reminders

Why: this is how Outlook is used day to day.
In: agenda, day and week views; calendars shown or hidden per account; accept, tentative and decline with an optional comment and a "do not send a response" option; propose a new time; create, update and cancel single and simple recurring events with attendees; edit a single occurrence of a series; attendee status; a Teams link toggle on Microsoft 365; free/busy when picking a time; reminders as desktop notifications.
Out: shared calendars beyond TUM rooms, a room finder, a month view.
Rejected: the proposed cut without proposing a new time and without editing a single occurrence (Sylvain added both).
Source: report comment export of 2026-10-28 on `.sync/calendar-scoping`.
Status: accepted

## 2026-10-28 - The TUI and the desktop app both get agenda, day and week views, with a full week grid

Why: parity between the two clients; the desktop Calendar view has no week grid yet, so the grid is new work in both.
calcure (<https://github.com/anufrievroman/calcure>), a Python terminal calendar, is the layout reference for the TUI.
Rejected: agenda and day view only in the TUI, with the week grid in the desktop app only (cheaper, but the TUI loses the week overview).
Source: report comment export of 2026-10-28 on `.sync/calendar-scoping`.
Status: accepted

## 2026-10-28 - A delete of a message already gone from its folder counts as done; a move of it fails with "already moved or deleted elsewhere"

Why: the delete's goal is reached; a move's destination is unknown, so success would hide where the mail went.
Gone means the source folder holds no copy of the message at all; a folder that still holds copies the op cannot tell apart keeps failing, on IMAP and Graph alike (PERSO-245).
Rejected: keeping the error for delete; counting a move as done.
Source: chat with Sylvain on 2026-10-28.
Status: accepted

## 2026-10-29 - The Graph calendar sync tries each calendar's calendarView delta first, then falls back by calendar

Why: Graph v1.0 routes `GET /me/calendars/{id}/calendarView/delta` but documents only the default calendar's `GET /me/calendarView/delta`, and the plan left phase 1 to find out which works.
Each calendar tries its own delta route; on a 400 or 404 the default calendar falls back to the documented delta and any other calendar to a plain `calendarView` read in full at each sync, the fallback kept until the next daily baseline, and a calendar whose ACL refuses the read fails alone while the others sync.
Rejected: syncing the default calendar only (shared and secondary calendars stay invisible); reading every calendar in full each tick (no delta even where Graph offers it).
Source: implementation of PERSO-200 on branch `calendar-phase-1`, 2026-10-29, confirmed by Sylvain in chat 2026-11-03.
Status: accepted

## 2026-10-29 - An invitation mail's event is answered through the iMIP mail path, and a server event through the server

Why: `event.respond` routes on the event id: a server event goes to the backend (Graph's accept, tentatively accept or decline with the comment and `sendResponse`), an invitation mail's event (`imip:<row_id>`) to the iMIP reply `calendar.rsvp` already sends through the durable outbox.
`send_response: false` is refused on the iMIP path, because the reply mail is the answer and the only record of it; a Graph account's invitation mail answers through the server event `message.invite` names, and its iMIP path keeps the `ANO-4` refusal.
A non-blank comment with `send_response: false` is `-32602` on every backend before any server call, since Graph answers the pair with HTTP 400 and an answer nobody is told of has no reader for a comment; the CLI lets the daemon refuse it, and the TUI and the desktop hold it back on their error line with Send blocked, as they hold back a proposal with the response off.
`calendar.rsvp` stays as the iMIP path's own address; every client answers through `event.respond`.
Rejected: a second iMIP implementation inside `event.respond`; answering a Graph account's invitation by iMIP reply (the server calendar would not see the answer); dropping the comment of an unsent answer without a word.
Source: implementation of PERSO-200 on branch `calendar-phase-1`, 2026-10-29, confirmed by Sylvain in chat 2026-11-03; the comment refusal settled in the PERSO-255 slice 6 review, 2026-11-04.
Status: accepted

## 2026-10-29 - The calendar re-login prompt goes through account.credentials and a health check, with no new method

Why: every client already reads `account.credentials` and the health checks, so `missing_scopes` on the former and a `calendar:<name>` check on the latter reach the CLI, the TUI and the desktop app without a new call.
The calendar scope is asked for only on an account whose calendar is Graph's, and a refresh whose scopes Entra refuses is retried once without it, so mail survives a tenant that has not consented; the tick's calendar sync skips such an account quietly, and `event.respond` refuses with the same prompt before any server call.
Rejected: a dedicated calendar scope method; failing the calendar calls at the server and showing Graph's 403.
Source: implementation of PERSO-200 on branch `calendar-phase-1`, 2026-10-29, confirmed by Sylvain in chat 2026-11-03.
Status: accepted

## 2026-10-29 - The setup wizards do not ask for calendar_backend until a second backend exists

Why: with Graph the only backend phase 1 builds, the default (`graph` on a Graph account, `none` elsewhere) is the only useful value, so the plan's wizard question would offer a choice with one answer; `mp config show` prints the resolved value, and `ews` and `caldav` are refused as not supported yet.
The wizards ask once phase 3 brings EWS.
Rejected: asking in phase 1 as the plan said (a question whose other answers all fail).
Source: implementation of PERSO-200 on branch `calendar-phase-1`, 2026-10-29, confirmed by Sylvain in chat 2026-11-03.
Status: accepted

## 2026-11-03 - A calendar write stays an in-memory operation, and a create carries a Graph transactionId so a retry cannot duplicate the event

Why: a write takes seconds while the user watches the form, and Graph ignores a second create carrying the same `transactionId`, so a safe manual retry covers the failure that happens in practice.
`event.create` mints a `transaction_id` (or takes the client's) and answers it with the `operation_id` before any server call; a client whose operation vanished in a daemon restart keeps the form open with a Retry button that sends the same id.
No calendar journal is added, and the calendar store stays a disposable cache that holds nothing the user typed.
Sylvain accepted the trade-off that what the user typed is lost when the client closes as well.
Rejected: recording every change in a durable table before the server call, like the mail outbox, and matching it against the next sync after a restart (a second durable state machine and a "Calendar changes" list in the CLI, the TUI and the desktop app).
Source: report comment export of 2026-11-03 on `.sync/reports/calendar-phase-2-design`.
Status: accepted

## 2026-11-03 - The TUI edits events in an overlay form built like the compose wizard and the respond dialog, with the description in $EDITOR

Why: the first release includes free/busy when picking a time (entry of 2026-10-28), and only a form can show it while the user picks the time.
The form checks each field as it is typed, shows the attendees' free/busy, and holds the repeat settings and the occurrence-or-series choice.
Rejected: `$EDITOR` on a YAML frontmatter template, the way mp edits a mail draft (cheap and scriptable, but it shows no free/busy while the user picks a time and reports mistakes only once the file is saved).
Source: report comment export of 2026-11-03 on `.sync/reports/calendar-phase-2-design`.
Status: accepted

## 2026-11-03 - Editing or cancelling an occurrence offers two choices in phase 2, this occurrence or the whole series

Why: Graph has no call for "this and all following occurrences", so mp would have to end the series before the chosen occurrence and create a new series from there, which sends every attendee a cancellation and a new invitation.
The change is rare enough that Outlook covers it, and the plan lists it under "Later".
An occurrence's id needs `scope` in every client, a series master's id is the series and a single event takes none, since a default would make a choice the user did not.
Taking an attendee's proposed time is the one change that asks no scope: an attendee proposes for the one meeting, so the clients send it in the `occurrence` scope on an occurrence and the series' on a series master, and the daemon still requires the scope on the wire.
Rejected: a third choice "This and all following occurrences" in phase 2 (a series split touching the create and the cancel paths at once, with its own live test against Outlook); defaulting an occurrence's scope to the occurrence.
Source: report comment export of 2026-11-03 on `.sync/reports/calendar-phase-2-design`.
Status: accepted

## 2026-11-03 - A reminder dismissed or snoozed in mp is also dismissed or snoozed on the server

Why: the daily nuisance is a phone and a Mac reminding of the same meeting, and only a server-side dismissal silences Outlook on the phone and the web.
mp records the dismissal or snooze locally first, then calls Graph's `dismissReminder` or `snoozeReminder` on the event, one call per action; a failed call leaves the local record in place.
TUM's Exchange gets the same once phase 3 reaches it, and a CalDAV account, whose server has no such call, keeps reminders local.
Whether a dismissal made in Outlook or by the other mp daemon reaches mp through the sync is unknown until a live test in the reminders slice.
Rejected: reminders kept local only (simplest and identical on every server, but Outlook and a second mp daemon still remind after a dismissal in mp).
Source: Sylvain in chat, 2026-11-03, answering the open question of the design page `.sync/reports/calendar-phase-2-design`.
Status: accepted

## 2026-11-04 - The desktop app raises reminder notifications from Rust through tauri-plugin-notification, with no action buttons, and keeps Snooze and Dismiss in its own banner

Why: `tauri-plugin-notification` 2.8 delivers on macOS through the deprecated `NSUserNotificationCenter`, where two action buttons collapse into an "Options" menu and a click is lost once the app restarts, while a click on the body arrives reliably as the action `tap`.
A click on the body shows, unminimizes and focuses the main window and opens the event, named in the notification's extra payload.
Snooze and Dismiss live in the app's reminder banner and call the daemon, which owns the reminder state, the snooze timers and the de-duplication across clients; the notification is a best-effort view of that state.
At launch the app asks the daemon for the reminders already waiting and notifies them once, and the banner lists every waiting reminder, since macOS shows no banner for the frontmost app.
The bundle is signed ad hoc (`bundle.macOS.signingIdentity = "-"`, in `tauri.bundle.conf.json`, which `scripts/install-local.sh` builds with), so the signature's identifier is the bundle id `dev.mailypoppins.desktop` the notification centre files the app under.
Rejected: real Snooze and Dismiss buttons through `UNUserNotificationCenter` (`objc2-user-notifications`), which needs a properly signed bundle and a permission prompt; revisit once the app has Developer ID signing.
Source: Sylvain in chat, 2026-11-04
Status: accepted

## 2026-11-04 - One client per reminder raises the system notification: the daemon elects the most recently bootstrapped desktop app, else the most recently bootstrapped TUI

Why: every client connected to the daemon receives `calendar.reminder`, so a reminder would raise one notification per open client, a desktop app and two TUIs notifying three times.
The daemon elects one presenter among the bootstrapped connections at each firing (`CanonicalState::presenter`): the desktop app's connection that bootstrapped last, else the TUI's that bootstrapped last, else none.
The reminder names that connection (`presenter_connection`, the `connection` its `state.bootstrap` answered) and its kind, and only the client on that connection raises a system notification, so one reminder gives exactly one notification; every client still shows the reminder in its own window.
The desktop app comes first because its notification opens the event on a click; the last bootstrapped is the client the user opened most recently.
With only the CLI connected nobody notifies, and the reminder waits in `mp calendar reminders`.
Rejected: each client notifying on its own (one notification per open client) and the clients agreeing among themselves (a second channel between clients the daemon already is).
Source: implementation of PERSO-255 on branch `calendar-p2-p2s8`, 2026-11-04.
Status: accepted

## 2026-11-04 - Cmd+P opens the desktop palette, and a palette search ranks label matches first, hides scattered-letter matches and breaks ties by recent use

Why: Cmd+P is the macOS habit for a command palette, beside the TUI's `:` and Ctrl+P, and like Ctrl+P it stays a text field's; cmdk's default scoring tied every CALENDAR row for `cal`, listed rows whose letters only turned up scattered (`test` found "Toggle flag/star"), and ranked the section and keys as high as the label.
Each query word must match the start of a word of the label or section, or, at three letters or more, a run inside a word of the label; the whole query equal to a key matches that row; a label match counts twice the same match in the section or keys; equal scores list the action last run from the palette first (the last 30, kept in the desktop's localStorage prefs), then catalog order.
Rejected: a threshold on cmdk's command-score (a magic number over a score that still mixes label, section and keys); a menu accelerator for Cmd+P (it would take the key from text fields and the embedded editor).
Source: Sylvain in chat, 2026-11-04
Status: accepted

## 2026-11-04 - A change to a whole series re-baselines the calendar that holds it, and a rule's pattern is filled from the event's first day

Why: the live probes of slice 5 (`.agents/research/2026-11-04-graph-recurrence-probes.md`) show Graph's delta re-sending a series whole (its master and every occurrence of the window) after a change to it but never naming an occurrence that left it (one cancelled or deleted, or one a shorter rule dropped), and only the master's removal when the series goes.
So mp's write-through removes the occurrence it cancels or deletes, removes every occurrence with the series it cancels or deletes, and after an update of a whole series (or a create retry that patches one) drops the sync token of the series' calendar, so the sync right after is a baseline of that calendar's window.
The sync cleans what a change made elsewhere leaves: a removed master takes its cached occurrences and its series row along, and a master that comes with some of its occurrences keeps only the cached occurrences that came, while a master alone prunes nothing.
A new rule is only accepted in the series scope, and a single event does not become a series through `event.update` in phase 2.
What a rule's pattern leaves out is filled from the event's first day (the weekday, the day of the month, the month), a weekly week starts on Monday, and a recurrence patch names its `recurrenceTimeZone`, without which Graph resets it to UTC.
Rejected: trusting the delta to drop the occurrences (ghost occurrences until the daily baseline); reading `GET /instances` after every series write (a second read path, and the design keeps phase 2 off it); reading a master's `cancelledOccurrences` to find an occurrence deleted in Outlook (the delta does not carry it, so one more read per changed series).
Source: implementation of PERSO-255 on branch `calendar-p2-p2s5`, 2026-11-04.
Status: accepted

## 2026-11-06 - Parallel work runs in Worktrunk worktrees, each with its own target dir, and only the main checkout installs mp

Why: long tasks and quick fixes run side by side; `wt switch --create` makes a sibling worktree whose setup hook (in the stowed user config, since this repo is public and its `.gitignore` files are local-only) copies the ignored files a bare worktree lacks, and on the Mac clones `target/` by APFS reflink; `wt merge main` rebases, fast-forwards and cleans up in one step, without squashing.
One installed `mp` and one daemon socket mean a worktree tests but never installs; the live check runs from the main checkout after the merge.
Rejected: hand-made `/var/tmp/mp-<purpose>-<id>` worktrees with `cp -cR` target clones and a shared `CARGO_TARGET_DIR` (manual, and the shared dir broke worktrees); a tracked `.config/wt.toml` and `.worktreeinclude` (public repo, per-machine approval of project hooks).
Source: chat with Sylvain, 2026-11-06 (pi-remote); dotfiles decision of the same day.
Status: accepted

## 2026-11-06 - The full search matches any part of a word, case-insensitively, through a second trigram index beside the word index

Why: Sylvain wants a search for "sanierung" or "DACH" to find "Dachsanierung", as the desktop's list filter does; on the real TUM store a trigram index costs about 60 MB against 4 MB and still answers in milliseconds; keeping the word index lets one- and two-letter terms match word beginnings, which trigram cannot match, and lets search keep working while the new index fills.
The word index's previous answer is a floor: a term sent to the trigram index matches the trigram substring or the word index's former rendering of it, so a typographic apostrophe (`don't` against "don’t"), a hyphen typed as a space (`follow-up` against "follow up") and a body the retention sweep evicted before the backfill still match as before.
Rejected: replacing the word index with trigram (short terms silently match nothing, and a schema bump forces a full resync of every store); a LIKE scan of bodies (bodies live in blobs outside SQLite); the trigram substring alone for a term of three characters or more (the cases above stop matching).
Source: chat with Sylvain, 2026-11-06; the floor from the review of the substring-search branch, 2026-11-06.
Status: accepted

## 2026-11-06 - Blocking a sender is a daemon-kept list shared by all accounts that moves matching Inbox mail to Junk, with no server-side provider rule for now

Why: works the same for Exchange over IMAP, Microsoft 365 and Proton; a Graph inbox rule would need the MailboxSettings.ReadWrite permission and a new consent per account, and Proton Bridge exposes no block list.
Rejected: an Outlook inbox rule through Graph messageRules (Microsoft 365 only, new consent), hiding blocked mail locally without moving it (other clients still show it).
Source: chat with Sylvain, 2026-11-06.
Status: accepted

## 2026-11-06 - Blocking refuses your own address and the domain of any of your account addresses

Why: blocking `@tum.de` from a Sent message would move every colleague's mail to Junk on every account at each sync, and unblocking moves nothing back; the daemon refuses it so `mp block` is guarded as well as the clients, whose chooser dims such an option and says why.
Rejected: a warning only (one Enter away from the damage); a guard in the clients only (the CLI would stay open).
Source: review of the block-senders-ui branch, 2026-11-06, settled by Jean-Claude under Sylvain's PERSO-261 request.
Status: accepted

## 2026-11-11 - No Lume VM is kept on disk between whole-desktop checks

Why: the base, golden and work VMs held about 30 GB of the Mac's disk for checks that ran once (PERSO-271), while the webview specs cover almost every change.
Rejected: keeping the golden VM only (the three share most of their blocks, so it frees little); compressing the golden VM onto the home server drive (a restore that saves little over a fresh pull and setup).
Source: chat, Mac disk cleanup, 2026-11-11.
Status: accepted

## 2026-11-16 - The Drafts list is ordered by creation time, newest first

Why: an edit or an approval moved a draft to the top under the edit-time order, which made stepping between drafts unpredictable.
Rejected: oldest first (new drafts would land at the bottom of a long list); keeping edit time and pinning the cursor (the rows still jump under the eye).
Source: chat, 2026-11-16.
Status: accepted

## 2026-11-16 - Notes on mail are kept by the daemon and handed to an agent as one batch prompt

Why: Sylvain copies selectors into an agent session one by one; a short note per mail in his own words (or on no mail, for a new one) and one hand-off keep him in the client (PERSO-315).
The notes live in `<data_dir>/notes.json` like the blocked senders, since the store is disposable; the daemon renders the batch prompt so every client sends the same text; the agent closes a note with a result shown on the mail and in its chat, and never sends or approves.
Rejected: notes in the message store (lost on a rebuild); a native chat panel on the Agent Client Protocol for now (a chat interface in two clients, and pi's adapter is young); an MCP server for mail (agents already use `mp`); presets with a configured instruction per key (a two-step prompt and a config section for actions an agent reads from a short text alike; PERSO-443).
Source: design page 2026-11-16_mail-notes-agent-handoff, comment export.
Source: chat, 2026-12-14.
Status: accepted

## 2026-11-16 - The agent opens in a Herdr pane beside the TUI and in a terminal panel inside the desktop app

Why: both keep Sylvain in one window; where it opens is a config key (`[agent] open_in`, with tmux, WezTerm, the same terminal, Paseo and clipboard as alternatives), and the agent is a command line per entry with pi the default, started in `~/pi-remote`.
The desktop's terminal panel is opt-in with `[agent.desktop] open_in = "desktop-panel"`; by default the desktop app sends to the Herdr `email` agent.
Rejected: opening outside the desktop app; libghostty in place of xterm.js for now (Herdr's app draws libghostty natively with GPUI, while a Tauri web view would need ghostty-web, whose xterm-compatible API keeps a later swap cheap).
Source: design page 2026-11-16_mail-notes-agent-handoff, comment export.
Status: accepted, amended by the 2026-12-10 entry "The desktop app sends to the Herdr `email` agent by default, and the terminal panel is opt-in"

## 2026-11-16 - Nothing runs unprompted in the first notes build

Why: a note in a few words already asks for the common actions, and the batch prompt tells the agent how to review a draft (spelling, a missing attachment, unanswered questions, wrong names or dates); review before approve comes first once the loop works, then automatic summaries of the mail from chosen senders.
Rejected: shipping either automation with the first build.
Source: design page 2026-11-16_mail-notes-agent-handoff, comment export.
Source: chat, 2026-12-14.
Status: accepted

## 2026-11-18 - The EWS calendar backend takes three crates: quick-xml, md4 and md-5

Why: quick-xml 0.42 reads and writes Exchange's SOAP answers, and md4 0.10 and md-5 0.10 are the two hashes the NTLMv2 login needs (PERSO-256); all three are small, maintained and without a network or runtime of their own.
Rejected: a hand-written XML reader and hand-written MD4 and MD5 in mp (parser and crypto code to own for no gain); a full EWS or NTLM client crate (none maintained that fits the daemon's own connection and login hold).
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-18.
Status: accepted

## 2026-11-18 - Calendar writes are checked live with the agent's own mailbox as the only counterpart

Why: a write built from schema documentation can mail the wrong people at the wrong notice level; 17 single calls on the TUM calendar, on throwaway events titled "mp test" with assistant@mailypoppins.com as their only attendee, found five differences before the merge (results in `.agents/workflow/2026-11-12-calendar-and-open-tickets/live-checks.md`).
Rejected: merging on recorded answers alone; Sylvain running the calls by hand; a second address of his as counterpart (an agent never sends from his accounts).
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-18.
Status: accepted

## 2026-11-19 - An agent installs mp itself in the main checkout on the home server

Why: the repo's instructions require `cargo install --path .` after every change, and a live check can then run in the session that made the change; the guardrail whitelist already lets exactly that command through (a variant with extra flags prompts, so job limits go in `CARGO_BUILD_JOBS`).
Rejected: Sylvain running every install by hand (each merged fix waited for him).
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19.
Status: accepted

## 2026-11-19 - The website is deployed with a release, not with each change

Why: the pages describe commands, and a page ahead of the released version documents what a user cannot install yet.
Rejected: deploying after every merge.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19.
Status: accepted

## 2026-11-19 - Base UI's unnamed focus guards are left as the library renders them (PERSO-278)

Why: the two unnamed buttons are the library's focus guards on Apple WebKit, which a pointer never reaches; the report exists upstream as mui/base-ui#5237, where the maintainer calls the role intended (VoiceOver needs it to move focus into a popup); every button of the app itself has a name.
Rejected: a second upstream issue; an app-level observer that names them (guesses at the library's markup); a patched dependency (carried on every update).
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19; `.agents/research/2026-11-19-packaging-caldav-baseui.md`.
Status: accepted

## 2026-11-19 - A contact's count is the mail ever seen, and a delete does not lower it (PERSO-237)

Why: the count ranks correspondents for completion, and deleting a mail does not make its sender less of a correspondent; a rebuild must therefore keep deleted correspondents so that it agrees with the live count.
Rejected: lowering the count on delete; marking the index dirty on delete and rebuilding it.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19.
Status: accepted

## 2026-11-19 - The Graph drafts mirror is built before the fake IMAP and SMTP server pair (PERSO-182, PERSO-210)

Why: the mirror is the user-visible gain (drafts shared between mp and Outlook on every Microsoft 365 account); the server pair improves the tests only.
Rejected: the server pair first; neither.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19.
Status: accepted

## 2026-11-19 - Proton's re-imported drafts are linked to mp's own by Message-ID (PERSO-183)

Why: Bridge re-imports a pushed draft under a new id but keeps its Message-ID, so the link removes the second, foreign draft on the other machine.
Rejected: documenting the limit.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19.
Status: accepted

## 2026-11-19 - IMAP IDLE pushes INBOX only (PERSO-184)

Why: each pushed folder costs one more server connection, and every other folder waits at most for the 15-minute sync.
Rejected: more pushed folders, until someone asks for them.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19.
Status: accepted

## 2026-11-19 - The desktop app is signed once it has users other than Sylvain (PERSO-84)

Why: the Apple Developer membership costs 99 USD a year, and until then the only user approves the unsigned app once by hand.
Rejected: buying it now.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-19.
Status: accepted

## 2026-11-28 - A send that never reached the SMTP server is retried by the outbox for 24 hours, then parked with a notice (PERSO-330)

Why: a send that failed offline goes out once the connection is back, as in other mail clients, and nothing leaves more than a day late.
Rejected: retrying with no end, waiting 30 s and doubling to 15 min (a mail could leave days after it was written); keeping it parked until a manual retry.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-28.
Status: accepted

## 2026-11-28 - Linux gets one .deb built by cargo-deb in the release pipeline, and nothing else until a user asks (PERSO-198)

Why: one .deb built from the musl binary the release already makes serves Debian, Ubuntu and WSL for about 15 lines of package metadata and one release step; .rpm, AUR, an ARM build, an apt repository and the desktop app on Linux have no user yet.
Rejected: an .rpm as well; the tarball and Homebrew as the only Linux install.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-28.
Status: accepted

## 2026-11-28 - The desktop app reloads config.toml by itself when its window regains focus and the file changed (PERSO-325)

Why: after Open config.toml the edit happens in another app; on focus the app compares the file with the bytes it read when it opened and reloads only if they differ.
Rejected: the Reload button only; reloading on every save (a half-finished save would raise notices); waiting for the editor to exit (GUI editors return at once).
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-28.
Status: accepted

## 2026-11-28 - The provider of the hellin.me mail and personal calendar is not chosen yet (PERSO-254)

Why: Sylvain chose neither OVH Zimbra nor mailbox.org for now; phase 4 is built without waiting for the choice (next entry).
Rejected, for now: mailbox.org Standard; OVH Zimbra Starter.
Source: report page 2026-11-12_calendar-and-open-tickets, comment export of 2026-11-28.
Status: accepted

## 2026-11-28 - CalDAV phase 4 is built now as a generic backend, tested against the OVH Zimbra mailboxes, with libdav, rrule and calcard or icalendar approved (PERSO-257)

Why: the backend is generic CalDAV (D4 of the calendar plan) and needs no provider choice; assistant@mailypoppins.com and info@mailypoppins.com are Zimbra mailboxes, whose CalDAV advertises server scheduling (a read-only probe of 2026-11-28), so it is built and checked there and then on whichever provider holds hellin.me.
Rejected: waiting for the provider choice of PERSO-254.
Source: chat, 2026-11-28.
Status: accepted

## 2026-11-30 - Sylvain runs no hand checks; shipped work counts as working and a bug he meets becomes a new issue

Why: the Mac hand checks piled up on about 55 issues that stayed open for weeks after their work shipped, tested and pushed, and the board no longer showed what was still to build.
A check an agent can run on the Mac stays, for an agent session there (an issue labelled `mac`); what needs Sylvain's eyes is shown to him as screenshots on an agent page rather than handed to him.
Rejected: keeping each issue open until Sylvain checked it in the real app.
Source: chat, 2026-11-30.
Status: accepted

## 2026-11-30 - Remote images in a mail's HTML are a config key, `[reader] remote_images`, off by default and `https:` only (PERSO-352)

Why: Sylvain wants a newsletter's images in the HTML view and controls it in the config, since other mail clients load them at all times.
The default is off because mailypoppins is public and a loaded image tells its server the time and the reader's IP address; this default is an assumption he has not vetoed.
The daemon's renditions follow its live configuration, and a client that serves or hardens a rendition itself reads the key from `config.toml` at that call.
Rejected: a per-message button and a per-sender list; a toggle in the desktop Settings; `http:` images; serving the key through `config.get`.
Source: chat, 2026-11-30.
Status: accepted

## 2026-12-01 - Stripping a mail's refresh and CSP meta tags stops after eight passes, then writes every remaining `<meta` as text and puts the policy and a UTF-8 declaration ahead of the whole mail (PERSO-354)

Why: a mail that nests the tags costs one pass a layer, so stripping to a fixpoint is quadratic in its size (16 s for 864 kB); no mail program nests them, a real mail needs two passes, and past the limit `&lt;meta` leaves no meta tag and can assemble none.
The declaration each caller writes turns to text with the rest, so `inject_csp_meta` writes its own after the policy, and both go ahead of a doctype because a browser reads only the first 1024 bytes for a declaration and the sender chooses how long the doctype is.
The price is that a mail nested eight or more deep shows its own meta tags as text and is laid out in quirks mode.
Rejected: a single-pass stripping that never needs a second pass (no proof found that it removes what the two recognisers find after a removal joins text); a size or time limit that leaves the rest of the mail unstripped (fails open); the two tags after the doctype (the declaration falls outside the 1024 bytes once the mail writes more than 828 bytes of leading whitespace and doctype).
Source: PERSO-354 and its three reviews, two by Claude subagents and one by GPT-6.2 Astra.
Status: accepted

## 2026-12-01 - `ingest_failures.was_arrival` is an additive column, with no `SCHEMA_VERSION` bump (PERSO-335)

Why: Sylvain asked for an additive column if one is correct, since a bump rebuilds every user's store.
It is correct: a row written before the column reads `NULL` and is not announced, which is what every late-written message was before, and a rebuild drops `ingest_failures` together with every cursor and every message, after which a first sync announces nothing, so a bump would keep no value the additive form loses.
Rejected: bumping `SCHEMA_VERSION` from 8 to 9 (every store rebuilt and synced again for a column whose old rows have no answer under either form); carrying `ingest_failures` across a rebuild (an answer carried without its mailbox's cursor would announce backlog); judging the message again at the pass that writes it (the mailbox's top or the account's newest date has moved past it by then).
Source: the handoff of 2026-12-01 (item 3, "check whether an additive column does it without a rebuild") and Sylvain's answer in that session's plan; `src/store/rebuild.rs` and the test `a_rebuild_drops_the_ingest_failures_with_the_cursors_and_the_messages`.
Status: accepted

## 2026-12-01 - The desktop release build unwinds on a panic, and the `mpmsg` scheme answers on the main thread (PERSO-367)

Why: under `panic = "abort"`, wry's `objc2::exception::catch` cannot catch the exception WebKit throws at a stopped request, and an `mpmsg` answer sent off the main thread raced WebKit's stop of it (tauri-apps/wry#1822), which killed the app on 2026-12-01 after an editor save. Unwinding covers every wry call, Tauri's own `ipc:` answers included; the main-thread answer removes the race in the app's own handler.
Cost: the release binary grows by 5.5 MB (+38.7%, 14.2 to 19.7 MB).
Rejected: keeping `panic = "abort"` with only the main-thread answer (Tauri's `ipc:` answers stay exposed); patching wry with the unreleased fix of PR #1856 (a vendored dependency to carry until Tauri ships it).
Source: chat, PERSO-367.
Status: accepted

## 2026-12-01 - A refused password's hold is kept in `<data_dir>/login-holds.json`, hashed under a key the secrets backend holds (PERSO-309)

Why: a restart sent a refused password up to three times again, and a profile daemon, which stops a minute after its last client, did so at every start; TUM's Exchange refused the stored password of the real account once (2026-11-19), so the next lockout could trace back to restarts. The file is one per data directory and survives a rebuilt store. The refused secret is kept as HMAC-SHA256 under 32 random bytes stored in the active secrets backend (`login-gate-key`), so testing a guess against the file takes exactly what reading the password takes, with the encrypted file and with the keyring alike; a key lost while no daemon held it (a reboot with the kernel keyring, a secrets file that no longer decrypts) loses the kept refusals and no password, and `mp config reset-secrets`, which runs in the daemon, loses none: the list stays and the key is put back.
The reset is the accepted exception to "testing a guess takes what reading the password takes": with the encrypted file the passwords are gone after it, but the kept rows and their key in the new `secrets.enc` remain, so someone who can read both files and knows the machine ID and the uid can still test guesses of a refused password offline (which can be the live one, on a locked account) until the row is dropped, by another password stored and dialled, by an accepted login, or 30 days after the hold ended. That is the cost of a reset that keeps the holds; with the keyring backend the reset exposes nothing new.
Rejected: the account's store (a row is a user name and a secret that two accounts may share, and a store is deleted and rebuilt); an unkeyed hash (a password guess is tested against the file alone); memory only (the restarts above); a key derived from the machine ID and the uid (with the keyring backend the file would be the first password-derived data on disk that needs no unlocked keyring, and a locked account refuses the correct password, so the hash can be of the live one).
Source: PERSO-309; Sylvain approved persisting the holds on 2026-12-01.
Status: accepted

## 2026-12-02 - Notes on mail cross between the two machines through a folder on each account's own server (PERSO-373)

Why: the server is the one place both machines reach for every account, and the drafts mirror already proved the append, read and exclusion paths on IMAP and Graph; `notes.json` stays the local copy, so notes keep working offline and survive a rebuilt store.
The folder holds one message per version of a note, its stamp in the `Message-ID` because Proton Bridge drops `X-` headers; the daemon merges note by note on a per-note hybrid logical clock `(ms, n)` carried in the stamp (a write takes the later of its time and the clock of the version it changed, and counts `n` up when that leaves `ms` where it was), so neither two writes in one second nor a machine whose clock runs behind undoes an edit, while two machines' offline edits go by time rather than by how many each made (a plain write counter let two early edits beat one later edit), and `updated` stays the time a client shows; a cleared note leaves a tombstone kept for good in the file and in the folder, and only a tombstone clears a note: a note or tombstone missing from the folder goes up again from the file, never dropped, so a lost append answer, a message deleted by hand or a folder created again loses nothing, and a machine away for however long still meets the clear (a 30-day expiry with a drop on absence let a lost append answer or a long-offline edit undo a clear); the sync tick publishes `note.changed` when the merge changed the list.
On Graph a version is created in Drafts and moved into the folder; one left in Drafts by a failed move is reused on a later pass only while Drafts still lists the exact `(id, changeKey)` recorded in `notes.json` under the version's `Message-ID`, so a copy someone edited or addressed in the meantime is never moved, and a new one is created instead.
Every account syncs unless `[accounts.notes] sync = false`; the folder is hidden by Graph `isHidden` and by EWS `PR_ATTR_HIDDEN` where the account has them, and visible but unsubscribed on plain IMAP.
On an Exchange account read over IMAP with an `[accounts.ews]` table the folder is created, read and written over EWS alone, since Exchange's IMAP neither lists, selects nor creates a folder once it is hidden; a visible folder left by an older build is hidden and kept (2026-12-04).
A note crosses under its account's name, which both machines must spell the same, and a note on a draft under the draft's server `Message-ID`; an unmirrored draft's note stays local.
The folder is called `Mailypoppins Notes`, since `Notes` is Exchange's own non-mail folder.
Rejected: storing each note on its message, in Graph extended properties (Exchange only, since IMAP keywords carry no text); Syncthing on `notes.json` (two daemons writing the file at once leave conflict copies, and each daemon must watch and reload it); a note on a draft keyed by its draft id (the drafts mirror imports a draft under another id when its id is not a plain token).
Source: PERSO-373 and Sylvain's answers in its plan.
Status: accepted

## 2026-12-02 - The TUI's hint bar is one line without a box and ends on `Space Views` (PERSO-361)

Why: the status line already says which view is open, so the View box repeated it and took rows from the panes; the bar's right end is the one place left to say how to change the view. `Space Views` names the leader once and costs one hint, where the keys and names of the two other views (`Space c/a Contacts/Calendar`) cost three at 120 columns; pressing Space lists the views.
Rejected: keeping the box and the View box (Sylvain found the box redundant); naming the other views' keys at the right end (three hints at 120 columns); showing the view keys only when every hint fits (they would vanish at 80 columns, where they are needed most).
Source: Sylvain's comments and his answer in the before-0.13 plan, 2026-12-02.
Status: accepted


## 2026-12-04 - A newline in a draft body is a line break in the sent HTML, for the whole body (PERSO-391)

Why: lines typed one under the other are meant as lines, as in a GitHub comment; CommonMark's soft break joined them, and an editor that trims trailing whitespace on save silently removes the two-space hard break, which is how signatures went out as one line. The plain-text part stays the draft Markdown as written.
Rejected: hard breaks in the signature block only; going back to `\` hard breaks in the signature (they show in the plain part).
Source: Sylvain's decision in chat, 2026-12-04.
Status: accepted


## 2026-12-10 - A reply whose headers name a parent in another server conversation joins the parent's thread on Graph accounts as on Gmail, and only the message's own copies and the replies its headers link move with it (PERSO-363)

Why: Graph rows go through the same `resolve_thread_id` as Gmail rows, and the headers are the stronger signal on both, so a merge limited to Gmail would leave a Graph reply's thread to depend on which folder a pass reaches first.
`gather_into_thread` moves only the stored rows that the headers link: a copy of the same message whose `In-Reply-To` agrees or is unknown, and the rows whose `In-Reply-To` names it (the `messages_in_reply_to` index), so a parent stored after its reply gathers it.
A row that shares the reply's server conversation and no header link stays where it is.
Rejected: applying the merge to Gmail rows only (the Graph threading would still depend on folder order); moving the reply's whole server conversation into the header thread (the first version of the fix: it pulled in unrelated mail, and a reused `Message-ID` merged two distinct conversations so that the conversation view hid one of them).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - A drafts-mirror conflict copy whose draft is deleted, sent or retired becomes a draft of its own, and a draft that comes back from the server returns as a conflict copy of it (PERSO-395)

Why: with its draft gone, the copy holds the only text left, and as a conflict it stayed unpushed with nothing to resolve it against.
The reconcile and `enqueue_owed` promote it once the original is in `drafts/.retired/` and no longer in `drafts/` (`reconcile::promote_orphaned_copies`); a copy whose original is merely missing, not retired, stays a conflict.
The promoted draft names the original in its own `replaces:` frontmatter, so the lineage survives a store rebuild and travels in the carrier on IMAP and Graph.
When the other machine pushes the original again, `reconcile::revive_as_conflict` brings it back as a conflict copy of the promoted draft under a fresh id, so one draft stays active and the text of neither is lost.
Rejected: reviving the original as a second active draft beside the promoted one (two unlinked drafts of one message); waiting one more reconcile before promoting (narrows the window without closing it).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - The TUI test that pinned reading `config.toml` for a search hit's remote-images policy is replaced by one that pins the policy the daemon serves (PERSO-407)

Why: `the_reader_setting_of_a_search_hits_rendition_is_read_from_the_file` asserted the behaviour PERSO-407 reports as the bug, that the TUI read `[reader] remote_images` from `config.toml` instead of asking the daemon.
`the_reader_setting_of_a_search_hits_rendition_comes_from_the_daemon` now pins the policy that `config.get` serves: a stale or broken `config.toml` has no say, and no answer from the daemon means strict.
Rejected: keeping the old test and the file read beside the daemon's answer (two sources for one setting, and the TUI could serve a looser policy than the daemon loaded).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - A cancellation sent to nobody is kept on the server's Sent folder on every IMAP account, and by an outbox record row where no server copy may be made (PERSO-389)

Why: the first version filed the cancellation only in the local Sent mailbox under a synthetic UID when the account lets the server file its own sent copies (Gmail, Proton Bridge) or has `save_to_sent = "never"`, and a store rebuild dropped it, so the event read as live again.
Nothing is submitted, so no server copy will ever exist: on an IMAP account the outbox APPENDs the cancellation to the server's Sent folder, on a Gmail or Proton account too, and a hidden outbox row keeps the local copy until it is there.
With `save_to_sent = "never"` no server copy is made, and the record row (`OutboxRow::is_record`) keeps the local copy and its blob for good, which `refile_discarded` restores after a rebuild.
A Graph account cancels no invitation by mail at all and refuses before anything is filed.
Rejected: the local copy alone (lost at a store rebuild); a separate record under the data directory that the agenda reads (a second mechanism where the outbox's rows already survive a rebuild).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - The 15 rows of the CSP parity fixture that kept the old stripping's bug now hold the fixed rendition (PERSO-412)

Why: `crates/mp-core/tests/fixtures/inject_csp_meta_at_307d2565.txt` compares the stripping with the outputs of commit 307d2565, and that commit kept a sender's CSP tag written in another attribute order or quoting, the bug PERSO-412 reports.
Those rows, marked PERSO-412 in the table, take the rendition a browser's parse gives: a CSP tag goes whatever the order, quoting, case and spacing of its attributes; a tag cut by a nested one goes whole when its outer tag holds a CSP `http-equiv`, and its tail stays as text with no `<`; a mismatched quote that leaves the `http-equiv` reading `Content-Security-Policy'  content='a` is no CSP tag and stays.
No other row changed, and the test's doc comment says how to produce the outputs again from 307d2565.
The "CSP cut inside an attribute name" shape left the shared pass-limit check for a check of its own, since it never reaches the limit and adds no declaration.
Rejected: keeping the old outputs and stripping in the old way (the fixture would pin the bug); regenerating the whole table from the fixed code (it would compare the code with itself).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - The IMAP pool's LOGIN-deadline tests start their deadline at LOGIN through a test-only seam, and their time bound stays below the server's hold (PERSO-414)

Why: one dial deadline covers the greeting, STARTTLS, the TLS handshake and LOGIN, and on a loaded machine a starved handshake ate the 300 ms before LOGIN was written.
The `cfg(test)` thread-local `deadline_from_login::during` (`src/imap_client/mod.rs`) makes a dial on the test's thread start its deadline at LOGIN and leave the earlier steps unbounded; production keeps one deadline over every step, and the greeting test, which runs without the seam, pins that the deadline covers the steps before LOGIN.
`dial_past_the_deadline` in `src/imap_client/pool.rs` keeps its upper bound at `HELD` (30 s), since a dial that waited for the server's answer takes at least that long, and it asserts that the error names the deadline ("within 300ms").
Rejected: raising the test deadline to 3 s (still failed at a load of 51); a bound tighter than `HELD` (it would race the machine's load again).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - The TUI's Activity pane keeps the start of an entry taller than the pane and ends its last row in an ellipsis (PERSO-359)

Why: the start of a draft refusal names the line that stops the draft ("Approve failed: line 12: ..."), and at 80 and 100 columns the Mail view's pane has four inner rows, so keeping an entry's newest rows cut that line away, a regression from the ellipsis cut that kept the start before the pane wrapped entries.
An entry that fits keeps its whole wrap.
Rejected: keeping an over-tall entry's last rows as a scroll would (the Sonnet reviewer's reading, which hides what the change exists to show).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - The Graph silent-refresh test bounds the refresh at 20 s and awaits it under an outer timeout of that bound (PERSO-419)

Why: the endpoint answers after 10 minutes and the refresh's deadline is 200 ms; 20 s is 100 times the deadline, well above the 3 s the old bound tripped on near a load of 50, and well below `LOGIN_DEADLINE` (60 s), so a refresh that waits on a fixed deadline of its own fails it.
The outer `async_std::future::timeout` makes a regression fail at the bound instead of hanging for the endpoint.
Rejected: 60 s without an outer timeout (the worker's first fix: a refresh with a deadline of its own between 3 and 60 s would pass, and a regression would hang for 10 minutes).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - The flaky cancel of a pass that joined another client's sync tick is a test race, not a lost cancel (PERSO-420)

Why: an `operation.cancel` reply means the joining pass's token is shut, and the cancelled client reads "cancelled" from the operation registry; a cancel that lands after the tick passed its stop point is too late, and the tick's "succeeded" describes a pass that did finish.
The test released the tick as soon as the cancel replied, before the joiner asked the tick to stop; it now waits for the daemon's "joined" and "stopping that tick" log lines.
The daemon stores the stop flag before it writes that line, a change of order only, so the line witnesses the flag.
Rejected: treating it as a production bug with a red test and a daemon fix (no window was found in which a cancel is lost).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - Graph listings fail at their page bound instead of answering short, and the folder walk goes 300 levels deep (PERSO-250)

Why: a short listing read as complete made a folder past the cut read as missing (the catalogue marked it so), and a lookup by `Message-ID` that stopped at its first page missed a folder's later copies for a move, a delete or a reply mark.
The lookup follows `@odata.nextLink` and, like `list_folder_level`, errors once `MAX_ENUMERATION_PAGES` (250) pages still have more to come.
`MAX_FOLDER_DEPTH` is 300, Exchange Online's own maximum folder depth, so a mailbox Exchange accepts is never cut, and a tree deeper than that is an error.
Rejected: keeping the silent truncation at the page cap; keeping the old 8-level folder walk (it dropped deeper folders with no signal).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - A queued message change names its mail, and its commit re-checks the row's mailbox and `Message-ID`, never its UID (PERSO-251, PERSO-249)

Why: SQLite reuses the highest deleted row id, so an op that named its mail by row id alone held back or rolled back a new mail's changes; each op now records the mail it was made for.
An op is addressed from a read before its commit, and a refusal committed in between can roll the row back to another folder, so `Target::At` (`src/pending_ops.rs`) re-checks the row inside the commit's transaction.
A sync can give the row a new UID in the same folder without the op going stale (binding the `-id` placeholder after a move, unbinding a squatter), and the server half finds its copy by `Message-ID` when the UID no longer holds it; comparing the UID would drop a star or read toggle made just as a moved message gets its new UID.
A row whose mailbox or `Message-ID` changed is skipped and logged as a skip, and the client's answer stays as before.
Ops written before the change, with no recorded mail, still hold back and roll back on their message as they did.
Rejected: comparing the whole row, UID included (the reviewers' finding on the first version); reporting a stale address as a failed queueing.
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted


## 2026-12-10 - A client's sync pass waits out a tick in flight and never takes a smaller bound than it asked for (PERSO-258)

Why: a pass that joined the tick already running answered with mail read before the request, so a move or flag made just before `mp sync` did not show. Client passes now wait for that tick and share one pass that starts after them; a pass that waited and then meets a follow-up bounded below its own (`mp sync -n 150` behind `-n 2`) waits that one out too. The daemon's report for a pass that joined a smaller one stays, unreachable today, as a guard and for clients talking to an older daemon.
Rejected: letting a larger pass ride a smaller follow-up and saying it got less (the first version of the fix); removing the now unreachable report (it is the only signal if the rule changes).
Source: Jean-Claude's call in the night run of 2026-12-09, after review; Sylvain may revisit.
Status: accepted

## 2026-12-10 - 0.13 is tagged directly, with no release candidate first (PERSO-198)

Why: Sylvain's choice; the candidate existed only to give the musl build and the Debian package their first run on GitHub's runner, and that first run now happens on the release itself.
Rejected: tagging `v0.13.0-rc.1` first and asking again before 0.13 (the night run's recommendation).
Source: Sylvain's answer on the night-run page, 2026-12-10.
Status: accepted

## 2026-12-10 - A draft accepts an address written as `"Name" <addr>` (PERSO-425)

Why: it is how people and agents write a display name, and written that way the line is invalid YAML, so the whole draft failed to parse.
The parser reads such a line in `to`, `cc`, `bcc`, `from` and `reply-to` as if the whole value were quoted; the file on disk keeps what was typed.
Rejected: keeping the parser strict and documenting the quoted form; leaving it as is.
Source: Sylvain's answer on the night-run page, 2026-12-10.
Status: accepted

## 2026-12-10 - 0.13 builds through the GitHub release workflow, with no local release path (PERSO-198, PERSO-404)

Why: Sylvain clears the GitHub billing lock this week; one release path that has already been tested beats a second one that has to be kept in step with the workflow.
Rejected: a local release script that builds on the home server and the Mac and uploads with `gh` (about a day of work, and a second path to maintain).
Source: Sylvain's answer on the night-run page, 2026-12-10.
Status: accepted

## 2026-12-10 - The TUI gets the cards design, with one line per message in the list, and quiet stays documented as an alternative (PERSO-429)

Why: Sylvain's pick between the two finalists of the mockup round. cards draws every pane as a rounded frame on one shared background, and the focused pane takes a light blue frame and title pill; one line per message was his answer on list density.
quiet, the frameless design with the focused pane on a raised tone and an orange title, is specified in `docs/tui-design/quiet.md` with the sources of its mockups, so it may later become a second mode beside cards.
Rejected: quiet as the built design; focus and paper (a single focused column, and a light paper-like design), set aside after the first round; cards with a card fill inset one cell inside the frame (it reads as a double edge).
Source: Sylvain's answers on the TUI redesign page, 2026-12-10.
Status: accepted

## 2026-12-10 - The mail agent runs in the hc terminal named `email` (PERSO-428)

Why: Herdr already shows a terminal of that name as an agent, and every client finds the running agent by it with `hc ls --json`.
Rejected: `mail-agent`.
Source: design page 2026-12-10_send-to-agent, comment export.
Status: accepted

## 2026-12-10 - A busy agent gets the notes queued as a follow-up after its turn (PERSO-428)

Why: a send must not derail the work the agent is doing, as with Tidemark; the line is typed with `hc keys` and queued with pi's follow-up key `alt+enter`.
A line `hc keys` cannot type falls back to `hc send`, which steers it into the current turn.
Rejected: `hc send` for every send, whose Enter steers a working agent.
Source: design page 2026-12-10_send-to-agent, comment export.
Status: accepted

## 2026-12-10 - One agent per machine lives until Sylvain closes it (PERSO-428)

Why: Sylvain resets its context himself with `/new` or `/prune`, and smart compaction handles the rest; a send reaches the agent on the machine the client runs on.
Rejected: one agent per day; a send to the agent of another machine in the first build.
Source: design page 2026-12-10_send-to-agent, comment export; the machine scope is Jean-Claude's call, not vetoed on that page.
Status: accepted

## 2026-12-10 - The desktop app sends to the Herdr `email` agent by default, and the terminal panel is opt-in (PERSO-428)

Why: Sylvain does not use the panel; the desktop sends through hc as the TUI does, and starts the agent in a new Herdr app tab when none runs.
The panel stays available as `[agent.desktop] open_in = "desktop-panel"`.
Rejected: keeping the panel as the default.
Source: design page 2026-12-10_send-to-agent, comment export.
Status: accepted

## 2026-12-10 - The note prompt of both clients saves the note and sends at once (PERSO-428)

Why: one key sets the note and sends the open notes: Ctrl+S in the TUI, ⌘S or Ctrl+S in the desktop app.
Rejected: Ctrl+Enter, which the TUI reads as a plain Enter because it asks the terminal for no keyboard enhancement.
Source: design page 2026-12-10_send-to-agent, comment export.
Source: chat, 2026-12-14.
Status: accepted

## 2026-12-10 - The routing to the running agent lives in one module of mp-core (PERSO-428)

Why: the TUI, the desktop app and `mp notes send` route through `mp_core::agent_send`, so they reach the agent the same way and one set of tests covers the decisions.
Rejected: a routing per client.
Source: Jean-Claude's call, not vetoed on the design page 2026-12-10_send-to-agent.
Status: accepted

## 2026-12-10 - The batch prompt and the note states stay as they are for the send to the agent (PERSO-428)

Why: the daemon still renders the batch prompt and marks the exported notes handed off; the send only changes how the agent receives the batch file.
Rejected: a new daemon method or a new note state for a queued send.
Source: Jean-Claude's call, not vetoed on the design page 2026-12-10_send-to-agent.
Status: accepted

## 2026-12-10 - The key stays `x`, named "Send to agent" (PERSO-428)

Why: the key is already learned in both clients; the help, the status line and the website name the action "Send to agent".
Rejected: a new key.
Source: Jean-Claude's call, not vetoed on the design page 2026-12-10_send-to-agent.
Status: accepted

## 2026-12-10 - The wide Mail view gives the reader a fixed card of 80 cells, 76 of them text, beside a sidebar of 24, and the list takes the rest (PERSO-429)

Why: Sylvain chose to widen the reader. Many senders wrap their plain text at 72 to 76 characters, and the old reader card of 70 cells held 66 characters of text, so those lines broke in two. At 160 columns the split is 24, 54 and 80; at 150 the list has 44 cells, and every column above 160 goes to the list.
Rejected: keeping the 64/70 split and re-flowing the text; keeping it and letting lines of 72 to 78 characters break.
Source: comment export of the Tidemark page `2026-12-10_tui-redesign`, answer `reader-width`, 10 Dec 2026.
Status: accepted

## 2026-12-10 - In this release the desktop app takes only the list snippet from the TUI's cards redesign (PERSO-429)

Why: Sylvain kept the desktop's share of the redesign to the one feature that comes with a daemon change, built as one unit after that change merges and checked once on the Mac; the other cards features the desktop lacks wait as Plane issues of their own.
Rejected: bringing the quoted-lines fold (PERSO-432), the time of the last sync (PERSO-433) and the position in the conversation (PERSO-434) to the desktop in the same release.
Source: Sylvain's answers on the TUI redesign page `2026-12-10_tui-redesign`, Decided section, 10 Dec 2026.
Status: accepted

## 2026-12-11 - mp's commands become nouns with verbs, and the old flat names stop working in 0.14 (PERSO-436)

Why: 44 flat commands made `mp --help` hard to scan; the nouns are `draft`, `outbox`, `mail`, `attachment`, `notes`, `mailbox`, `block`, `calendar`, `event`, `account`, `config`, `signature`, `contacts`, `hooks`, `daemon`, `completions` and `util`, with `sync` and `watch` kept top-level (full tree in PERSO-436).
Blocking a sender is `mp block add | remove | list`; `store gc`, `cutover`, `dump-mailbox` and `dump-keys` move under `mp util`.
Two commands that do the same thing by different means are merged: `mp invite` into `mp event respond`, which also takes the invitation mail, and `mp send --invite` into `mp event create` (PERSO-437, same release).
For 0.14 and 0.15 an old name fails with an error naming its replacement and pointing at `mp --help`; the table goes in 0.16.
Rejected: hidden aliases for the old names (silent or with a deprecation notice), keeping the flat list with grouped help only, `mp blocklist`, `mp sender`, `mp dev`, and `mp mailbox sync`.
Source: Sylvain's answers on the page 2026-12-11_nested-cli-audit; `mp util` over `mp dev` is Jean-Claude's call, since `gc` and `cutover` serve users as well as developers.
Status: accepted

## 2026-12-11 - The cards look of the TUI merges into main first, and the list snippet follows as a second merge once `perf-list-patch` is in main (PERSO-429)

Why: the snippet (the daemon field, the list row, the reader and the desktop app) changes the same `ListRow` and list SQL as the other agent's branch `perf-list-patch`, which speeds up the mail list and is not in main yet, while the look touches nothing of that branch and need not wait for it.
Rejected: one branch and one merge for the look and the snippet together, the earlier plan.
Source: Sylvain's answer to the question card `merge-order` on the TUI redesign page `2026-12-10_tui-redesign`, 11 Dec 2026.
Status: accepted

## 2026-12-11 - The TUI writes config.toml's `theme` key itself, not through the daemon, under a lock it shares with the daemon's writes (PERSO-440)

Why: the theme is client-side presentation the daemon never reads (OBS-07); a daemon method would apply any unreloaded edit of the file or refuse the theme over an unrelated broken key, and would add a protocol row and a CLI verb for a key one client reads.
The TUI splices the value into the file with `toml_edit` spans in mp-tui (`theme_key.rs`); mp-core keeps only the std `ConfigFileLock`, because the desktop crate links mp-core against its own lock file, whose pins `toml_edit` does not resolve with.
Rejected: a `config.set_theme` daemon method, and saving without a lock (a daemon `config.add_account` between the TUI's read and rename would lose the new account).
Source: the plan `.agents/plans/tui-theme-switch.md` and its review, Jean-Claude's call within PERSO-440.
Status: accepted

## 2026-12-10 - Ingest forces the folder entry of each new body or attachment file to disk before its message row commits (performance campaign, unit D8b)

Why: after the rename that puts a blob file in place, a power cut could lose the file while the committed row that points at it survives; the folder sync costs about 5 to 6 ms per new message when run beside the other writes, and a blob already stored costs nothing unless a folder on its path still owes a sync.
Rejected: leaving the folder entry to the filesystem's own flush (faster, but a recorded message could lose its files).
Source: Sylvain's answer `add` on the question card `blob-dir-fsync` of the page `2026-12-09_perf-campaign`, 10 Dec 2026.
Status: accepted

## 2026-12-10 - A sync keeps one database transaction per message (performance campaign)

Why: the commit of a message's transaction costs 1.8 to 2.6 ms, about 2.4% of a message's ingest time on disk (measured 2026-12-10, before the blob syncs were batched), so one transaction per batch would save little.
Rejected: one transaction per batch of messages.
Source: Sylvain's answer `leave` on the question card `ingest-batch-transaction` of the page `2026-12-09_perf-campaign`, 10 Dec 2026.
Status: accepted

## 2026-12-11 - The mail store keeps each mailbox's message count in a `mailbox_totals` table that three triggers on `messages` maintain (performance campaign, unit D3b)

Why: every `list.patch` carries the mailbox's total after the change, and a `COUNT(*)` per patch costs a scan of the mailbox at each star, read mark or move (twice for a move); the table is built once on the first open of a store that lacks it (about 5 to 8 ms at 60,000 rows, measured), and a later open only checks that it exists.
Rejected: keeping the totals in the daemon's memory (no schema change, but a count of every mailbox at each start, a delta from every writer, and a wrong count after a crash between a commit and its update, where the triggers count inside the writer's transaction); a `COUNT(*)` per patch.
Source: Sylvain's answer `table` on the question card `mailbox-totals-table` of the page `2026-12-09_perf-campaign`, 11 Dec 2026.
Status: accepted

## 2026-12-11 - Schema and durability changes of the performance work wait for Sylvain's go (performance campaign)

Why: they change the live store every client opens or what survives a power cut, and an older binary would meet the change too; a change that keeps a gain and costs nothing goes ahead without a question.
What waits: D6 (an index for unread and flag filters), any new index, `ANALYZE` or other planner statistics, dropping a blob sync, a stored conversation table, and any other schema change, `AUTOINCREMENT` on `messages` included.
Source: the campaign's rules on the page `2026-12-09_perf-campaign` (9 Dec 2026) and Sylvain's answer on the question card `f7-press-gap` (10 Dec 2026); the saved units are in `.agents/handoff/2026-12-11_perf-campaign-saved-units.md`.
Status: accepted

## 2026-12-12 - Agents iterate with `cargo check` and targeted tests; the workspace suite and clippy run once before the merge

Why: the worker "List patch completeness" of the performance campaign ran 58M tokens, mostly waiting on 13 full `cargo test --workspace` and 13 `cargo clippy --workspace --all-targets` runs with over 120 `sleep` calls, each a request near 120k context; it ran `cargo check` 3 times.
Rule: the "Build and test" section of `AGENTS.md`.
Source: Sylvain's question in the session following the 2026-12-12 reflect, 12 Dec 2026.
Status: accepted

## 2026-12-25 - A draft edited while its message waits in the outbox withdraws that message and has to be approved again

Why: the outbox holds the bytes of the moment the user pressed send, so its retry sent the old text and then retired the edited draft as sent, which lost the edit; the wrong version must never go out, and the new one goes out only once Sylvain approves it.
How: the outbox row records a hash of what a recipient would notice of the draft, and a submission from the outbox compares the draft with it first; the withdrawn row stays listed with its reason until the draft is sent again or the row is discarded. A row some recipient has or may have keeps the older rules, since a second send could reach the same people. An edit during the undo-send countdown stops the send the same way, and an edit during the submission keeps the draft, unapproved and under a new `id:`.
Rejected: sending the stored version and keeping the edited draft beside it (the wrong text still goes out); sending the edited text in place of the stored one (a text nobody approved).
Source: Sylvain's answer on the findings page, 2026-12-25.
Status: accepted

## 2026-12-25 - A waiting message whose draft left Drafts on another machine is parked for the user

Why: two machines can hold the same approved draft, and one that sent it removes the server copy; the other's outbox retry then mailed it a second time (review of the state machine audit, 2026-12-25).
How: two reconciles in a row that miss the copy park the row with a notice, the first one already holds it back, and only the user's Retry sends it. The absence counts as it does for a draft without a waiting message, plus one rule: a UID the folder lists without its header is there.
Rejected: withdrawing the row (a draft deleted elsewhere may still be meant to go out, and the user can tell); searching the Sent folder for the message (the other machine sends under a `Message-ID` of its own).
Source: the review's finding and the brief for its fix, 2026-12-25.
Status: accepted

## 2026-12-25 - An invitation is mailed once per request id, and the outbox row carries the id

Why: an answer that came late made the user send the invitation twice (state machine audit, 2026-12-25); the outbox row already survives a restart, so the id needs no store of its own.
How: `send.invite` takes an optional `request_id`, which the desktop form makes when it opens and `mp event create` takes as `--transaction-id` or makes itself; the row keeps it as its draft key, with a hash of what the invitation says. A repeat with the same content answers the first one's outcome, one with other content is refused, and one whose first try provably reached nobody is sent anew.
Rejected: a table of request ids (a second record of what the outbox holds); answering the first outcome for changed content (it would claim the change was sent); mailing the changed content as an update with a higher `SEQUENCE` (an update is an act of its own).
Source: the agent's choice within the brief for the audit's fault 5, 2026-12-25.
Status: accepted
