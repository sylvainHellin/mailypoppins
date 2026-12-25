# Changelog

All notable changes to this project are documented in this file.

## [Unreleased]

### Breaking
- The commands are grouped under nouns (PERSO-436). An old name now fails with a usage error (exit 2) that names its replacement, until 0.16:
  - `mp new`, `reply`, `forward`, `edit`, `list`, `path`, `validate`, `send`, `send-approved`: `mp draft new`, `draft reply`, `draft forward`, `draft edit`, `draft list`, `draft path`, `draft validate`, `draft send`, `draft send-approved`
  - `mp mark-approved`, `mark-draft`: `mp draft approve`, `draft unapprove`
  - `mp delete`: `mp draft delete` for drafts (and `--sent`), `mp mail delete` for received mail; each refuses the other kind of selector with a hint naming the right command
  - `mp list-messages`, `show`, `search`, `export`, `archive`, `move`: `mp mail list`, `mail show`, `mail search`, `mail export`, `mail archive`, `mail move`
  - `mp open`, `save`: `mp attachment open`, `attachment save`
  - `mp list-mailboxes`: `mp mailbox list`
  - `mp block`, `unblock`, `blocked`: `mp block add`, `block remove`, `block list`
  - `mp invite accept|tentative|decline <selector>`: `mp event respond <selector> accept|tentative|decline`, which takes a received invitation mail (`mp://<account>/<mailbox>/<message-id>`, or its key with `--mailbox`) beside an event id
  - `mp send --invite`, and `mp draft send --invite`: `mp event create`, which on an account without a server calendar previews and mails the iMIP invitation as `--invite` did. `--subject` is `--summary`, `--description` is `--body` (or `--body-file`); `--to`, `--cc`, `--start`, `--end`, `--duration`, `--location`, `--uid`, `--sequence`, `-s`, `--no-signature` and `-y` keep their names, `--zone` and `--all-day` are new there, and the server-calendar flags (`--calendar`, `--optional`, `--room`, `--teams`, `--reminder`, `--no-reminder`, `--show-as`, `--repeat`, `--transaction-id`, `--json`) are refused on such an account, as the invitation-by-mail ones are on an account with a server calendar (PERSO-437)
  - `mp store gc`, `cutover`, `dump-mailbox`, `dump-keys`: `mp util gc`, `util cutover`, `util dump-mailbox`, `util dump-keys`
  - unchanged: `mp <selector>` (draft preview), `sync`, `watch`, `outbox`, `notes`, `calendar`, `event`, `account`, `config`, `signature`, `contacts`, `hooks`, `daemon`, `completions`
- Notes for the agent are free text only (PERSO-443): `n` opens on a text line in the TUI and the desktop app, Enter saves, Ctrl+S (⌘S) saves and sends, and Enter on an empty line clears the mail's note. `mp notes presets`, `--preset`, the `note.presets` method, a note's `preset` and `[notes] presets` are gone; a config that still names `[notes] presets` loads with a warning, and a stored note set with a preset keeps its text and loses the preset. The batch prompt's opening carries the checklist the Review preset gave.

### Added
- TUI: an `abyssal-trench` theme (also spelled `Abyssal Trench`), the palette of the Rex terminal's dark theme Abyssal Trench and of the `abyssal-trench` themes of pi, superfile and Neovim: the abyssal ground, and the Rex cursor green for the focus frame, the cursor bar and unread mail (PERSO-448).
- `scripts/tui-screenshot.sh` draws another theme than the default under `MP_TUI_SCREENSHOT_THEME`, and finds Playwright's Chromium under `~/Library/Caches` on macOS.
- A draft's address field written as in a mail header, `to: "Omar Haddadin" <omar@example.com>`, parses as if quoted whole, in memory only, in `to`, `cc`, `bcc`, `from` and `reply_to`; a trailing `# comment` stays a comment, and a quoted typo (`reply_to: "me@example.com" typo`) is still refused at its line (PERSO-425).
- TUI: a draft row in the Drafts list shows a check glyph once approved and a send-clock glyph while it is being sent, from `x` or `cX` until the send settles and while any window's undo hold counts down for it, as the desktop's `approved` pill and `sending` badge do (PERSO-442).
- Daemon: `message.get` takes `note: true` and then answers the row's `note` (or `null`), and `message.html` takes `text_fallback: true` with an optional `body_limit` and answers a message without markup with its text instead of a `-32602` refusal. Both keys are optional and an older daemon ignores them: a client that finds no `note` in the answer reads the note with `note.get`, and one that gets the `-32602` refusal reads the text with `message.get`, as before.
- Daemon: a read, flag, move, archive, delete or block call publishes a `list.patch` event naming the rows it changed in each mailbox, as window rows, with the mailbox's total, so a star now reaches another open client, which heard nothing of it before. The call answers first and one publisher per account sends the patches after it, one after the other, each with the rows as the store holds them when it is sent, so a later patch never carries an older state; the total comes from a per-mailbox count the store keeps (`mailbox_totals`), so a write answers as fast as before at any mailbox size, and a count that drifted from the store (missing for a mailbox that holds rows, or negative) is logged as a warning. A move, delete or block that adds or removes a second copy of a message also updates the other copy's row, a flag write that changes nothing sends no patch, and a client applies an op it does not know as a `reset`; on the 5k bench a flag change sends 468 B of events. `ListRow` no longer carries `uid`.
- Daemon: a sync pass publishes what it committed as one `list.patch` per mailbox: an `insert` of each row it ingested, an `update` of each row whose flags, UID or repaired attachment flag and addresses it rewrote, and a `remove` of each row it pruned, with a `reset` of a mailbox where a UIDVALIDITY reset unbound rows or where the pass named more than 200 rows. `message.fetch`, the restore of a delete the server refused and the blocked-senders runner's moves into Junk publish their rows too, and a drain, a sync pass or a settle that rolled back ops the server refused publishes a `reset` of every mailbox of the account. The copy a send files in Sent, the answered or forwarded flag it sets, a Graph pass's attachment repair and a folder rename still publish no patch.
- Daemon: every change that publishes a `list.patch`, and the re-threading a sync's ingest does, also publishes a `conversation.patch` per mailbox whose conversation list it altered: the conversation rows read with the listing's own fold, a `remove` where a conversation lost its last member in that mailbox, and a `reset` past 200 conversations or 64 kB. A batch that resets a flat list (a UIDVALIDITY reset, a pass naming more than 200 rows of a mailbox, a rollback) resets the conversation list of every mailbox of the account, since a conversation spans mailboxes. Conversation rows carry `ord`. Drafts, notes, a send's Sent copy, a Graph attachment repair, a folder rename and a Gmail or Graph thread merge still publish none; a read toggle in a five-member conversation sends about 1.3 kB per mailbox holding a member.
- TUI: `x` in the notes list (Send to agent) gives the open notes to the pi agent running in the hc terminal `email` when the TUI runs inside the Herdr app or the Herdr TUI: sent while it is free, queued after its turn while it works, steered into its turn when the line cannot be typed, or started in a pane beside the TUI when none runs; tmux, WezTerm and a plain terminal still start a new agent each time. In the note prompt, Ctrl+S saves the note and sends at once (PERSO-428).
- CLI: `mp notes send [--json]` gives the open notes to the pi agent in the hc terminal `email`: sent, queued after its turn, steered into it, or started in the background (PERSO-428).
- Desktop: Send to agent (`x`) gives the notes to the running pi `email` agent through hc like the TUI, starting it in a new Herdr app tab when none runs; the note prompt saves and sends with ⌘S, and `open_in = "desktop-panel"` keeps the terminal panel (PERSO-428).
- `[agent.tui]` and `[agent.desktop]` override `[agent]`'s `harness`, `open_in` and `cwd` for one client; `[agent] harness` names the agent command, and a file that still says `default` reads as before (PERSO-428).
- Daemon: `message.list_window` takes an optional `filter` of `text`, `flagged` and `noted` and answers the window of the rows it keeps with their count as `filtered_total`, and `message.window_ids` answers the ids of every row a filter keeps in list order, for select all; the text rule is the TUI's, now shared in `mp-core`, so both clients will filter alike once they use the window. On the 50k bench a 200-row filtered window takes 154 ms against 4.4 ms unfiltered, since the daemon tests every row of the mailbox, and every id of a 50,000-row mailbox is 289,809 B; a call without `filter` answers as before.
- Daemon: `message.list_window` answers `unsettled: true` when a change of the account was committed or under way and its `list.patch` not yet published; a client then reads the window again at the first `list.patch` of that mailbox above `as_of` instead of applying it, so a change the window already holds is not counted twice. A settle the server refuses publishes a `list.patch` reset of both mailboxes.
- TUI: a daemon that names the optional capability `list.patch.complete` at the handshake lets the TUI fold each `list.patch` of the open mailbox into its flat list, and one that names `conversation.patch.complete` lets it fold each `conversation.patch` into its conversation list, so a flag, read, move, archive, delete or sync no longer reads the whole list again; the cursor, the marks, the expanded conversation and the filter stay on their messages. `mp_client::Connection::open_with` offers optional capabilities at the handshake.
- Daemon: the handshake names the optional capability `list.patch.complete`: every change the daemon makes to a flat list arrives as a `list.patch`. The Sent copy of a send and the answered or forwarded flag on its source, a folder rename, the Graph attachment repairs, a row a reused UID unbinds and a store rebuild now publish one, and a delivered message publishes once instead of twice.
- Daemon: a write outside a sync pass counts as unsettled for `message.list_window` from before its commit, and a `list.patch` batch the publisher cannot open or read the store for, or cannot start its thread for, publishes a `reset` of its mailboxes instead of being dropped with a log line.
- TUI: the command palette lists the built-in themes as `Theme: <name>`, the current one marked; picking one redraws every view at once, at the terminal's colour depth, and saves it to the `theme` key of config.toml with the rest of the file kept, or says in a warning why it could not and keeps the theme for the session. The TUI and the daemon's `config init` and `config add-account` take a lock file, `config.toml.lock`, so neither puts back what the other just wrote (PERSO-440).
- Daemon: the handshake names the optional capability `conversation.patch.complete`: every change the daemon makes to a conversation list arrives as a `conversation.patch`. A note set, closed or cleared, a draft linked to or unlinked from a conversation and a merge of conversations from the server's thread ids now publish one, and a batch the publisher cannot open or read the store for publishes a `reset` of its mailboxes' conversation lists.

### Changed
- `U` cancels a held send in the TUI and the desktop app, where it was `u` (PERSO-447). `u` stays toggle read while a send counts down, so marking a message read in the seconds after a send no longer cancels it; the TUI's status line says `Sending in Ns (press U to undo)` and the desktop card's Cancel button names `U`.
- `mp --help` lists its commands under four topic headings (Mail, Calendar, Setup, Maintenance) instead of one flat list, and the one-line descriptions of `mp draft edit`, `mp draft path` and `mp util dump-keys` are shorter: the editor rule of `mp draft edit` moved to the foot of its own help, and `mp draft path` dropped its internal note.
- The TUI draws every view as cards, in every theme: mail, conversation, reader, calendar, contacts, the palette, the help overlay and the confirm panels. Cards have lower-case titles (`mailboxes`, `activity`, `event`), and every one-line input shows the same thin caret. A top line holds the view pills and the account. The status line holds pills: mode, profile, mailbox, the list and conversation positions as `i/n`, `synced 09:40`, waiting reminders, and in the calendar `week N` and `N to answer`. Key hints follow the pills; one that does not fit is dropped whole, and the line ends on `Space Views` (PERSO-429).
- The TUI's layout follows the terminal's width: from 150 columns Mail shows the sidebar, the list and an 80-cell reader side by side, from 100 to 149 columns the sidebar above the list with the reader beside them, and below 100 one card at a time (PERSO-429).
- Below 100 columns, where the TUI draws no activity card, the Mail view's status line says the latest status message while it lasts, and in the Mail, Contacts and Calendar views a warning or error not yet on screen, such as a failing daemon health check, a bad theme in config.toml or an event that failed to save, raises a `⚠ N (!)` pill on the status line; `!` opens the activity log from each view and clears it (PERSO-429).
- The TUI's mail list shows one line per message under the date headings `today`, `yesterday`, `this week`, `last week` and `older`. The sidebar adds the agent notes and today's agenda under the mailboxes. The reader folds each run of quoted lines into `▸ N quoted lines`, which `T` shows or folds again; its title shows the message's place in its conversation (`3 of 5`), also in flat lists, and its header dates read like `Today 09:12` (PERSO-429).
- On a wide terminal the TUI calendar has a left column with a mini-month that follows the cursor's day, a calendars card with each calendar's colour and an event card that follows the cursor. The week grid takes the full height and its title counts the week's events (PERSO-429).
- The TUI picks its colour depth from the environment: RGB when `COLORTERM` is `truecolor` or `24bit`, 256 colours otherwise, and the terminal's own colours when `NO_COLOR` is set. `glyphs = "plain"` in config.toml draws every mark from plain Unicode, for terminals without a Nerd Font (PERSO-429).
- Opening a noted row in the TUI preview sends one request instead of three: the note and its label come with `message.get`. A plain message in the desktop reader's HTML mode opens with two requests instead of three.
- The desktop reader's text mode reads at most 64 KiB of a message's text, as the TUI preview does, and a longer text ends on a "Load the rest" button that reads the whole of it.
- `message.get` with `body: false` reads no body file: on the 5k bench fixture a headers-only read of the 10 MiB message takes 0.05 ms and reads 0 B, where it took 33 ms and read 10 MiB.
- A repeat `message.html` of the same message reads no file and parses nothing, also when its markup shows images by `cid:`. The daemon keeps the finished renditions of the last messages read, their inline images embedded, up to 16 MiB and 4096 messages. An entry is keyed by account, row and the hashes of the files the markup comes from, and answers only while the message's inline references in the store are unchanged. A plain message asked again is answered without a parse too, and a configuration reload that removes an account drops its entries. For a message with one 256 KiB inline image, a repeat request read the image's file, 262 KB per call, and now reads none. The first `message.html` of a message, which reads and parses its files, runs on the daemon's blocking pool and no longer holds a worker other connections share.
- `calendar.list`, `calendar.view`, `event.get`, `note.list`, `note.get`, `note.export` and `send.outbox_list` read from the account's pooled connections too: on the 5k fixture a warm call of each opens no store and prepares no statement, where it opened one (`calendar.view` two) and prepared 51 to 52 (`calendar.view` 106). A warm `calendar.reminders` prepared one statement per call and now prepares none. The draft, contact, signature, diagnostic, `hook.list` and other `send.*` reads already opened none; `hook.test` still opens the store on each call.
- A daemon request that finds its account's pooled connections all busy waits for one without holding a thread of the daemon's async runtime, so other connections' requests go on being served during the wait; a request that finds a free connection takes it at once, at the cost it had before. Message lists, searches, `mailbox.list` and the streams run their reads on a blocking thread, so their milliseconds of SQLite do not hold a runtime thread either.
- A sync ingests each message without compiling any SQL statement once the store's writer connection has written its first messages, where it compiled 20.5 per new message and 28 per message written again: the transaction, the row, its threading lookups, both full-text indexes and the blob rows now run from the connection's statement cache, which holds 64 statements on every store connection instead of rusqlite's 16 on the writer.
- While the pool stays busy, `message.fetch` and the server copy of a search hit (its `.eml` export and forward) fail with an error naming the account instead of using a folder guessed from the configured mailboxes, and a move, flag or post-send flag reads its server folder on the store it writes to, at one more prepare per mutation (63).

### Fixed
- Editing a draft whose mail still waits in the outbox, or runs its undo countdown, stops that mail: the draft stays in Drafts without its approval, and the CLI, TUI and desktop app say so. The retry sent the old text and then filed the edited draft as sent, which lost the edit. A mail that may already have reached a recipient keeps the earlier rules, so nobody gets it twice.
- A mail waiting in the outbox is no longer sent when its draft was sent or deleted on another machine: it is parked with a notice, and Retry or Discard decides. It needs the drafts mirror.
- A draft that cannot be read when Send is pressed is not sent; a batch sends the others.
- Changes made offline (move, delete, flag) stay queued until the server can be reached, instead of being given up after a number of attempts.
- A mail whose delete the server refused comes back into the list.
- Creating an event again after a timeout no longer makes a second one, and sending an invitation again no longer mails it twice; a repeat with other content updates the event or is refused with the reason, and one that drops the repetition or the online meeting is refused.
- Desktop: the sidebar says why an account's last sync failed.
- TUI: the cursor of the Drafts list stays on its draft when another draft is sent or the list is read again, also across an account switch and on a draft file that does not parse; it kept its row number, so a sent draft above it moved it onto the next one. A draft written, sent or deleted elsewhere in an account that is not on screen no longer leaves that account's Drafts list out of date when you switch back.
- A Graph recipient whose display name is one quoted string with escaped quotes is sent unescaped (`Omar "O." Haddadin`, no backslashes); a name with interior quotes that do not enclose it keeps them (PERSO-425).
- Two threads of the daemon saving the same draft at once no longer make one save fail: each write of a draft file uses its own temporary file.
- An account a configuration reload adds or changes is `opening` until its start has opened the store and committed the account's state, as at the daemon's start: `account.list` and `daemon.status` said `ready` meanwhile, and a store method on an added account opened the store itself and waited on the file's integrity check beside the runtime's, while one on a changed account was served before the start had reseeded its folders and run a block's owed Inbox move (PERSO-109).
- A store rebuilt at open, after a schema change or a failed integrity check, no longer deletes a body, attachment or outbox message that another request of the daemon wrote beside the rebuild, nor the new folder that request was writing into: every other open of that store waits until the rebuild has swept the orphaned blob files. Two requests that found the store unusable at once could each rebuild it: one of them failed with an error such as "table meta already exists" or "database is locked", or kept a connection to the file the other had just deleted, so what it wrote was lost; now the store is rebuilt once and both requests open that file
- A new body or attachment file is durable before its message row commits: after the rename that puts the file in place, the blob store fsyncs the folder that holds it, and the parent of each fan-out folder on its path that was created and not yet synced into that parent, by this write or by another one still on its way, from the parallel write workers. A power cut right after a sync could leave a committed row pointing at a missing file. A blob already stored costs a folder sync only when a folder on its path is still owed one, and a read costs nothing more.
- TUI: a `state.remove` of a message above the cursor no longer moves the cursor onto the next message in the flat list.
- TUI and desktop: an expanded conversation draws the attachment clip on the member that holds the file instead of on its header, which keeps it only while collapsed; a `message.thread` member carries `has_attachments`, which also lets the TUI's reader show the attachment chips of a member it listed with none.

## [0.13.0] - 2026-12-10

### Added
- Daemon: `message.list_window` answers a window of one mailbox's list, up to 1,000 lean rows around a row, an edge, a day, a position or a cursor, with the mailbox's total and the window's position, so a list view no longer has to hold the whole mailbox; a 200-row window is 53,264 B on the 5k bench and 54,626 B on the 50k bench, about 270 B a row, with no store open and no statement prepared per call; no client calls it yet.
- `[reader] remote_images = true` in `config.toml` lets a mail's HTML load images over `https:` from any server the mail names, in the desktop reader and in the browser rendition of a message, a draft and a search hit (default off). Each fetch gives that server the time, your IP address and the name of your browser or of the app, and a mail's styling can make a fetch depend on the window size, the colour scheme and the pointer; `http:` images, scripts, remote stylesheets, fonts, frames and forms stay blocked (PERSO-352).
- Desktop: the reader reads `[reader] remote_images` from `config.toml` at each message, so a saved edit applies to the next mail opened, without a restart (PERSO-352).
- CalDAV calendars: `calendar_backend = "caldav"` with an `[accounts.caldav]` table (`url`, `username`, `password_from`) brings a CalDAV server's calendars, such as OVH Zimbra's, into the CLI, the TUI and the desktop app, with recurring events expanded by mp, create, change, cancel and delete of an event, one occurrence or the whole series, answers to invitations (an invitation mail answers the occurrence it names), free/busy and local reminders; the server sends the invitations, updates and cancellations, or mp mails them when the server does not, the login shows in `mp config show` and desktop Settings, and a refused password is held as an Exchange one is (PERSO-257).
- On a CalDAV server that sends the invitations itself, mp refuses before writing what the server would turn into mail the user did not ask for: deleting a meeting you organize (cancel it instead), and a comment on one occurrence's cancellation when the series holds no change of its own for that occurrence; a server that takes only Digest login says so instead of reporting a wrong password (PERSO-257).
- CalDAV servers that do not send invitations themselves (no `calendar-auto-schedule`, such as Radicale) now invite, update, cancel and answer: mp mails the iTIP message through the account's SMTP and the outbox once the server took the write, even when reading the event back fails, and the CLI, the TUI and the desktop name the attendees it did not reach yet; a create retried under its transaction id never mails twice and reports whom the first mail reached (PERSO-348).
- On such a server, an attendee's reply or an organizer's update or cancellation that arrives by mail reaches the server calendar only when the mail's From names one address alone: the attendee the reply answers for, or the organizer your calendar's copy names or the delegate that copy names as its SENT-BY; mail in Junk or Trash is left out, and a mail that fails the check stays an invitation in the agenda (PERSO-348).
- A CalDAV URL may be plain http on this machine (localhost, 127.0.0.1, ::1), for a local Radicale or DavMail; everywhere else it still has to be https (PERSO-348).
- `mp event update --clear-attendees` removes every attendee, who each get a cancellation, as emptying the attendee list of the TUI and desktop event forms already did (PERSO-348).
- `mp event create --show-as free|tentative|busy|oof|working-elsewhere` sets how the new event's time shows to others, as the TUI and desktop event forms and `mp event update` already could.
- Desktop: after Open config.toml (or `sc`), coming back to the app window reloads the file when it changed, with the outcome Reload in Settings shows (the accounts changed, or the refused line), as `mp config open` and the TUI's `sc` reload once their editor closes; an unchanged file asks the daemon nothing (PERSO-325).
- Every release carries `mailypoppins_amd64.deb`, built by cargo-deb from the static musl binary, so Debian, Ubuntu and WSL install mp with `sudo apt install ./mailypoppins_amd64.deb` (PERSO-198).
- Desktop: a click on a new-mail notification opens that account's Inbox, from any view, with the list focused, and asks first when an embedded editor runs, as any other navigation does; it only brought the window forward (PERSO-305).
- Desktop: the embedded terminal draws Nerd Font icons (editor plugin marks, file-type and git symbols) with the Nerd Fonts symbols font the app now ships, on any machine, with no font to install.
- Desktop: Settings sets the embedded terminal's font family and size (`terminal_font_family`, `terminal_font_size` in `desktop.json`), the family drawn before the app's mono font and the Nerd Font symbols, and open editor and agent terminals take a change at once.
- `mp sync --full` runs the full sync the TUI's `sS` and the desktop app offer, every message of each mailbox, and ^C cancels it as it cancels the quick one.
- A running sync can be cancelled from every client: ^C on `mp sync` (exit 130), `sx` in the TUI, and Cancel on the desktop's "Full sync of <account>…" card or its `sx`; the sync stops at its next mailbox or batch, what it already ingested stays, and a sync of the same account already running (the daemon's own or another client's) stops with it, every client saying its sync was cancelled; a calendar-only account's calendar sync has no point to stop at, so `mp sync` and the TUI say they stopped waiting and it finishes in the daemon (PERSO-321).
- Sync status: a message mp has given up on downloading (the server refuses to send it, or mp could not store it) is listed in `mp sync`'s output, the TUI's sidebar and the desktop app's sidebar, by mailbox and IMAP UID, with the server's words and when mp asks again (a Graph message: on a full sync from the TUI or the desktop app), until a sync brings it in or the server no longer lists it; the server search's second pass narrows a refusal of the whole set to the message refused alone (PERSO-334).
- Microsoft 365 accounts signed in through Graph now mirror drafts to their Outlook Drafts folder, as IMAP accounts do: a draft written in mp appears in Outlook, a draft started or edited in Outlook reaches mp, and `[accounts.drafts] mirror = false` keeps an account's drafts local (PERSO-182).
- `mp config open` opens `config.toml` in your editor and has the daemon reload it when the editor closes, printing the reload, the line the daemon refused, or each key it ignored; `sc` in the TUI does the same (PERSO-320).
- Notes on mail for a coding agent: `mp notes add|new|edit|list|export [--handoff]|done|clear|presets` set a preset (Reply, Decline, Summarize, Explain, Review, Task, Forward) or free-text instruction on a received email, a draft or a new email, kept by the daemon in `<data_dir>/notes.json` so a store rebuild keeps them; the daemon renders one batch prompt for the open notes, and `[notes] presets` replaces the built-in presets while `[agent]` names the agent and where it opens (PERSO-315).
- Notes on mail cross between your machines through a hidden `Mailypoppins Notes` folder on each account's server (hidden from Outlook through Graph, or through EWS on an Exchange account with an `[accounts.ews]` table, which then reads and writes the folder over EWS; unsubscribed on plain IMAP): the later change wins, a cleared note stays cleared on both, and `[accounts.notes] sync = false` keeps an account's notes local; a note on a draft crosses once the drafts mirror carries the draft, and account names must match on both machines (PERSO-373).
- A note follows its mail: it is on the message, not its mailbox, so it survives archiving and moves, every copy carries it, a sent draft's note moves onto the sent message, and list rows, conversation rows and thread members carry its state (PERSO-315).
- TUI: `n` sets a note for the coding agent on a message, a draft or a `v` selection, with the daemon's presets (a letter, Space for free text); a glyph after the star shows open, handed off or done, `fN` keeps the noted mail, and the reading pane shows the note and its result above the body; `N` lists the notes of every account, `y` copies the batch prompt and `x` opens the agent `[agent]` names where `open_in` says (the Herdr app, first under `auto`: a pane split right of the TUI, or a new tab of its space over ssh; a Herdr, tmux or WezTerm pane; this terminal; Paseo; or the clipboard, which only copies), marking the notes handed off only once the agent started (PERSO-315).
- Desktop: the same notes on mail, with the presets as buttons in the note prompt, and `x` starts the agent in a terminal panel beside the reader that survives switching mails (clipboard and paseo as `open_in` names them); batch files under `<data_dir>/notes/` older than a week are pruned by both clients; among equal palette matches, an action the palette runs ranks above a key it lists disabled (PERSO-315).
- Voice snapshots: `[voice_snapshots] accounts` (default `["tum"]`) keeps each draft mp creates for those accounts as created and as sent under `<data_dir>/voice-snapshots/<account>/`, with the subject, the first recipient's domain and the writer's own text and signature; a reply's or forward's attribution, header block and quoted mail are left out, and snapshots older than 90 days are pruned.
- `mp new --to --cc --subject --body-file`, `mp reply --body-file` and `mp forward --body-file` put the text in the draft when it is created, above the signature and the quote.
- `mp daemon status` now names any client that is falling behind on daemon events, with how much is waiting for it and whether its queue overflowed; a healthy daemon prints what it always did, and `--json` lists every connected client under `connections` (PERSO-221).
- `mp send-approved` prints each draft's result as soon as that draft is sent, failures included, instead of all of them at the end; the summary and exit code are unchanged (PERSO-223).
- Profiles: `mp --profile <name>` or `MAILYPOPPINS_PROFILE` runs mp, the TUI, the daemon and the desktop app (`open -n -a mailypoppins --args --profile demo`) on their own config, store, secrets, keyring entries, logs and daemon under `profiles/<name>`; the TUI and the desktop app show the profile's name, the service commands refuse a profile, and a profile's daemon exits 60 s after its last client left (PERSO-176).
- `mp config set-password --stdin` reads the password from a pipe (first line, newline removed, nothing else trimmed), so a script or a password manager can set it; it is refused on a terminal or for an empty line (PERSO-281).
- The activity log filters by level in the TUI and the desktop app: `l` cycles all, warnings and errors, errors, and the overlay names the level shown; the TUI overlay's footer still fits an 80-column terminal (PERSO-218).
- Blocked senders: `mp block <address|@domain>` moves a sender's mail from every account's Inbox to its Junk folder, and mail arriving from them later follows after each sync; `mp unblock` and `mp blocked` manage the list, kept by the daemon for all accounts (PERSO-261).
- A sender is read mailbox by mailbox, never from an address a display name, a comment or an encoded name carries, so a block tests every address of a From while a reply, Copy sender and the list row take the first `Name <address>`; IMAP address headers holding an encoded name are stored from their raw form (older mail is corrected in the background), ordinary headers exactly as before, a quoted address like `"john.doe"@example.com` stays whole, and reply-all no longer cuts a recipient inside a comment or after a stray quote mark (PERSO-261).
- TUI and desktop: `B` on a message, or on a search result already in the local store, blocks its sender's address or its @domain after a chooser that names what is blocked and leaves out your own address and domain and any address the list cannot hold; the status says how many messages moved to Junk and which accounts have no Junk folder, the list drops them at once, and `s b` lists the blocked senders to unblock one; `mp block` and the daemon refuse your own address or its domain; the desktop adds a Block sender button in the reader and two palette rows (PERSO-261).
- Desktop: `pnpm test:e2e` runs WebdriverIO specs in the app's own webview on the fixtures, through a WebDriver server only the `e2e` debug feature embeds; the app stays in the background, and `pnpm bundle` fails if the server is in the app it built (PERSO-271).
- `mp archive`, `mp move` and `mp delete` take several selectors, across accounts (and for `mp delete` across drafts and received mail); a refusal is reported against its selector, the others are still deleted, and the run exits with an error naming how many failed.
- Create a recurring event (daily, weekly on chosen days, monthly on a day or a weekday, yearly; ending on a date, after N times or never) from `mp event create --repeat`, the TUI form's Repeats row and the desktop form's Repeats section, and change, cancel or delete one occurrence or the whole series with `--scope occurrence|series`, the TUI's `o`/`s` chooser and the desktop's This occurrence or The whole series; taking an attendee's proposed time on an occurrence moves that occurrence alone (PERSO-255).
- The TUI help (`?`) lists the event card's own keys in an EVENT CARD section: `p` uses the marked proposed time, `Tab` marks the next, `m` opens the invitation mail (PERSO-255).
- Propose a new time when answering a meeting tentatively or declining it (`mp event respond --propose`, the TUI respond overlay, the desktop RSVP dialog), and as organizer take an attendee's proposal with `mp event update --use-proposal`, `p` on the TUI event card or Use this time on the desktop card, which open the edit form at the proposed time (PERSO-255).
- Create calendar events from mp: `mp event create`, `n` in the TUI Calendar view and New event in the desktop app create a single event on a Graph account with attendees, rooms, a reminder and, on a calendar whose mailbox has Teams, a Teams link; a create that fails keeps the form, and a retry with the same transaction id never makes a second event, and patches the event it made when the retry's fields changed; an all-day event goes out as midnights in its own zone, so it covers the user's days in Outlook (PERSO-255).
- Change, cancel and delete calendar events from mp: `mp event update`, `E` in the TUI Calendar view and Edit in the desktop app change only the fields named, the organizer's whole event or an attendee's own reminder and show-as, through a form that now has a Show as row; `mp event cancel`, `D` and Cancel meeting cancel a meeting the user organizes with a comment the attendees get, and `mp event delete`, `D` and Delete remove an event that tells nobody; each change is written through to Graph, a failed one keeps its form or confirmation as typed, and a retried cancel or delete that already went through counts as done (PERSO-255).
- See when people and rooms are free: `mp calendar freebusy` prints the server's free/busy of the addresses named and of your own calendar as a row of slots per day, and the TUI and desktop event forms, creating or editing, show availability rows for you, the attendees and the rooms on the event's day, the chosen time marked and on an edit the time the event holds now (PERSO-255).
- Calendar reminders: the daemon fires each event's reminder at its minute, once, whichever clients are open; `mp calendar reminders` lists the waiting ones, and a dismiss or snooze from the CLI (`mp calendar reminder dismiss|snooze`), the TUI or the desktop app is written through to Graph, so Outlook stops reminding too; the TUI shows the reminder count in its hint bar and `R` opens the reminders overlay, and the desktop app shows a reminder banner and raises one macOS notification per reminder (PERSO-255).
- `mp move <selector> <mailbox>` moves a received email to another mailbox, server and store, the way `M` does in the TUI (for example out of Junk into the Inbox); the mailbox is a role, slug or label as `--mailbox` takes it, an unknown one is refused with the account's mailboxes listed, the mailbox the message already sits in is refused, and the new selector is printed under `✓ moved`, bare when piped (PERSO-235).
- Config: any key config.toml does not know, anywhere in the file (a typo like `sync_intervall_secs`, a stray `[accounts.mailboxes.spesen]` table that belongs in `[[accounts.mailboxes.extra]]`), now warns, naming the key and its account: on stderr, in the TUI activity log, in the daemon log and as a `config_loaded` health warning, instead of being dropped silently; the config still loads (PERSO-118).
- Desktop: the daemon's health checks that are not ok now show as calm, dismissible lines under the connection banner and in the activity log, from startup and live as they change; each line clears when its check recovers, a dismissed line comes back when its check changes status (a warning that becomes a failure with the same sentence shows again), and the config.toml line offers Open config.toml.
- Desktop: `pnpm preview:browser` in clients/desktop runs the frontend in a browser on the tests' fixture backend, and `pnpm build` fails when an app module loads any part of that backend.
- TUI and desktop: `ga` opens an account picker (#0147); j/k and Enter, or a digit, switch account, Esc and q cancel, and each row shows new mail (the inbox unread count in the app, a dot in the TUI) and whether the account is opening, blocked or failed its last sync. In the desktop sidebar only the selected account starts expanded, a header click expands another for the session, and `ga` Enter on the current account expands it again.
- Conversations: your own messages stand apart in an expanded conversation, with a tinted mailbox label and "Me" as the sender, and a draft reads "Draft" in both clients (PERSO-179).
  A message counts as yours when it comes from the account's address, so a note to self in the Inbox counts, or when it sits in Sent, so a message sent from an alias counts too.
- Conversations: an expanded conversation reads as one block with a visible end, its members tinted and indented, closed by a rule in the desktop and by a corner branch in the TUI (PERSO-179).
- `mp export <selector> [-o <dir>]` writes a received message's raw RFC 822 bytes to `<date>_<subject>.eml`; a Graph message, stored without its raw form, is downloaded through Graph's `$value` export (PERSO-174).
- `mp forward --as-attachment` creates a forward draft carrying the original as one `.eml` (`message/rfc822`) attachment instead of its parts (PERSO-174).
- TUI: `te` saves the message as `<date>_<subject>.eml` into a directory picked like `ts`, and `cF` forwards it as attachment through the forward wizard; the search overlay has both keys for a hit (PERSO-174).
- Desktop: `te`, the reader toolbar's Export .eml and the palette's "Export message as .eml" open an Export dialog (directory field, Browse, last directory); `cF`, the toolbar's Forward as attachment and "Forward as attachment (.eml)" open the forward wizard as "Forward as attachment" (PERSO-174).
- Server search: a result the local store does not hold exports and forwards as attachment without a fetch first; the daemon downloads its `.eml` from the server and leaves it out of the store (PERSO-174).
- Desktop: after an update installed with Later, the next launch restarts the old daemon by itself instead of showing the version-mismatch screen; any other version mismatch still shows it (#0139, PERSO-107).
- TUI and desktop: the g pane jumps are the same in both, `gm` the sidebar, `gl` the message list and `gr` the reader. `gl` is new in both, and `gr` is new in the TUI, where it marks the message read as Tab into the body pane does.
- `mp config show` and the desktop Settings say whether each password and OAuth token is stored, from the new daemon method `account.credentials`; no client reads a secret to say so.
- Signatures are managed through the daemon (`signature.read`, `create`, `rename`, `delete`, `set_default`), and another client's delete shows at once (`signature.removed`).
- Sending a contact as a vCard is one daemon call (`contact.vcard_draft`), contact lists refresh when any client or a sync changes the index (`contact.changed`), and a contact search whose index build was refused says so.
- Mailbox discovery (#0141, PERSO-119): the daemon lists every folder on the server and keeps it by a policy.
  Inbox, Sent, Archive and every folder you created sync on every tick.
  The trash and junk folders and Proton's label folders show the server's counts, and the trash and junk folders download their newest 50 messages so a message moved there keeps its row.
  Exchange's calendar, contact and task folders, Proton's All Mail and Starred, and folders that only hold other folders are ignored.
  `[[accounts.mailboxes.override]]` (`match`, `policy`) changes a policy, and `[accounts.mailboxes.drafts|trash|junk]` names a role folder the server does not mark.
- TUI and desktop: `gf` opens a fuzzy picker over every mailbox of the account, matching label or server name (#0141).
- `mp config show` lists every folder the server listed with its policy, ignored ones included (#0141).
- Setup wizards: `mp config init`, `mp config add-account` and the desktop account wizard ask for the drafts, trash and junk folders, each left empty for the one the server marks, and for policy overrides (#0141).
- Setup wizards: the desktop account wizard tests the connection through the daemon and offers the server's mailboxes before it writes anything, as `mp config init` and `mp config add-account` do.
  In both, every mailbox role also takes a typed name, so a server that lists only INBOX can be set up, and a Microsoft 365 OAuth2 account's SMTP login is tested after the sign-in, a warning rather than a stop when the tenant disables SMTP AUTH.
  A sign-in a wizard staged and then abandoned is dropped by the next wizard sign-in once it is a day old.
- Microsoft Graph: a folder renamed on the server keeps its messages and its sync state under the new name (#0141).
- `mp signature list|show|new|edit|rename|delete|default` manages the signatures and each account's default from the CLI, over the same daemon methods as the TUI's `cs` overlay and the desktop's Signatures dialog.
- `mp -A <account>` with no subcommand opens the TUI on that account; a name no account carries is refused before the TUI starts.
- Drafts are mirrored to each IMAP account's server Drafts folder (#0143).
  A save is pushed within seconds.
  An edit made in Outlook, Apple Mail, the Proton app or mp on another machine comes back within a minute: the Drafts folder is read after every sync and once a minute between syncs.
  A draft changed on both sides keeps the server's version, and your text is saved beside it in `<name>.conflict.md`.
  `[accounts.drafts] mirror = false` turns the mirror off for an account.
- TUI and desktop: the Drafts list shows each draft as synced, pending, conflict or failed (#0143).
- Drafts started in Outlook, Apple Mail or the Proton app appear in mp's Drafts view as Markdown files (#0143).
- A draft approved on one machine is approved on the other, when the copy it reads is mp's own, unedited and with every attachment; an edit in another client brings it back as `status: draft`, and on Proton, whose Bridge drops mp's headers, the approval does not travel (#0143).
  A send of a mirrored draft claims its server copy first, so an approved draft held on two machines goes out once; the send refuses when the Drafts folder cannot be reached.
  A draft sent or discarded elsewhere is never pushed back to Drafts, even when the send key approves it before its refused send, so the claim can never find a fresh copy of it and send it again.
  Every send the guard refuses is logged as a warning naming the account, the draft and its `Message-ID`.
- Sent and discarded drafts move to `drafts/.retired/` for 30 days, and their server copies are removed seconds later (#0143).
  A draft whose server copy was sent or deleted in another client moves there once two syncs in a row miss the copy, and comes back if the copy does.
- A draft's server copy carries nothing in its body beyond the message itself, so a copy sent unedited from another client reveals no Bcc and no frontmatter; mp's own bookkeeping rides in `X-Mailypoppins-Draft-Source` headers, without the Bcc (#0143).
- `draft.set_headers` rewrites an existing draft's recipients and subject in the daemon (#0143).
- Server calendar on Exchange on-premises, phase 3 (PERSO-256): an account with `calendar_backend = "ews"` and an `[accounts.ews]` table (TUM) shows and writes its Exchange calendar over Exchange Web Services, logged in over NTLM with the stored password that table names.
  It reads events and recurring series and offers create, change, cancel and delete, answers to invitations with a proposed new time, reminders, free/busy and room calendars; `mp config show` and the desktop's Settings name the backend and its endpoint.
  A refused EWS login shares the IMAP and SMTP hold of the same user, so a wrong password is not repeated against the server; every read and write kind ran once against TUM's server on 2026-11-18.
- Server calendar, phase 1 (PERSO-200): a Microsoft 365 (Graph) account shows the events of its Outlook calendar, including events created in Outlook or on the phone without an invitation mail, with recurring events expanded into their occurrences, each carrying its series' title, free/busy and all-day state, and all-day events on their days.
  The daemon keeps every calendar of the account from a month back to a year ahead, syncs it after each mail tick through Graph's `calendarView` delta, and re-reads the window from scratch once a day.
  The invitation mails of every account still show, as each account's `imip` calendar, and an invitation the server calendar also holds shows once, as the server's event.
  The new account key `calendar_backend` (`graph` by default on a Graph account, `none` elsewhere) chooses where an account's calendar comes from.
- `mp calendar list` lists the calendars with their account, backend, visibility and colour; `mp calendar view [agenda|day|week]` shows the events of an agenda, a day or an ISO week, with `--on`, `--from`/`--to`, `--calendar`, `--hidden`, `--zone` and `--json`; `mp calendar hide|show <id>` takes a calendar out of every view and back, a local preference that survives `mp calendar rebuild`, which also resyncs an account's server calendar (PERSO-200).
- `mp event show <id>` prints one event's card, and `mp event respond <id> accept|tentative|decline` answers it, through the server for a server event and by iMIP reply for an invitation mail's event (`imip:<row_id>`), with `--comment` and `--no-send-response`; the reply carries the invitation's `VTIMEZONE`, names and threading headers, and every client reports a reply that was not delivered as a failure; an Exchange organizer does not record a reply sent from a Proton account, which turns the calendar part into an attachment (PERSO-200).
- TUI: the Calendar view shows the server calendar and the invitation mails in agenda, day and week layouts (`a`, `d`, `w`; the week falls back to the day grid on a narrow terminal), with `h`/`l` to move, `t` for today, `gt` to jump to a date, `Enter` for the event card, `c` for the calendars overlay where `Space` shows or hides one, and `V` for the respond overlay with Accept, Tentative and Decline, a comment and a send-response toggle (PERSO-200).
  A Graph account whose sign-in predates the calendar shows a re-login banner over the view, which leaves once the new sign-in lands.
- Desktop: the Calendar view has the same agenda, day and week layouts, a calendars panel, an event card with its join link and its invitation mail, and answers with a comment and the send-response choice from the card and the reader; it reloads when any client or a sync changes the calendar, and Settings says when an account needs a new sign-in for calendar access (PERSO-200).
- Daemon: `calendar.list`, `calendar.set_visibility`, `calendar.view`, `event.get` and `event.respond`, and the `calendar.changed` event, which a sync sends only when the cached events moved (PERSO-200).
  `event.respond` answers a server event through Graph's accept, tentatively accept and decline with the comment and the send-response choice, then syncs the calendar at once; `message.invite` names an invitation mail's server event, so the invitation card answers the server event in its place.
- Microsoft Graph sign-in asks for `Calendars.ReadWrite` on an account whose calendar is Graph's; a token from before the calendar keeps mail working, reports the missing scope through `account.credentials` and a `calendar:<name>` health check, and every client shows `calendar needs a re-login (mp config oauth2-login -A <name>)` (PERSO-200).
- Event cards in the CLI, the TUI and the desktop app show a series' rule in words and whether an occurrence was changed, the Teams meeting, each attendee's proposed time, and whether the organizer accepts new times or asks for an answer; an invitation mail's series reads in the same words as the server's (PERSO-255).
  `mp event show --json` adds the occurrence kind, the meeting flags and the occurrence's series with its structured rule, and `calendar.list` reports each calendar's features.
- Calendar backend: a Graph calendar can create, update, cancel and delete events and dismiss or snooze their reminders on the server, sending each time in its Windows zone, looked up for any IANA zone in a table built from every CLDR territory row and alias; event creation, the reminders and the event changes call it (PERSO-255).
- Desktop: Cmd+P opens the command palette, beside `:` and Ctrl+P; the palette row and the key help list it.
- You can update and cancel, from mp, the TUI and the desktop, an invitation you sent by mail, a whole meeting or one occurrence of a repeating one (`mp event update imip:N`, `mp event cancel imip:N`, `--occurrence WHEN`; the TUI's `E` and `D`): the change goes by iMIP at a higher SEQUENCE, attendees you drop get a cancellation, a change is refused while an earlier one still waits in the outbox (discarding that one keeps the version attendees may already hold on the agenda), and each attendee is named as told, waiting in the outbox for a later sync, parked with no verdict, or refused for good; changing a repeating invitation is refused, only cancelling it works (PERSO-204).
- New-mail notifications in the desktop app (PERSO-186): the daemon announces each sync's new inbox mail once the blocked senders and mail hooks ran, leaving out a first sync's backlog, mail moved to Junk, mail already read and the account's own messages, and one client shows it, the desktop app when open, else the TUI with `notifications = true`.
- A Gmail account threads by Gmail's own thread id where the headers cannot: on an IMAP server that offers `X-GM-EXT-1`, mp fetches each message with its `X-GM-THRID`, and a message whose `In-Reply-To` and `References` name nothing stored joins the stored messages of the same Gmail thread. A parent synced after its reply, a reply sent without `References`, and the All Mail, Inbox and Sent listings of one message then show as one conversation; the headers still decide when they name a stored message, as on an Exchange account, so a mail whose headers point into another Gmail thread can sit in two conversations, depending on which folder synced first. Mail stored by an earlier version is asked for its thread id at the next sync of its mailbox (`UID FETCH <uids> (UID X-GM-THRID)`, no header or body) and re-threaded, and a server that is not Gmail is sent the commands it was sent before (PERSO-211).

### Changed
- `mp list-messages`, `mp show`, `mp search`, `mp list`, `mp notes list`, `mp calendar list` and `mp blocked` start no thread besides their own: they ran on a runtime with a worker per CPU core, started before the first request, and now reach the daemon sooner, with the same output.
- `mp list-messages` makes one request after the handshake, where it made one for the mailbox list and then one per mailbox listed, with the same output. A whole-account listing too large for one answer while each mailbox fits on its own is asked mailbox by mailbox as before, and against an older daemon it asks what it asked before.
- TUI: a frame builds, formats and lays out only the list rows its pane shows, so drawing the list and moving its cursor cost the same in a mailbox of 50 000 messages as in one of 5 000.
- A sync writes the body, raw and attachment files of each batch of twenty messages together before it records any of them, so a new message costs about 17 ms instead of 84 ms on an NVMe disk under load, and every message is still recorded only after each of its files is synced and renamed into place, as before; a batch of large messages takes about as much memory as before. Storing a file whose copy on disk has the wrong length now replaces that copy, and opening a message whose body file is damaged writes it again.
- The daemon serves its main store reads (message lists, conversations, thread, bodies, attachments, search, mailbox counts, drafts and outbox badges) from four pooled connections per account, where the runtime had two, with their statements prepared once: a read request no longer opens the store or compiles its SQL, and a daemon holds five descriptors on each account's database after a burst of parallel `mp show` and `mp list-messages` calls, where it held 22 to 24. A read that waits 30 seconds for a pooled connection fails with an error naming the store instead of waiting forever: `mailbox.list`, a whole-account listing, a mailbox asked for by name and the Drafts count answer that error rather than the configured mailboxes alone or no drafts, the outbox badge keeps the counts it shows, and the other readers of the account's folders fall back to the configured ones with a warning naming the account and the caller. `draft.list` and the other draft reads, `note.*`, the `send.*` queries, `calendar.*`, `hook.*`, `diagnostic.*` and `contact.*` still open the store for each request.
- Desktop: the message list mounts only the rows in and near view, so a mailbox of 50 000 messages opens and moves its cursor about as fast as one of 1 000; scrolling, the scrollbar, selection and screen readers still see the whole list.
- Desktop: on a start where the daemon is already connected, the window of a user who had accounts at the last start draws the sidebar, the list and the reader frames at once and fills them when the mailbox arrives, where it showed the connecting screen until then; a first run, a daemon that cannot be reached or runs another version, and the setup screen still show their own screen with no empty frame before it, and the setup screen no longer follows a brief empty frame.
- Desktop: the message list formats its dates with formatters it builds once, so a cold start spends less time before the first rows; the times shown still follow a change of the system time zone while the app runs.
- Desktop: the reader shows a message read recently without asking the daemon again, reads the next message in the direction of travel while the app is idle, skips the messages a held `j` or `k` passes over, and swaps each message into one frame instead of building a new one, so it keeps pace with the list's cursor.
- The website's TUI screenshot shows the rounded outer frame of the default theme and made-up mail; `scripts/tui-screenshot.sh` regenerates it from the TUI's own view code (PERSO-187).
- The daemon's watcher on a Graph account asks the inbox what changed since its previous look (`/messages/delta`), one short request a minute, where it listed the whole inbox every minute; a change of read state in Outlook now syncs as soon as an arrival does (PERSO-223).
- An answer to an invitation whose reply waits in the outbox, was parked or was refused says so in the CLI, the TUI and the desktop as a create or a change does, and `mp invite` and `mp event respond` exit 0 when the answer is recorded and only the reply waits, where all three reported a failure (PERSO-348).
- A reply to an invitation for one occurrence of a series names that occurrence (RECURRENCE-ID), on every account, so the organizer reads it as the answer to that occurrence; an invitation that holds the series' master is answered, and applied, for the whole series wherever it lists the master (PERSO-348).
- An invitation mail newer than the server's copy of its event replaces that copy in the agenda only on a calendar whose server leaves scheduling to mp, and only when it passes the same sender check (PERSO-348).
- Changing only your own reminder or show-as on a CalDAV meeting you organize raises no SEQUENCE, so no attendee gets mail and no earlier answer turns stale (PERSO-348).
- A CalDAV server without a schedule outbox offers no free/busy, and `mp calendar freebusy` says why (PERSO-348).
- Every account's calendar is read again in full once after the upgrade, since events now keep their SEQUENCE (PERSO-348).
- CI and the release workflow use `actions/checkout@v5`, which runs on Node 24.
- A send that never reached the SMTP server (no connection, a host that does not resolve, an untrusted certificate) is now re-sent by the outbox on its own for 24 hours after it was queued, shown as retrying in `mp outbox list`, the TUI and the desktop app, then parked as failed with a notice that `mp outbox retry` (Retry in the desktop outbox) sends it; a drain dials a server out of reach once, not once per message and recipient (PERSO-330).
- Sending uses lettre 0.11.24, its security release (STARTTLS reply injection, SMTP command injection through a bare CR or LF, a quoted local part sent to another address, unbounded reply buffering); the Sent copy is byte for byte what the server was given, a bare reply code such as 550 is a refusal with its verdict, and an address with a no-break space is refused at approval (PERSO-338).
- Tests: every send, RSVP and iMIP row runs over the fake SMTP and IMAP servers, and the `MAILYPOPPINS_DAEMON_FAKE_TRANSPORT` hook is gone from the daemon, which no longer carries a test-only transport (PERSO-331).
- Sending a mirrored draft whose server copy changed since the last sync (an Outlook save, mp on the other machine pushing over it) is refused with nothing removed, the message says so, and the change is pulled at once for you to review and send again; this applies to IMAP accounts too (PERSO-182).
- On a Graph account, a draft above one Graph request (about 2.6 MB as a message) reaches Outlook's Drafts: its copy is created without its largest attachments, which are added one request each, an upload session for a file above 2.5 MB, as a large send adds them; a copy left half built by a crash or a failed upload is removed at the next sync. Only a draft whose text alone is above the cap stays local, still sendable, its push shown as failed once with the reason until the draft is edited (PERSO-182, PERSO-326).
- The editor `mp edit`, `mp signature edit`, `mp config open`, the TUI and the desktop app start is now chosen by one rule: the first of `$VISUAL` and `$EDITOR` that names a terminal editor, else the first one set, else `hx`; a value with arguments (`code --wait`, `emacs -nw`) works in all of them (PERSO-320).
- A config reload now restarts an account whose drafts, trash or junk folder, mailbox overrides or drafts mirror setting changed, instead of keeping the old value until the next daemon restart (PERSO-320).
- Drafts are listed newest created first in `mp list`, the TUI and the desktop app, so editing or approving a draft no longer moves it to the top; the creation time is the draft's `date:` field, else its file name's `YYYY-MM-DD-HHMM` prefix, else the file's modification time, and `mp reply` and `mp forward` now write `date:` too. `mp send-approved` sends in the same order.
- Microsoft 365 (Graph) accounts sync through the same engine as IMAP (PERSO-213, PERSO-301): new mail is downloaded and stored 20 messages at a time instead of a whole folder at once, a cancel takes effect between batches, and a failed download keeps what already landed.
- On a CONDSTORE server (OVH), every quick sync asks for only the flags changed since the last pass across the whole mailbox, so a message marked read elsewhere updates even when it is older than the sync window; Sent copies and draft pushes take their new UID from the server's APPENDUID where UIDPLUS is offered (PERSO-202).
- The body download budget (`body_fetch_deadline_secs`) is spent by a whole sync of the account, all mailboxes together: once it runs out, the mailbox being downloaded and the ones after it keep what they have and resume on the next sync (PERSO-300).
- `mp open`, `mp save`, the TUI's attachment keys and the desktop app's attachment actions list a message's parts through one daemon call, `message.attachments`, which names each part's index; no client derives an index from a position any more. The desktop app requires a daemon that has it (PERSO-222).
- The daemon answers as soon as it starts instead of after opening every account's store: each account is `opening` until its store is open, its store commands wait for it (`mp` says so after a second), the TUI and the desktop app show it opening rather than an error, and a sender blocked meanwhile has its Inbox mail moved once the account is ready (PERSO-109).
- `mp search --local`, `message.search`, the desktop's Cmd+Enter and the TUI's local pass match any part of a word, whatever the case: `sanierung` and `DACH` both find "Dachsanierung"; one- or two-letter terms match word beginnings, and everything the whole-word search found is still found (`don't` matches "don’t", `follow-up` "follow up"); a pasted text of any length is answered, a repeated word counts once, and a store builds the new index in the background after the update, searching whole words until it is ready (PERSO-276).
- TUI and desktop search results run newest first by default; `S` (and the desktop's order button and palette) cycles newest, oldest and best match first and runs the search again. Under newest and oldest first the server's hits merge by date into the local ones as they stream, so unsynced mail from today tops the list; under best match first they follow the local hits (PERSO-273).
- `mp search`, `message.search` and `message.search_server` list hits newest first by default; `--sort oldest|relevance` (`order` on the wire) picks another order, applied in the store's SQL and in the server search's cut, so the limit keeps the right rows (PERSO-273).
- Desktop: Enter in the list filter (`/`) keeps the filter and moves to the filtered list, whose rows j, k and the arrows walk, and Escape in the field clears it, as in the TUI; the local search Enter used to run moved to Cmd+Enter (Ctrl+Enter) and the palette's Search the store, and Shift+Enter still searches the server (PERSO-274).
- `mp delete`, and any delete a client asks to settle, of a message another client already moved or deleted before the next sync (the phone, Outlook) now succeeds and the message stays deleted, on IMAP and on Microsoft 365 (Graph) accounts, instead of failing with "not found" (PERSO-245).
  `mp move` and `mp archive` of such a message still fail and put it back, now saying it was already moved or deleted elsewhere and that the next sync will show where.
  On a Graph account this replaces the old behaviour, where such a move or delete succeeded without changing anything or acted on a copy of the message in another folder; a folder that still holds copies the command cannot tell apart still fails as before.
- `mp invite` and the TUI's `tv` answer through `event.respond`: on a Graph account whose server calendar holds the invitation's event the answer goes through the server, as Outlook sends it, instead of being refused, and `--no-send-response` records it without telling the organizer; other accounts still send an iMIP reply (PERSO-200).
- A forward follows Outlook instead of Gmail, in the CLI, the TUI and the desktop app: the subject takes `FW: ` unless it already opens with `FW:`, `Fwd:` or `WG:`, and the original opens with its From, Sent, To, Cc (left out when empty) and Subject one per line, set bold under a thin #B5C4DF top border in the HTML part, with no `---------- Forwarded message ----------` line; the Sent date reads as Outlook writes it, in the local time zone.
- A forward as attachment (`mp forward --as-attachment`, `cF` in the TUI and the desktop app) has a body holding only the signature, as Outlook writes it, instead of the quoted original the attached `.eml` already carries (PERSO-174).
- TUI: the mailbox sidebar, and the headers pane aligned with it, take at most a third of the column height, so an account with many folders no longer squeezes the email list to a few rows; the sidebar scrolls to the open mailbox as before.
- TUI `ce` and the desktop recipients dialog edit a draft's headers through `draft.set_headers` and no longer write the file themselves (#0143).
- TUI: no password or OAuth token is read in the TUI's process any more; whether an account can sync or send is the daemon's `account.credentials` answer, and `mp` without a subcommand no longer opens the secrets backend.
- TUI: the Contacts view and the compose wizard's recipient completion read the contact index from the daemon (`contact.search`) instead of the cache file, refresh on `contact.changed`, and say on the status line when the index build a search ran was refused.
- TUI: the compose wizard's new draft is the daemon's `draft.create`, `x` approves through `draft.validate` and `draft.approve`, and the attach prompt calls `draft.attach`, as in the desktop app; the wizard lists and opens signatures through `signature.*`.
- Daemon: `contact.search` rows carry `first_seen` and `last_seen`, and `draft.create` records a signature it was asked for in the draft's `signature:` frontmatter, so a later header edit preselects it.
- Desktop: the Contacts view details the cursor contact beside the list as the TUI's detail pane does, with its interactions and the dates a message first and last named it.
- The hidden `--daemon` debug flag is `mp account list --daemon`, the one command it changed; anywhere else it is a usage error.
- Server search: `mp search`, the TUI search overlay and the desktop search bar get the newest `--limit` results across every mailbox from one daemon search; each mailbox is asked for its newest N and only the N newest overall are downloaded (PERSO-175).
  A cut answer ends with "More results than the N shown", N being the results listed, and `mp search --json` carries `truncated`.
  On Microsoft Graph a search that names no mailbox is one query across every folder, so mail in a folder the account does not configure matches too, and each result shows the mailbox or folder it sits in.
- Server search on Microsoft Graph pages through results up to the limit, and when Microsoft's 1000-result cap stops a search every client names the cap instead of suggesting a larger limit (PERSO-175).
  `mp search --mailbox` accepts any folder the server lists, and a mailbox that fails, or a result the server matched but did not hand over after three tries, is reported after the results.
- TUI: in the wide list an expanded member shows its sender under CONTACT and its mailbox under SUBJECT, and in the narrow list a long mailbox label is cut short so the sender stays visible (PERSO-179).
- TUI themes: every text colour of the list reaches 4.5:1 on both list backgrounds (PERSO-179).
  In catppuccin-latte and mailypoppins-light every text colour reaches 4.5:1 on each ground the TUI draws it on, the cursor row and the pickers' cursor included, and borders and faint text reach 3:1; most of catppuccin-latte's text colours are darker than upstream, and mailypoppins-light's cursor orange, cyan and green are a step darker than the app's.
- Desktop, TUI and the Neovim colorscheme: the warning colour clears 4.5:1 on the muted surface (light #B24600, dark #FF7212), and the desktop's contrast check covers that pair.
- `state.bootstrap`: an account's `sync_health` carries `reason`, the error of a failed last pass, and `at`, when that pass finished.
- TUI: every theme that paints its own background (all but terminal) now draws a rounded frame around the whole screen in its border colour, so the TUI no longer runs straight into the terminal's own background; terminal keeps the full window, and an 80-column terminal keeps the full split.
- Server search: every action on a result the local store does not hold works without a fetch first, in the TUI and the desktop app (PERSO-155).
  The attachment list, saving or opening a part, the read-only view and an inline forward read the server's copy through the daemon, which stores nothing and downloads the copy once for all of a result's actions within two minutes; forwarding any result opens the forward wizard in both clients.
- TUI: a server search over all mailboxes is one account-wide query on Microsoft Graph, as in the desktop app and `mp search`, instead of one query per mailbox (PERSO-155).
- `mp <selector>` and the other draft commands still refuse a received-mail selector, and the refusal now names `mp show <selector>` (PERSO-155).
  A refusal of a mailbox given with `--mailbox` names the flag instead of the selector, and the `mp show` it suggests carries that mailbox and the account as one fully qualified selector.
- Desktop: prefix keys wait for the second key, as in the TUI (#0148). After g, f, c, t, s or Space the which-key list stays until the next key; Escape cancels it and does nothing else, and a click drops it.
- `-s/--signature` and `--no-signature` are taken only by `mp new`, `mp reply`, `mp forward` and `mp send --invite`; `-A` is refused by the commands that act on no account (`mp daemon`, `completions`, `dump-keys`, `account list`, `config init|show|add-account|reset-secrets|path`).
- `mp config init` and `mp config add-account` test the login, list the mailboxes, sign in, write `config.toml` and store the passwords through the daemon (`config.probe`, `config.oauth2_login` with `candidate`, `config.init` with `replace`); nothing is written until the last answer.
  A password the daemon fails to store once the file is written is named, with the `mp config set-password <smtp|imap> --account <name>` that sets it, and the wizard ends in an error.
- `mp sync --mailbox`, `mp search --mailbox`, `mp list-messages --mailbox`, hooks, moves and server-search fetches accept any folder the server lists, without a config entry (#0141).
- `mp list-mailboxes` prints each folder's policy and its role, or why it is ignored; on Microsoft Graph it lists the whole folder tree (#0141).
- A server search that names no mailbox covers the folders the account syncs (#0141).
  The desktop's account totals count synced mailboxes only.
- A mailbox name matches a store key first, then a sidebar label, then a server name, in every client, so a folder called Trash is reached by its name rather than the folder the server marks as trash (#0141).
- Setup wizards no longer offer extra mailboxes to sync: the daemon finds and syncs every folder on its own (#0141).
- Desktop: a palette search ranks a match in an action's name above the same match in its section or keys, hides actions whose letters only turn up scattered (`test` no longer lists Toggle flag/star), and lists the action you ran from the palette most recently first among equal matches, also after a restart.
- Desktop: the event form groups its fields into When, People and Details, shows a field's problem only once you leave it or try to create, and its availability grid is a timeline with a row per person, hour gridlines, a legend, the chosen time as a band across every row and a tooltip per slot (PERSO-255).
- TUI event form: the availability rows read like the desktop grid, with You first and each person by name, a legend, hour labels on the gridlines, a glyph and colour per status, the chosen time a band across the rows marked under them, the edit form's own time marked as "this event", and the last rows kept dimmed while the next answer comes; rows that would read the same keep the part of the address that tells them apart (PERSO-255).
- `mp config set-password` without `imap` or `smtp` prompts once and stores the password for both logins, a Graph account is pointed to `mp config oauth2-login`, health, the TUI and a held change or send name that command when the account uses one password, the desktop app offers Set password for both, and a set-password that fails on a full or read-only disk leaves the passwords as they were or says which one is stored (PERSO-297).
- The login gate keeps the logins a server refused in `<data_dir>/login-holds.json`, so a daemon restart, and every start of a profile daemon, goes on holding a refused password where it was instead of sending it up to three times again. The file holds no password: each refused secret is an HMAC-SHA256 under a random key that only the secrets backend holds (`login-gate-key`), so testing a guess against it takes what reading the password takes. `mp config reset-secrets` does not by itself start the schedule over; with `secrets_backend = "keyring"` on Linux a reboot does (PERSO-309).
- Desktop: the dialogs, the wizards, the command palette and the calendar, contacts, settings and outbox views load on demand, and are preloaded once the app is idle after its first paint. The JavaScript loaded before the first paint fell from 1,051.2 kB to 854.1 kB (311.8 kB to 264.1 kB gzip), and the entry chunk to 496.8 kB (150.1 kB gzip).
- Desktop: keys typed while a dialog's code loads reach the dialog once it is drawn, Backspace, the caret keys, Enter and Tab included, and a view opened before its code arrives shows a loading pane.
- Desktop: `pnpm build` fails when the entry chunk or the JavaScript loaded before the first paint outgrows its budget in `scripts/check-bundle.ts`, or when `index.html` names a chunk that `dist/` does not hold.
- TUI: the preview pane reads the row under the cursor before the frame instead of during it, asks `message.get` for at most 64 KiB of the body through its new optional `body_limit`, and drops an answer for a row the cursor has left; the reader view still reads the whole body. At 5k messages with a 10 MiB message on top of the Inbox, the first frame that shows the preview moves 233 kB over the socket instead of 10.8 MB and comes about 8 times sooner, and a move onto that message moves 67 kB instead of 10.7 MB.
- Desktop: the sidebar's tooltips, with the popup and positioning code under them, load on a button's first hover or focus, or once the app is idle after its first paint. The JavaScript loaded before the first paint fell from 821.8 kB to 718.4 kB (254.0 kB to 218.1 kB gzip), and its budget with it.
- TUI: the hint bar at the bottom is one line without a box and the View box under the mailboxes is gone, so the panes gain its rows; the line ends on `Space Views`, which lists the three views when pressed; a pending leader lists only the keys that run in the view the user is in, and while a text input holds the keyboard (the mail filter, the jump-to-date, attach-file and note prompts, the contacts search) the bar names no key (PERSO-361).

### Fixed
- `mp sync` during a running sync waits for it and answers with a pass that starts after the request, at no smaller bound than asked, so a move or flag made just before shows (PERSO-258).
- `mp validate` of a whole account names each draft file that does not parse as invalid, with the line that stops it, and exits 1, instead of answering "No drafts to validate"; a draft selector or `mp discard` naming such a file by its `id:` line reaches it and answers with that line (PERSO-298).
- A change queued on a message whose row id a new mail reused no longer holds back or rolls back the new mail's changes (PERSO-251).
- A change made while a refused move was rolling back is no longer queued against the folder the message left, and a star or read toggle made just as a sync binds a moved message's new UID is no longer dropped (PERSO-249).
- Two copies of one message in one mailbox, one storing its Message-ID with angle brackets and one without, each get their own UID selector and that selector reaches them; notes, `message.fetch`, sent copies, reply threading, post-send flags and mutations reach both copies too (PERSO-247, PERSO-248).
- Graph: a move, delete or reply mark finds a message's copies past the first page of the lookup, and a folder listing that cannot finish (page bound, or a tree deeper than Exchange's 300 levels) fails instead of listing short, so no folder reads as missing (PERSO-250).
- Graph drafts removed for good are no longer re-imported or removed twice: Graph keeps them in Purges under the same id, and mp now reads such a draft as gone (PERSO-378).
- A Graph draft removed for good between the listing and its read is no longer pulled as a blank draft over the local file (PERSO-378).
- A Graph note removed for good is no longer taken in by another machine (PERSO-422).
- A draft action on a draft that does not parse shows the daemon's refusal naming the line that stops it, and the TUI's Activity pane wraps a long entry instead of cutting it, keeping its start when it is taller than the pane (PERSO-359).
- A drafts or notes command after a failed one stops when the folder came back under a new UIDVALIDITY, so a UID read before the failure never removes another message (PERSO-418).
- Drafts-mirror conflicts are settled by hand for the local or the server text: `mp draft resolve`, `cL`/`cS` in the TUI and the desktop app, and the desktop conflict row's buttons; a resolve refuses while a send holds either draft or the draft's file does not parse (PERSO-395).
- A move, flag, delete, post-send flag, body chunk, re-thread, catalogue probe, or drafts/notes folder command cut off mid-answer no longer hands its connection back to the pool, and the drafts folder selects itself again on the fresh connection that replaces it (PERSO-415).
- The reader strips a sender's CSP meta tag whatever the order, quoting or case of its attributes (PERSO-412).
- Test runs keep every home lookup, `~` expansions included, in a sandbox of their own that a later run prunes only once it is a day idle, and the calendar tests no longer fail around midnight (PERSO-410, PERSO-411).
- A first or full sync of a large mailbox no longer slows down as the mailbox fills: storing a new message read every message already in its mailbox and its account, and now reads only the copies that share its Message-ID.
- A move into a folder the server no longer has rolls back at its first refusal, and the account's health check names each configured folder the server does not list (PERSO-390).
- A sync pass on a silent server stops at the first silence, and a listing cut off mid-command never returns its connection to the pool (PERSO-396).
- An unsolicited FETCH is neither a server-search hit nor the drafts mirror's answer (PERSO-364).
- The desktop reader, its draft file, `tb` and the TUI's browser view of a search hit all follow `[reader] remote_images` as the daemon loaded it: each rendition answer names the policy it was written under, a message over 8 MiB is served under the strict one, and no client reads `config.toml` for it any more (PERSO-386, PERSO-407).
- An HTML rendition declares UTF-8 within the first 1024 bytes a browser reads and drops the mail's own charset declarations in any attribute order, never inside a comment, so the reader shows no mojibake (PERSO-366).
- The daemon's log line for a client's initialize names the client's version, with control characters escaped (PERSO-358).
- `mp config show` on a daemon with no account or no valid configuration opens no secrets backend, so a later `secrets_backend = "keyring"` applies without a restart (PERSO-365).
- A read-only folder inside a handle directory is removed, so a daemon start no longer warns that `runtime/handles` cannot be removed (PERSO-372).
- Cancelling an invitation you organize that nobody else was invited to cancels it without sending mail, stays cancelled after a sync, a restart and a store rebuild on every account, and the CLI, the TUI and the desktop say no mail was sent (PERSO-389).
- TUI: the jump-to-date and attach prompts name Enter and Esc on the list pane's border, and an overlay over an armed prompt hides them (PERSO-403).
- Drafts mirror: a conflict copy whose original draft is deleted, sent or retired becomes a draft of its own and is pushed, instead of staying in conflict and unpushed; if the old draft comes back from the server, it returns as a conflict copy of the new one, which names it in `replaces:` (PERSO-395).
- Tests no longer reach the real config or data directories from blocking threads: a thread without a path override resolves into a per-process sandbox, and every program entry point opts back into the real directories (PERSO-369).
- Graph: a store rebuilt while a send waits in the outbox no longer announces the inbox backlog as new mail; once the account has synced, mail held only in Sent still lets the next inbox arrival be announced (PERSO-368).
- A reply whose headers name a parent in another Gmail or Graph conversation lands in one thread with it whichever folder syncs first, also when the reply is stored before its parent; only the message's own copies and the replies that name it move, never other mail of the server's conversation (PERSO-363).
- Desktop: a draft broken by an `e` save stays selected in its place in the Drafts list, also when the editor closes before the watcher reports the save; the Drafts header counts invalid and unlisted files as the sidebar does; and the calendar forms name a date or time field typed only in part as soon as it is left (PERSO-382, PERSO-383, PERSO-387).
- An IMAP connection that dies mid-command no longer wedges its account until a daemon restart (no sync, no drafts push, no send): a command that hears nothing from the server for two minutes fails, the connection is dropped and the next tick dials again, while a large download that keeps receiving bytes, however slowly, is never cut; a body download that goes silent fails the tick instead of reporting it as succeeded, an IDLE wait ends at its bound even when the server keeps it alive with `* OK`, the IMAP socket has TCP keepalive, and an OAuth token refresh times out after 60 seconds (PERSO-394).
- An operation that holds an account's turn for more than 15 minutes is logged at WARN, again each further 15 minutes, and `mp daemon status` and `mp daemon health` name the operation and how long it has held the turn (", turn held by the drafts reconcile for 3h12m"); its release is logged at INFO (PERSO-394).
- A `body_fetch_deadline_secs` too large to multiply no longer stops the account's runtime from starting or panics a quick tick (PERSO-394).
- A line break typed in a draft is a line break in the HTML part it is sent with, in its server copy and in its preview in the desktop app and the browser (`tb`), as in a GitHub comment; lines without two trailing spaces or a backslash ran together, which turned a signature saved by an editor that trims trailing spaces into one line. The plain-text part is the Markdown as written (PERSO-391).
- Desktop: a row or control the keyboard reaches shows its focus ring again: the mail, search, contact and agenda rows, the calendar's events and calendars panel, the row toggles and the reader body drew none, since Tailwind 4's `outline-none` also cleared the outline style the ring needs.
- Desktop: the focused pane's ring runs unbroken down the Calendar's day and week layouts; their sticky day header and all-day band were drawn over it, cutting the line beside them.
- Desktop: the app no longer quits when a reader frame goes away or reloads while its message is still being served, as it did after an embedded editor's save: the answer is handed to WebKit on the main thread, where it cannot race WebKit's stop of the request (tauri-apps/wry#1822), and the release build unwinds on a panic instead of aborting, so wry can catch WebKit's exception on every other path, the app's own calls included (PERSO-367).
- Desktop: a panic is written to `mp-desktop.log` with its thread, file and line and message; an app started from the Finder has no stderr, so a panic left no trace, or only an unsymbolicated macOS crash report (PERSO-367).
- A folder that `config.toml` gives a role, such as `[accounts.mailboxes.archive] server = "Archive1"`, takes the mail stored under its server name to the role at the next listing; it stayed there, out of every mailbox, so TUM kept 84 archived mails nothing synced or showed (PERSO-292).
- The invitation calendar (`mp calendar view`, the TUI's and the desktop's Calendar) leaves out invitation mails in the account's Trash and Junk, so an invitation answered and then deleted, as Outlook does on an Exchange account, no longer shows as unanswered; a copy in another folder keeps the event, and a cancellation in the bin still cancels (PERSO-347).
- Server search on a Proton account finds a non-ASCII word in a header (`subject:für`, `from:Förster`, or free text): Proton Mail Bridge, which mp recognises by its greeting, takes the search and misses the word in an encoded header, so such a query is answered from the local store, with the "local store only" note in the CLI, the TUI and the desktop app (PERSO-324).
- Desktop: after a click on a new-mail notification the keyboard focus lands on the Inbox's selected row once its rows have loaded, where it stayed on the list header's Search server button; any pane whose rows load after the focus moves to it does the same (PERSO-305).
- Desktop: a settled search's line in the list pane wraps, so why the local store answered for the server ("the server cannot search for non-ASCII text…") reads whole at the list's default width, where it was cut after a few words; a running search's line stays one line (PERSO-214).
- `mp event show`, the TUI's Calendar card and the desktop's Calendar card name the occurrences of an invitation mail's series that its organizer cancelled on their own, as the invitation mail's card already did; `calendar.view` and `event.get` carry them as `cancelled_instances` (PERSO-346).
- A calendar-only account, whose one server is its calendar's, no longer has every command warn that its SMTP password is missing (PERSO-318).
- Cancelling a meeting on an Exchange (EWS) calendar with a comment now sends the comment to the attendees; the server had dropped it and mailed the event's own description instead.
- Desktop: the recurring-event chooser (This occurrence or The whole series) keeps its three buttons inside the dialog; "Keep it" stuck out on the left, and a dialog whose buttons do not fit in one row now wraps them.
- `mp config init` and `mp config add-account` answered through a pipe stop with "stdin closed before the setup was answered" once their answers run out, and give up at a refused probe's "Retry? [Y/n]", where they took the end of the pipe for Enter, retried the probe in a loop and filled the daemon's logs.
- Desktop: cancelling the sync of a calendar-only account says it stopped waiting and the calendar sync finishes in the daemon, as `mp sync` and the TUI do, where it said the sync was cancelled; `account.list` now says which accounts are calendar-only (PERSO-339).
- A draft whose frontmatter is not valid YAML is reported with the YAML parser's reason and its line in the file, and a key written twice is named with the line of its second copy, in the CLI, the TUI, the desktop app and the daemon's `draft.invalid` diagnostic, instead of "invalid type: null, expected struct EmailFrontmatter".
- A hook's payload and `MP_HOOK_SELECTOR`, a reply's or forward's source, a sent draft's sent copy, an invitation event's source, `message.fetch` and a restored row name their own copy, UID included, when the mailbox holds a second copy of the message, as `mp show` does (PERSO-340).
- The TUI says "Sync of <account> was dropped: the daemon restarted", as the desktop does, when a sync it started died with a daemon that never announced its stop, once the next daemon connects; before, only a log line recorded it (PERSO-341).
- A sync that joined one already running prints that sync's outcome in `mp sync`, the TUI and the desktop app, where it printed nothing and `mp sync` exited 0.
- A sync cut short by `mp daemon stop` or `restart` says "Sync of <account> cut short by the daemon stopping" in every client, at once in `mp sync` and the TUI and in the desktop when it reconnects to the next daemon, whether it ended cancelled, failed or without its end, and `mp sync` (with `--full` too) exits 1.
- A full sync started while a quick sync is running waits for it and then runs a full sync of its own, instead of reporting the quick one as the full sync.
- A full sync and `mp sync -n` above 100 download their IMAP bodies in slices of the account's body budget until every body is there, where a full sync could end "succeeded" with older bodies left for the next full sync; a send or a queued change goes out between two slices instead of waiting for the whole download.
- `mp daemon install-service --check` warns when the installed service is not the file this version writes and names `--force`.
- `mp export` and `mp save` take the UID selector of one of two copies of a message in one mailbox, as `mp show` does, instead of refusing it as ambiguous with the selector they were given among the choices; `mp show --json` and the mutations answer with that selector too.
- A server search hit names the copy it was found in: a self-sent message hit in Sent gets the Sent copy's selector, not the Inbox copy's, on IMAP and in a Graph search across every folder.
- `mp sync -n N` bounds a sync of the whole account too, where it was ignored for the usual newest 100 per mailbox, and its help gives that 100 as the default instead of 50, which is also the default with `--mailbox` now; a `-n` above 100 is not cut at the body-fetch deadline, and a sync that joins a sync of the account already running that takes fewer messages says so in one line, in `mp sync`, the TUI's status line and the desktop's notice.
- A closed stdout ends any `mp` command quietly, as it ends `cat` (`mp list-messages --json | head`), instead of a panic message.
- A command cut off by its daemon going away, a restart included, says the daemon went away while it ran and what to do next, instead of saying no daemon could serve it and to start one: run it again, or, for `mp event respond`, `mp invite`, `mp event update`, `mp event cancel`, `mp event create` and `mp hooks replay`, how to check whether the answer, change, event or hook run already went through before repeating it.
- TUI: `ss` and `sS` name the account on their progress line, `Full sync (proton)...`, as the startup fetch does, and on the line that says they wait for the current sync.
- `mp daemon stop` and `mp daemon restart` mark a stop that cut work short with a warning sign instead of a red cross, since the stop worked (PERSO-322).
- An IMAP answer mp cannot read is logged and reported in the server's own words, once, instead of as lists of byte values, the watcher's re-read after a change included (PERSO-323).
- A calendar-only account (a calendar_backend and no mail server) syncs its calendar on its own and shows ready instead of blocked; mp sync and the TUI's sync keys sync that calendar and say what it did or why it failed, instead of skipping the account as local-only (PERSO-318).
- Outbox: the desktop shows no Retry on a discarded row and warns correctly before discarding a sent invitation; mp outbox list marks a discarded row, and mp outbox discard says when an invitation's copy is kept (PERSO-308).
- Send: an SMTP refusal reads as the server wrote it, code first ("550 5.1.1 <bob@example.org>: Recipient address rejected: User unknown"), a reply over several lines as one sentence, and a lost connection as "the connection closed before the server answered" (PERSO-336).
- Daemon: the account state a configuration change commits always reaches clients before the `config.changed` that closes it; a coalesced change no longer moves past a lifecycle event queued after it (PERSO-337).
- Sync: a message the IMAP server refuses to send no longer holds back the prune of the whole account: once the server has refused it on three passes over at least an hour it is given up on, asked for again once a day, or at once on a full sync from the TUI or the desktop app (not in a status-only folder), and its mail hooks still fire when it finally arrives; a body chunk the server refuses whole is retried a message at a time, so an outage-like refusal counts against no message (PERSO-333).
- SMTP sends no longer hang on a server that accepts the connection and then goes silent: each recipient's submission ends after 150 s plus 32 s per MiB of message, and the message is parked in the outbox as failed ("no answer from the SMTP server within ...; it may have taken the message"). mp cannot know whether the server took it, so check with the recipient or the server's Sent folder before running `mp outbox retry`, which sends it again; `mp outbox retry` and the desktop's retry confirmation warn that it may already have been delivered whenever a recipient it re-sends to got no verdict (PERSO-330).
- A send that never reached the server (connection refused or timed out, a host that does not resolve, an untrusted certificate) now says why and that nothing was sent ("could not connect to smtp.example.com:587: connection refused; nothing was sent") instead of a raw "Connection error" parked as "no verdict"; it stays parked for `mp outbox retry` as before, without the double-delivery warning, and a message every recipient refused no longer carries that warning either (PERSO-330).
- An invitation update or cancellation that never reached the server says so and that nothing was sent, in `mp event update` and `mp event cancel`, the TUI and the desktop, instead of saying its attendees got no verdict and may have it; a later change refused while it is parked says the same and names its row for `mp outbox retry`, and every outbox hint of a parked attendee names the row or says to find it with `mp outbox list` first (PERSO-330).
- A server that refuses a flag change, a delete, a move's last step, a search, a folder listing or a download now fails the command in the server's own words ("the server answered NO: [OVERQUOTA] Quota exceeded") instead of reporting success or async-imap's debug text; a refused delete restores its message from the server before it answers, and a download the server answers for only some messages keeps those (PERSO-210).
- `mp outbox retry`, and the desktop's retry notice, say a Sent copy was already on the server when the retry found it there, instead of counting it as filed; the desktop no longer calls every finished retry "partly delivered" (PERSO-210).
- `mp archive` and `mp move` print the moved message's selector the way every other command does, without percent-encoded angle brackets (PERSO-210).
- After a store rebuild, sending a mirrored draft whose server copy was changed in Outlook or on the other machine is refused once and the change is pulled for review, instead of the change being deleted and the older text sent (PERSO-327).
- On IMAP accounts, an Outlook save of a draft that mp replaced at the same moment no longer overwrites your local edit: both texts are kept, yours as a conflict copy (PERSO-328).
- After a send whose claim of the draft's server copy failed or lost its answer, the retry no longer deletes an edit saved in Outlook or pushed from the other machine in the meantime (PERSO-182).
- When the other machine took a draft's server copy while this machine was claiming it to send, the retry is refused as sent elsewhere instead of sending the draft a second time (PERSO-182).
- Contacts: deleting mail no longer lowers a correspondent's count after a store rebuild; the rebuild counts deleted mail as the live index does (PERSO-237).
- Drafts on Proton: a draft mp pushed from one machine is imported on the other under its own id instead of showing up as a second, foreign draft (PERSO-183).
- A search with umlauts or other non-ASCII text on a server that cannot search UTF-8 (TUM's Exchange answers BADCHARSET) is answered from the local store, and `mp`, the TUI and the desktop app say that un-synced mail is not covered; before, it printed "No results found". A server search that fails in every mailbox now exits 1 and names the failures (PERSO-214).
- A password the server refused before is no longer sent again at once when the server drops the connection after the login, answers it with something other than a refusal, or the login is cancelled: each counts as one more step of the password's hold, for IMAP and SMTP alike, and a send to several recipients stops at that login and leaves the rest queued instead of logging in again for each (PERSO-307).
- Discarding an invitation update or cancellation an attendee may already have now also files it in the Sent folder on your server with a later sync, so a fresh or rebuilt store still has that version and your next change of the meeting builds on it; the row leaves the outbox list at once, and if the server itself still refuses the copy a week after it first did, mp stops trying and lists the row with a note that this version is only on your machine until you discard it (PERSO-304).
- The TUI now raises reminder and new-mail notifications when no desktop app is open: it announced itself to the daemon as a one-shot CLI command, so it was never chosen to raise them (PERSO-224).
- A cancellation or a moved occurrence of a repeating invitation now meets the occurrence whether the organizer's client wrote its time in UTC or in a named time zone, and a series no longer lists as cancelled an occurrence the organizer has since sent again (PERSO-302).
- A new account's first sync waits for its password instead of logging in without one or with the SMTP password: the account shows blocked with the command that sets it, and the wizards store the IMAP password first; every command a message tells you to run quotes an account or profile name with spaces or shell characters, and names the profile (PERSO-199).
- `mp config reset-secrets` runs over a secrets file this machine cannot decrypt, the case its own error message sends you to; a missing password names the account, which password, and the command that sets it; a command with no configuration, or an `-A` that names no account, no longer warns about a password of a nameless account (PERSO-199).
- Moving, archiving, blocking or deleting a message on a server with UIDPLUS removes only that message (UID EXPUNGE), and no longer also removes messages another client had marked deleted in the same folder; a sync whose flag write fails keeps its previous resume point, on IMAP and on Graph, so the change is asked for again (PERSO-202).
- A full sync no longer holds a whole mailbox in memory: each mailbox is downloaded and ingested one batch of at most twenty messages at a time, and cancelling a sync stops it after the batch in hand instead of after the whole mailbox (PERSO-300).
- An RSVP (`calendar.rsvp`, the mail reply of `event.respond`) asks the server again about a refused SMTP login like every other send the user starts, and a fresh sign-in (`mp config oauth2-login`) lifts a held refusal and sends the queued mail as `set-password` does (PERSO-296).
- A command that reaches a daemon while it is shutting down waits for it to go and starts a fresh one instead of failing after 5 s; under an installed service the start goes through the manager's restart, and two commands racing send one restart between them (PERSO-176).
- The desktop app shows a folder attached to a draft as a folder with its file count and opens the files a send attaches, instead of calling the entry missing; the TUI's `o` on a draft opens the same files from the daemon's answer (PERSO-215).
- The desktop app's version-mismatch screen offers Restart daemon only when the daemon is not the newer side; with a newer daemon it says which app version to update to (PERSO-277).
- Blocked senders: the Inbox moves owed to an account removed from the config are dropped instead of kept forever.
- A refused SMTP login (535 or 5.7.8) no longer fails the queued message as refused by every recipient: it stays in the outbox, the server is asked once instead of once per recipient and not again until the password's hold ends, `mp config set-password` sends it, and health and both clients say the server rejected the SMTP password (PERSO-296).
- A Graph sign-in Microsoft refused (`invalid_grant`) is no longer refreshed on every tick: it is held for an hour, health and both clients say the sign-in expired or was revoked and name `mp config oauth2-login -A <account>`, and the desktop app offers Sign in again (PERSO-296).
- An IMAP folder renamed on the server keeps its local mail and sync position under the new name when the server keeps its UIDVALIDITY and the Message-IDs at its UIDs match (Proton Bridge does); anything less certain, such as OVH, which changes UIDVALIDITY on a rename, still shows the new folder syncing from scratch beside the old one marked missing. A rename, on IMAP or Graph, now moves the listing row and the mail in one transaction (PERSO-185).
- A message body can no longer go missing when a delete, ingest, refusal or outbox step fails halfway: a body's file is removed only after the change that dropped its last reference is committed (PERSO-185).
- A command or the TUI that starts the daemon on demand goes through the installed systemd unit or launchd agent, quietly, and spawns a detached daemon only when no service is installed or its start fails; `mp daemon install-service` over a daemon running outside the service hands it over, leaves the service's own daemon alone when the file is unchanged, and reloads the agent or unit when the file changed (PERSO-219).
- A search hit that a failed move, archive or delete removed comes back when a sync tick rolls the change back, in the TUI and the desktop app, and the TUI's rerun leaves the focus and the typed text of the search form alone (PERSO-286).
- When the daemon refuses a client for a version or capability mismatch, the desktop app's restart screen, `mp` and the TUI name the daemon's version and protocol, this build's, and what is missing, instead of "Daemon version unknown", and say to update the client when the client is the older side (PERSO-277).
- Contact counts stay exact across sends: a send is counted once when its Sent copy is stored, Bcc included, and an RSVP, an event response and an outbox retry count their recipients at once (PERSO-237).
- Two drafts in one account that share an id show as one row, the newer file; deleting it brings the other back instead of removing the row (PERSO-222).
- Opening a message whose body retention evicted shows the body again instead of an empty reader: it is rebuilt from the stored raw message or HTML, or fetched from the server in the background (at most two at a time per account) while the reader says so; `mp show` waits for it, and offline the reader says the body is not available (PERSO-205).
- A message moved, archived, deleted or blocked into Junk by another client or by the daemon leaves every open list and search result at once, without waiting for the next sync, and a search hit comes back when its move is rolled back (PERSO-286).
- `mp validate` and the send preview no longer report a relative attachment that sits beside the draft as missing: validate, preview, the drafts mirror, send and the TUI's `o` resolve an entry through one function, and `mp send` refuses a draft with an empty attachment entry (PERSO-215).
- An account removed by a config reload and added back no longer shows its old last sync (PERSO-220).
- The daemon no longer retries an IMAP login the server refused: the same password waits out its hold, or until `mp config set-password` or a sync you start, a refused tick ends as failed, `mp daemon health`, the TUI sidebar and account picker and the desktop app's status line say the server rejected the password and how to set it (the app opens its password dialog), and a move, flag or draft push queued meanwhile stays queued instead of being rolled back (PERSO-296).
- A password the server refused is asked again after 2 minutes, then 10, then once an hour: the IMAP and SMTP logins of one user and password share the schedule whatever their hosts, one login at a time asks when a hold ends, a login of a refused password left unanswered for 60 s counts as a refusal (a connect that never completes does not), so a wrong password reaches the server 3 times in the first hour and once an hour after, and setting the password or starting a sync or a send asks at once; a daemon restart forgets the schedule (PERSO-296).
- Server search with umlauts or other non-ASCII text sends the value as a UTF-8 literal under `CHARSET UTF-8` (RFC 3501), and a server that cannot search UTF-8 is reported as such (PERSO-214).
- A mail whose body opens with hundreds of blank lines no longer reads as empty: every view (`mp show`, search output, TUI preview, desktop reader, Markdown view) and every reply or forward quote drops a body's leading and trailing blank lines and collapses runs of more than two to one; the stored message is unchanged (PERSO-291).
- `mp daemon start` and `mp daemon restart` wait up to 120 s for a daemon that is up and still opening its stores instead of exiting 4 at 10 s, a command that starts the daemon on demand waits the same way, and `restart` takes `--timeout-secs` (PERSO-109).
- `mp send` no longer reports a delivered mail as failed when a sync tick lands inside its SMTP session (PERSO-280).
- `mp outbox discard` refuses a row that an invite or RSVP send is still submitting, instead of deleting it and turning a delivered mail into a reported error (PERSO-280).
- `mp daemon restart` under an installed systemd unit or launchd agent brings the service back: after the socket stop it asks the manager to restart the service (`systemctl --user restart`, `launchctl kickstart -k`) instead of starting it, which systemd ignored while it still counted the old daemon active (PERSO-109).
- TUI search overlay: `b`, `e`, `r`, `R`, `w`, `cF`, `o` and `B` show their outcome (No HTML version available, Opened in browser, Open failed, Returned from the read-only copy, draft ready, No attachments, block result, Compose cancelled) on the overlay's own line instead of the hidden status line (PERSO-216).
- `mp search` without `--json` prints each hit's selector in its header as a `Selector:` line, the one `--json` reports and `mp show` takes, including for a hit only the server holds.
- Desktop: the window no longer blinks when drafts sync with the server; a shown draft, in Drafts or inside a conversation, re-reads only when its file's content changes and keeps its preview up meanwhile, and `draft.changed` carries that content `version` (PERSO-272).
- TUI: the focused row of a modal form or chooser (event form, RSVP, scope chooser, cancel or delete, calendars, reminders) stays legible on a light terminal in the terminal theme.
- TUI event card: `j`/Down stops when the last line reaches the bottom of the card, a card that fits does not scroll, and `k` responds at once after pressing past the end (PERSO-270).
- Desktop: the reader's text view and the draft preview ask the daemon once per message or draft in dev builds too, through one in-flight join (`joinRead`), and the test harness renders under StrictMode as the app does.
- An occurrence deleted in Outlook as the only one of its series inside the sync window leaves mp's views at the next sync instead of lingering until the daily full re-read: a series master that Graph's delta re-sends alone is read with its instances over the window (PERSO-268).
- The TUI help's EVENT CARD section lists every key the card takes (V, E, D, p, Tab, m, e, j/k, Esc / q / Enter), worded for the card, and the website's and the desktop's key lists follow (PERSO-270).
- The TUI hint bar names the event card (EVENT) and lists the keys it takes for the event in view, the same set as the card's own footer (PERSO-270).
- Desktop: the RSVP dialog takes the focus as it opens, so keys typed straight after `tv`, `V` or Respond follow its order and Tab from Decline reaches the comment; closing still returns the focus to the email or event it came from (PERSO-269).
- An occurrence or a series deleted in Outlook leaves mp's views at the next sync, and the TUI event form keeps the availability count at 80x24 by scrolling its fields with the cursor (PERSO-255).
- An answer to a meeting with a comment and Send response off is refused before the server call, in the daemon on every backend and on the TUI respond overlay's and the desktop RSVP dialog's error line, instead of failing at Graph with HTTP 400 (PERSO-255).
- A store synced by an earlier build re-reads its server calendar in full at the first sync after the upgrade, so an occurrence shows its series rule and kind and a Teams meeting shows as one without `mp calendar rebuild`; the cached events stay on screen until the new baseline replaces them (PERSO-255).
- A move, delete, read toggle or star of a message the server folder holds twice under one Message-ID acts on the copy the store row stands for, by its UID, instead of whichever copy the server listed first, and a reply or forward marks every copy of its source answered or forwarded (PERSO-238).
  A copy whose UID went stale, because another client moved the message out and back, is still found when it is the folder's only copy; a copy another row stands for is never taken in its place, and a move or delete that cannot tell which copy is the row's changes nothing on the server and is undone and reported as failed, from the TUI and the desktop as from `mp` (PERSO-238).
- `mp move`, `mp archive` and `mp delete` of a message one mailbox holds twice list each copy as its own selector, `mp://<account>/<mailbox>/<message-id>/<uid>`, which names that copy, instead of two identical selectors no command could act on (PERSO-239).
- `mp list-messages` (text and `--json`) and `mp search` list each of two copies a mailbox holds under one Message-ID by the selector ending in its UID, which names that copy, instead of printing one selector twice, and so do the TUI's and the desktop's `y`; a page that shows one of the two names it too, and a message held once keeps the plain selector (PERSO-244).
- A sync no longer writes a second row for a message a local move or delete is taking out of the mailbox it lists: two `mp move` legs back to back left a stale inbox row beside the moved one, for a copy the server no longer held, until a later sync pruned it, and a third move of the message was refused as ambiguous meanwhile; a delete in the same window could bring the message back (PERSO-240).
- A sync no longer writes a second row, for a moment, for a message whose move or delete runs while the sync lists the mailbox, when another client had moved the message out and back so its server number changed: the mail no longer shows in both folders until the next sync (PERSO-246).
- On a Microsoft 365 (Graph) account, a move, delete or read toggle acts on the message in the folder the user acted in, and on the item the store row stands for, instead of the first copy a mailbox-wide search returned, which could be the copy filed in another folder: a delete from the inbox could remove the copy in Archive (PERSO-245).
  When the folder holds the message twice and the row's item cannot be told apart, nothing changes on the server, and a move or delete is undone and reported as failed.
  A Graph sync no longer writes a second row for a message a local move or delete is taking out of the folder it lists, as the IMAP sync already did not (PERSO-245).
- The IMAP watcher ticks again for a change that lands while its tick runs, such as the second leg of two moves or mail arriving mid-tick, instead of leaving it to the next scheduled tick (PERSO-240).
- `mp sync` reports rows matched to their new UIDs as "Matched N moved or renumbered message(s) to their new server UIDs"; it said "after a UIDVALIDITY reset" for every move, where no reset happened (PERSO-240).
- `mp move`, `mp archive`, `mp delete` and any message mutation a client asks to settle run their server op once: a sync tick that started while the op was on the server, such as the one the move's own change wakes, no longer ran it a second time and left two copies of the message in the destination, and a star, read toggle or move a client queued on the same message meanwhile waits for it instead of running against the folder the message has not reached yet, where a star was lost (PERSO-236).
- `mp move`, `mp archive` and `mp delete` wait for a change still queued on the same message, such as a star from the TUI a moment earlier, to reach the server before their own, so the star no longer searches a folder the message has already left.
  When that change was refused by the server once, or is still queued after a minute in which no sync held the account (four minutes at most in all), the command changes nothing and says which change it waited for; a long sync running meanwhile no longer makes it give up after a minute (PERSO-241).
  A change a command left half done when the daemon was killed under it no longer makes the next command on the same message wait a minute and give up: it goes back to the queue first (PERSO-241).
- A star, read toggle, move or delete queued on a message after a change the server refused once now waits for that change's retry instead of reaching the server first, where a star queued after a refused move was lost in the old folder (PERSO-243).
  When the earlier change is a move refused for good, the later ones on the message are undone with it and reported as failed without being sent, so the message comes back exactly as the server still has it (PERSO-243).
  An `mp archive` or `mp move` the server refuses, or that gives up waiting, now undoes the same way a star or read toggle queued after it on the message, which otherwise searched the folder the message never reached and was dropped while the message still showed it (PERSO-243).
  Its error now names those undone changes, and the TUI and the desktop app warn about them and reload the rows, as they do for a change the background queue undoes; they were undone without a word before (PERSO-243).
  A star or read toggle refused for good no longer takes the later changes with it: an archive or move made after it still runs, and undoing it no longer clears the replied mark of a reply sent meanwhile (PERSO-243).
  A change made on the message from another client at the moment that undo runs is no longer missed by it and then dropped as already done: it is either undone with the rest or committed once the undo is complete, and an `mp` command waiting on the refused change no longer runs against the folder the message left (PERSO-249).
  A change to a new mail is no longer held back by, refused because of, or undone with a delete still queued for the mail it replaced in the store (PERSO-243).
- Contacts: the index stays complete after every sync and send, so a correspondent no longer needs `mp contacts rebuild` before completion finds them, and a cache built by an older extractor (after an upgrade) rebuilds on the first `mp contacts search` or `stats`, once per account; a rebuild racing a sync or a send no longer loses a correspondent or counts one twice, even when SQLite reuses a deleted message's id (PERSO-234).
- Server drafts mirror: a draft created with `mp new`, a reply, a forward or a client's compose action carries its `server_message_id` from the moment it is written, so the first push no longer rewrites the file under the editor that just opened it, which forced a choice between losing the key and losing the edits (PERSO-231).
- Server drafts mirror: a draft whose file was rewritten without its `server_message_id` (an agent filling in the scaffold `mp new` printed, an editor's stale buffer) gets the key back from its `draft_sync` row, which now records the copy's `Message-ID`; it is pushed over its own copy instead of being taken for sent elsewhere, retired and its copy imported back as a second draft, and its send still claims the copy, so the other machine cannot send it too (PERSO-192).
- `mp config init` and `mp config add-account` no longer let one mailbox take two of the inbox, archive and sent roles, or one of them and the drafts, trash or junk role; a typed name another role holds is refused with the desktop wizard's words ("INBOX is already the inbox mailbox") and asked again, while drafts, trash and junk may still share one.
- Daemon: a start with two or more accounts no longer announces "account:<name> is warn: still opening its store" and then its recovery in the TUI activity log, the desktop health line and the daemon log.
  An account whose start is in flight is ok for its first 30 seconds; a start that fails still fails, and one that takes longer warns.
- Sending over Microsoft Graph: a message too large for one sendMail (a reply with a big attachment) is sent as a draft built from its own MIME, with the attachments uploaded separately, so it stays in its Outlook conversation; an interrupted Graph send, or one Graph answered with a server error after it may have taken it, is resumed on the next start against Drafts and Sent Items, never sent twice and leaving no draft behind (#0063).
- Sending: a draft whose message the outbox sent after a restart or an `mp outbox retry` is retired like one sent at once, on SMTP and Graph accounts, so `mp send-approved` no longer sends it a second time; a draft whose last send went out is refused unless its file names that send, and so is one whose last send may have gone out before it failed, until `mp outbox retry` or `mp outbox discard` settles that row, while a draft every recipient refused can be corrected and sent again (#0063).
- Sending: a send whose start the outbox cannot record, because the write fails or finds the row no longer queued, is held back instead of going out unrecorded, where a crash would have had the resume send it again (#0063).
- Sending over Microsoft Graph: the staged send asks for immutable ids, so the resume still recognises a draft that `/send` has moved to the Outbox or Sent Items (#0063).
- `mp outbox discard` on a Microsoft Graph row answers at once, offline too, and the next sync deletes the draft the row left on the server, never one already on its way out (#0063).
- Sending: a forwarded `.eml` is labelled `7bit` or `8bit` as RFC 2046 requires and is never re-encoded; one with a line over 998 octets goes as `application/octet-stream` under the same name, and so does any 8bit one to an SMTP server that does not offer 8BITMIME, where the send retries once without anything going out twice (PERSO-174).
- Install: the README, the website and the release notes install with `brew install sylvainHellin/mailypoppins/mailypoppins`, since Homebrew 6 refuses a short-name install from an untrusted tap.
- Desktop: a pressed toggle shows as pressed in the dark theme (Theme, Reader, Editor colours, the reader's HTML and Text), and the Calendar view's Past events toggle shows when it is on.
- Desktop: the attachment picker highlights its cursor row (PERSO-159).
- Desktop and TUI: the palette lists the best match first, scored the same way in both clients, so a typed name and Enter run it; while a search runs, each desktop row names its section.
- Desktop: in the outbox view the sidebar highlights the outbox line alone, no longer the selected mailbox of another account beside it.
- Desktop: the screen-reader titles of the palette and of the move picker leave the page when the dialogs close.
- A second warning in config.toml while one is already shown now reaches the TUI and the desktop, and the TUI no longer logs a held warning again after reconnecting.
- Desktop: an update check after choosing Later says the installed update waits for a restart, instead of offering the same version again (#0139, PERSO-107).
- Release: a prerelease tag such as v0.12.0-rc.1 is published as a GitHub prerelease, is never marked latest and skips the Homebrew tap, so installed apps and `brew upgrade` stay on the last release (#0139, PERSO-107).
- TUI: after a daemon restart an account no longer stays `opening` in the account picker and the sidebar; the daemon's word that it is ready ends it and reloads the account's counts, as in the desktop.
- TUI: an account whose last sync failed before the TUI started is marked in the account picker and the sidebar, with the daemon's reason and time, as the desktop's picker marks it.
- The test suite no longer posts real desktop notifications.
- Daemon: a client that bootstraps while the daemon commits a long run of changes is answered at once instead of after the run, and queueing an event for a slow client no longer copies every queued event to look for a duplicate.
- `mp reply`, `forward`, `invite`, `archive` and `delete` now fetch a message the store does not hold, as `mp show`, `save` and `open` already did, so the Sent selectors `mp search` prints work with every command (PERSO-155).
  `archive` and `delete` refuse to act on a copy the store holds in another mailbox and name that copy's selector, and `mp invite` answers from the selector's own account instead of the default one.
- Setup wizards: a Microsoft 365 sign-in for an account being set up is staged under `tokens/candidates/` and becomes the account's token only when `config.init` or `config.add_account` writes the account, so an abandoned `mp config init` leaves a configured account of the same name signed in as it was.
  A connection test of an account being set up never uses a configured account's token, so a candidate named like a configured account cannot carry that token to the servers it names.
- Daemon: a start drops the setup wizards' staged sign-ins written more than a day before, as each wizard sign-in already did, so the sign-in of a wizard never run again no longer stays under `tokens/candidates/` until `config.reset_secrets`.
- A server-search hit from a folder the account does not configure can be fetched, read with `mp show` and `mp save`, exported as .eml and forwarded as attachment in every client (#0141).
- `mp list-mailboxes` printed the special-use attributes without their backslash (`Sent` for `\Sent`) (#0141).
- TUI: the sidebar scrolls to keep the open mailbox on screen when there are more mailboxes than rows (#0141).
- Microsoft Graph: an English config (`Inbox`, `Sent Items`) on a mailbox in another language syncs each role folder once, and a folder name with `&` such as `Q&A-2024` shows as it is (#0141).
- `mp daemon stop` returns only once the daemon's process has exited, so a `mp daemon start` straight after it no longer races the old daemon's last moments.
- Daemon: a `state.bootstrap` waiting at the state gate or reading the health checks from disk no longer holds a worker thread other connections need.
- The daemon tests that failed now and then under load pass reliably: they no longer mistake the daemon's own startup events for theirs, and they wait for the log, the connection count and the event stream to settle instead of reading them once.
- `mp show` and `mp export` on a drafts selector name the commands that read a draft (`mp <selector>`, `mp path <selector>`, `mp list`), also on an account that has never synced, where they used to advise `mp sync` (PERSO-316).
- A drafts selector whose draft already went out answers "already sent on <date>" with the sent copy's selector, or its Message-ID when the store holds no copy, instead of "no match"; `mp path`, the preview, edit, send and discard say it, as do the TUI and the desktop app (PERSO-317).
- A draft sent or discarded from another machine or mail client, whose copy left the server's Drafts folder, no longer answers "no match" either: the same commands say so and print the `mp search -A <account> --mailbox sent --subject=<subject>` command that shows whether it went out (PERSO-317).
- A `<meta http-equiv="refresh">` written around a `Content-Security-Policy` meta tag no longer survives the hardening of a mail's HTML rendition (PERSO-353).
- A mail that nests `<meta http-equiv="refresh">` and Content-Security-Policy meta tags thousands deep, or overlaps thousands of unquoted attribute values, with or without a long run of whitespace after them, no longer stalls the HTML rendition: stripping them now costs time in proportion to the mail's size (16 s before, 30 ms now for 864 kB nested; 10 s before, 9 ms now for 640 kB of overlapped values before whitespace). A mail still shedding a tag after eight passes has every remaining `<meta` shown as text and gets the policy and a UTF-8 declaration ahead of everything it holds (PERSO-354).
- Sync: new mail that a sync could not bring in at first, because the server refused to send it or mp could not store it, gets its new-mail notification once a later sync brings it in, where it arrived without one; older mail that failed the same way stays unannounced, and so does a message whose first failure a build before this one recorded (PERSO-335).
- A delete the server refused restores the deleted row when the server reports a flag change before the message's bytes: the fetch of the copy the refusal named read the flag update as the copy, found no Message-ID in it and reported the copy gone from a folder that holds it (PERSO-211).
- `mp config reset-secrets` on a daemon with no configuration, or with one that does not load, no longer opens the encrypted secrets file, after which the daemon refused a first configuration with `secrets_backend = "keyring"` until a restart (PERSO-309).
- TUI: the contacts detail pane sets every value one cell past its longest label, so `Interactions` no longer runs into its value (PERSO-361).
- A command run while the daemon is shutting down starts a fresh daemon and gets its answer. It used to fail with `removing the stale socket ...: No such file or directory` when the old daemon removed its socket in the moment between the new one finding it unresponsive and deleting it.

### Removed
- The daemon no longer sends the unused `new_inbox_mail` list on `sync.completed` or in a sync's answer; new-mail notifications come from `mail.arrived` only, so a TUI of 0.12.0 or older shows none against a newer daemon (PERSO-306).
- Microsoft OAuth2 over IMAP and SMTP (`auth_method = "oauth2"`, XOAUTH2): Microsoft 365 accounts sign in through Microsoft Graph (`auth_method = "graph"`), and on-premises Exchange is a password account like any other IMAP server.
  `mp config init` and `add-account` no longer offer it.
  A config that still names it loads: that account alone stays blocked, and the daemon, `mp sync` and `mp config show` say how to switch, while every other account keeps serving.
- Desktop: the account wizard's "Microsoft 365 (OAuth2, IMAP and SMTP)" preset; Microsoft 365 is "Microsoft 365 (Graph API)", and Settings marks an account that still names the retired mode, with how to switch it and no sign-in button.
- The obsolete `spikes/ipc-bench` benchmark.
- The unused IMAP batch move and delete (`batch_move_on_server`, `batch_delete_on_server`), which acted on whichever copy of a twice-held message the server listed first; nothing called them since the mutation queue drains one op at a time (PERSO-238).
- `mp fetch`: use `mp search --mailbox <name>` with the same filters (`--from`, `--to`, `--cc`, `--subject`, `--body`, `--after`/`--before`, `-n`, `--full`); the daemon's `message.list_server` went with it.

## [0.12.0] - 2026-10-22

### Added
- **TUI themes `mailypoppins` and `mailypoppins-light`, the Mac app's palettes.** `theme = "mailypoppins"` gives the TUI the app's Prussian ground, Cream text, Ocean focus and Pumpkin cursor; `mailypoppins-light` is the Cream variant. `mailypoppins` is the new default; `theme = "catppuccin-mocha"` brings back the old look.
- **A newly added account syncs on its own and turns ready without a daemon restart.** When an account with a server and no local store comes into the daemon (at start or through a configuration change), the daemon runs its first quick sync in the background and then starts the account's runtime; a failed first sync leaves it `blocked` with the error and the `mp sync -A <account>` that retries it. A `mp sync` that creates an account's store also starts its runtime at once, where it used to wait for the next daemon start.
- **Graph accounts no longer print `Could not load SMTP config` on every command.** A Graph account sends through Graph and has no SMTP transport, so the CLI skips that load and its warning.
- **Graph accounts sync on their own (#0134).** The runtime tick has a Graph body, so a Graph account is scheduled like an IMAP one, its inbox watcher's ticks run a sync, and a plain `mp sync` goes through the runtime.
- **Desktop: approve, back to draft, edit recipients and send work on a conversation's draft member (PERSO-146).** `cA`, `cD`, `ce` and `x` reach the draft member of an expanded conversation as they do in Drafts and in the TUI.
- **TUI: an expanded conversation member shows its To and Cc in the headers pane, and a draft member its own From, To and status (PERSO-146).**
- **Tests: golden frames for the `tt` conversation overlay over a collapsed and an expanded conversation (PERSO-148).**
- **Conversation listing in the daemon and mp-client (PERSO-138, steps 1 to 3).** `message.list_conversations` streams a mailbox as one row per conversation in `message.conversations` chunks, `message.thread` gains `prefer_mailbox` and `include_drafts`, the drafts index keeps the message a draft answers or forwards, and `Session`/`QueryHandle` gain `list_conversations` with `Queries::thread_expanded`; no client shows it yet.
- **TUI and desktop: conversation view, on by default (PERSO-138).** Every mailbox but Drafts lists one row per conversation with its participants, message count and a draft marker; Enter, `l` and `h` expand it in place to its members across Inbox, Sent, Archive and Drafts, each labelled with its mailbox; actions on a collapsed row reach its messages in the listed mailbox only, and the list re-reads on any change in the account. `tc` and its palette entry switch an account back to one row per message, as does the desktop's "Conversation view" switch on the account's Settings card; the TUI remembers the choice in `~/.config/mailypoppins/tui.json`, the desktop in its local prefs. Both clients now require `message.list_conversations` at the handshake.
- **`examples/graph_answered_probe.rs` (PERSO-171).** Reads and writes Outlook's reply and forward properties on one message by Message-ID, and measures what the folder enumeration and the delta answer when asked for them.
- **`examples/graph_inline_probe.rs` (PERSO-165).** Measures which Graph attachment listing returns `contentId` without content, runs the inline backfill against a copy of an account's store, and prints what the readers make of one row.
- **`examples/graph_thread_probe.rs` (PERSO-147).** Measures which Graph calls return the threading headers and `conversationId` and what they cost, and runs the Graph re-thread against a copy of an account's store.
- **`examples/draft_probe.rs` (PERSO-139, slice 0).** Appends a probe draft to an account's Drafts folder and dumps what Outlook and Apple Mail made of it, to pick the linking rule for two-way server drafts.
- **`tb` on a draft opens it as it will be sent (PERSO-136).** The new `draft.html` daemon method renders the signature and the quoted reply through the same `send::draft_html_body` as `mp send`. In the TUI `tb` opens it in the browser; on the desktop `tb` does the same and `tt` on a draft switches its preview between the Markdown body and that HTML in the sandboxed reader frame, with the message reader mode unchanged.
- **Desktop: `y` on a draft copies its file path (PERSO-100).**
- **`mp list-messages`, `mp search` and `mp contacts search` take `--json`.** Each prints one JSON object on stdout with warnings left on stderr, so a script can parse the listing: `{account, mailboxes, messages}` for `list-messages`, `{account, query, source, messages}` for `search` (the server or `--local`), `{account, query, contacts}` for `contacts search`. A message carries its selector, mailbox, Message-ID, sender, recipients, subject, the date as a UTC ISO 8601 instant beside the `Date:` header, its flags and whether it has attachments; `search --full` adds the body, and a server hit without `--full` the preview its text layout prints.
- **`mp search` names the terms the local store answered on stdout (PERSO-122).** On plain IMAP `has:attachment` is answered from the local store; the result header now says `local store only: has:attachment` and `--json` carries `"coverage": "server"|"local"` with `"local_terms"`, so a piped search no longer reads an un-synced gap as "no such mail". The stderr warning stays.
- **The TUI search overlay and the desktop search bar name the terms the local store answered (PERSO-131).** `message.search_server` settles with `coverage` and `local_terms`; both clients append "local store only: has:attachment" to the count when plain IMAP answered that term from the local store, as `mp search` does.
- **Cancelling a running `sync.quick` or `sync.full` stops it (PERSO-127).** The pass stops at the next body chunk and the next mailbox boundary; the mailboxes already ingested stay, the rest waits for the next pass, and no `sync.completed` is published.
- **A cancelled sync announces the mailboxes it did pull in (PERSO-133).** The counts of every mailbox the pass ingested reach the other clients at once, still without a completed sync.
- **`filename:` ignores case beyond ASCII (PERSO-134).** `filename:übersicht` finds `Übersicht.pdf`; accents still count and ß is not SS.
- **Desktop: `ff` opens a Server Search form with the TUI's fields (PERSO-115).** The form has scope, From, To, Subject, Keywords, After, Before, attachment and Advanced; the store answers first, then the server.
- **Desktop: an available update shows as a card at the bottom right with Install and Later (PERSO-97).**
- **Desktop: `e` on a received message opens it read-only in `$EDITOR` as Markdown, as in the TUI (PERSO-92).** Enter focuses the reader.

### Fixed
- **Every account syncs once right after a daemon start or restart (PERSO-178).** The scheduler's first sync came a whole interval (fifteen minutes by default) after the daemon started, and neither watcher syncs on its first look, so with no client asking a Microsoft 365 account stayed stale that long; on 2026-10-22 the evoqs account restarted at 12:54 first synced at 13:09. The first scheduled sync now runs ten seconds after an account comes up, unless a client's own startup sync finished first. The startup log line now reads `[scheduler] scheduling <account>: a first sync in 10s, then one after 900s without a sync`, where `ticking <account> after 900s` read like a sync that never happened, and `ticking` is logged only for a sync that runs, with its reason.
- **A reply or forward sent from a Microsoft 365 account shows as answered in Outlook, and one made in Outlook shows in mailypoppins (PERSO-171).** After a Graph send, the daemon records the reply, reply to all or forward on the source message in Exchange through the MAPI properties Outlook reads (`PidTagLastVerbExecuted`, its time and the icon index), retried in the background like a move or a mark read; it was marked in the local store only. Graph sync reads the same property back: a message downloaded after a reply in Outlook lands answered, and a message already stored turns answered or forwarded on the next full folder listing, which a quick sync that walks the delta does not run. The listing costs about 6 bytes more a message. A history bit is only ever added, never cleared, because Exchange keeps the last verb alone.
- **Inline images show on Microsoft 365 mail, and signature logos are no longer attachments (PERSO-165, #0145).** Ingest records each attachment's Content-ID and whether the HTML body shows it as an inline image, for IMAP and Graph alike. The desktop reader and the browser view now inline a Graph message's `cid:` images from the stored attachments, where they rendered broken. `mp show` lists inline images under their own `Inline images:` heading after the real attachments, and the TUI picker and the desktop app list them after the real ones with an `inline` tag; they stay reachable, so `mp save` writes them, `mp open` opens them when the message has nothing else (a phone photo), and hooks get them with `inline: true`. Forwards leave them out, and a message whose only parts are inline images shows no paperclip, while a Microsoft 365 message with an attached Outlook item or cloud link keeps its paperclip beside a stored logo. A `cid:` link to a document stays an attachment. Messages already stored are marked over the next syncs: IMAP rows from their raw message, Graph rows from an attachment list of names and content ids (about 1.3 KB a message), and Graph messages with only inline images stored before the Graph attachment fix fetch their images through the attachment repair. On the EVOQS store that marked 534 messages and fetched the images of 441.
- **A received reply on a Microsoft 365 account joins its conversation (PERSO-147).** Graph downloads, including a server search hit fetched into the store, now carry `In-Reply-To`, `References` and the message's `conversationId`, so a Graph row threads by its headers like an IMAP row, and a message whose headers name nothing stored joins the rows of its Exchange conversation, which also threads a parent that arrives after its reply. The first sync after the update re-threads the messages already stored, once per mailbox, from a folder listing of about 500 bytes a message, without downloading a body again; on the EVOQS store it turned 3,087 conversations of mostly one message into 2,224, 345 of them with several.
- **A reply or forward of an HTML message names the original sender's address in its HTML part (PERSO-169).** The quoted header (`On <date>, Name <addr> wrote:`, and the forward's From, Date, Subject and To) is HTML-escaped, where the address went in raw and every mail client dropped it as an unknown tag, so the attribution read `Name wrote:`; a subject with `<`, `>` or `&` is no longer mangled either. Without an HTML original, where the send renders the Markdown header itself, tag-shaped text in the subject, recipients or sender name (`Q&A <draft>`) now shows instead of vanishing, and the forward header shows one field per line instead of one long line. Every account type was affected; the plain-text part was always right.
- **Server search on a Microsoft 365 account returns what it was asked for (PERSO-173).** Every match term goes to Graph as one KQL `$search` with no `$orderby` or `$filter` beside it, which Graph refuses; a bare `from:amazon` failed with `InefficientFilter`, and a subject or free-text search silently listed the folder's newest messages. `from:`, `to:` and `cc:` match a name or address part as IMAP does, `in:sent` searches Sent Items, `message-id:` finds its message, and a search Graph refuses is an error naming the request.
- **A newly added Graph account fills its mailbox within minutes (PERSO-172).** While a quick sync leaves older mail behind its 100-message window, the daemon runs the next quick sync five seconds later instead of after the sync interval, until the folder is complete; on 2026-10-21 the evoqs inbox held 350 of 2,113 messages hours after setup. Only mail newer than everything the account already held is announced as new, so the drain and a first sync fire no notifications for old mail, and a window of messages the store keeps refusing triggers no re-download loop. A full sync with a limit is now unbounded on Graph as on IMAP.
- **IMAP accounts sync again right after a daemon restart (PERSO-170).** The daemon opens the secrets backend at startup once its configuration loads, where the IMAP watchers and scheduled syncs failed with `secrets backend not initialized` until some client call opened it; on 2026-10-21 no IMAP account synced for five hours. A failed scheduled or watcher sync now logs a warning naming the account and the error, and the daemon sees passwords that `mp config init` or `mp config add-account` stored after it started.
- **A reply sent from a Microsoft 365 account threads for every recipient (PERSO-144).** Graph sends go as MIME through `sendMail`, so the message carries `In-Reply-To`, `References` and mailypoppins' own `Message-ID`. A message over 3.5 MB of base64 falls back to the old JSON send, unthreaded, with a warning.
- **Graph attachments download.** The attachment list asked for `contentBytes` through `$select`, which Graph refuses on the base attachment type with HTTP 400; it now lists without `$select`, downloads file attachments and skips item and reference attachments.
- **Graph: Sent Items, Junk Email and localized or custom folders sync.** A configured folder resolves to a well-known name (`sentitems`, `junkemail`), then to a folder id, then by display name; the display name used to go into the URL and failed with `ErrorInvalidIdMalformed`.
- **Graph messages stored without their attachments get them on later passes.** A pass repairs up to ten such messages per mailbox, settles a message whose attachments are all item attachments, and retries a failed fetch with backoff. A message whose HTML references `cid:` images has its attachment list fetched too, since Graph reports `hasAttachments` false for inline-only mail.
- **Graph: a dead connection no longer stalls sync, and a Message-ID with `+`, `&`, `#` or `'` finds its message.** Every request has connect and idle-read timeouts, and a quick daemon Graph tick stops after twenty body-fetch deadlines; a full tick runs to completion. The by-id lookup escapes the Message-ID for move, delete, mark read and the attachment repair.
- **`mp sync --dry-run` on a new account no longer creates an empty store that blocks its first sync.** The dry run reads an in-memory store, where it created the file the daemon then took for an account already synced.
- **An account edited during its first sync starts its runtime when that sync ends.** The configuration swap records the pending start, where the runtime stayed blocked on the first sync's lock.
- **Desktop: `x` sends the draft whose summary the reader shows after its editor closed.** A reply or a new draft written in the embedded editor stays in the reader until a navigation, and `x` there said "Send needs a draft" about the message under the cursor; it now asks to approve and send that draft, as Drafts does.
- **Desktop: the Open attachment picker highlights its cursor row, and long file names no longer push the rows past the dialog.** The row `j`/`k` reaches is painted like the palette's selected item, where only the browser's focus ring showed, and on the last row alone; a long name ends in an ellipsis with its size still in view, in the Save dialog's list too.
- **TUI and desktop: the move picker on an expanded conversation member leaves out the mailbox that member lives in (PERSO-146).**
- **TUI: the sidebar count stays right after a conversation list loads (PERSO-146).** It counts the listed mailbox's messages, the members of its conversation rows.
- **`mp show`, `mp save` and `mp open` fetch a message the store lacks from the server when the selector names its mailbox (PERSO-155).** The sent-mail selectors `mp search` prints for messages no sync stored resolve now, where they failed with "no match"; when the store holds the message in another mailbox, the command reads that copy and says so on stderr.
- **Tests: every daemon suite waits for a `daemon.status` answer through one shared `tests/support/readiness.rs` instead of a bare connect (PERSO-142).** This ends the `daemon_shutdown` runtime-file flake and a race in `daemon_lifecycle` where a SIGTERM arrived before the daemon installed its signal handler.
- **A forward lists only the original's real attachments, not its signature logos.** `mp forward`, the TUI's `w`, the desktop app and `draft.forward` dropped nothing before, so an Outlook mail forwarded with `image001.png` and `image002.png` beside its PDF. An image part the HTML body references by `cid:` is now left out, matched by content against the stored attachment so a real file sharing a logo's name stays; an image the HTML does not reference stays too, and a row with no raw message (Graph) or no HTML keeps every attachment as before.
- **Desktop: `e` on a conversation's draft member opens the draft in the editor.** It did nothing in a grouped mailbox, and the draft only opened from Drafts; the TUI already edited it.
- **TUI and desktop: an expanded conversation lists its members newest first, and `y` works on a member (PERSO-138).** The members read top-down like the mailbox around them. `y` on a message member copies its `mp://` selector, and on a draft member the TUI copies its selector and the desktop its file path, as in Drafts; before, the TUI said the member had no selector and the desktop copied nothing. `message.thread` rows now carry `selector`, and a draft member its `path`.
- **The conversation listing reads a mailbox of one-message conversations in one walk (PERSO-138).** A new additive `messages_thread_mailbox` index answers whether a row's conversation has other members with an index-only probe, so only shared conversations pay a member read: 1.68x the flat stream on 50 000 rows, was 2.4x.
- **A sent reply carries `In-Reply-To` and `References` (PERSO-137).** The parent's References plus the parent, so recipients' clients thread it and mp files the Sent copy in the parent's conversation instead of a new one.
- **The desktop log's startup line names the bundle version, and the unreachable TUI `Action::NewDraft` is gone (PERSO-135).**
- **Reply and reply-all to a message you sent address its original recipients (PERSO-99).** They now go to its original To (and Cc for reply-all) instead of your own address.
- **`mp daemon start` and `mp daemon restart` go through the installed systemd unit or launchd agent when it serves this data directory and runs this `mp` (PERSO-109).** A restart no longer leaves `mailypoppins.service` dead beside a detached daemon.
- **TUI: copying over ssh on a host with no clipboard works (PERSO-113).** `y`, and `c` in Contacts, send the text to the terminal via OSC 52 and show it in the status line instead of failing with "Failed to access clipboard".
- **Desktop: opening a mailbox selects its top message, as the TUI does (PERSO-94).**
- **Desktop: the draft preview shows the whole body (PERSO-101).** `draft.preview` takes `full: true`.
- **Desktop: a `to:`, `cc:`, `filename:` or `message-id:` query typed in the search field searches the server (PERSO-115).** It no longer fails with a truncated refusal, and a failed search's error wraps instead of being cut off.
- **Desktop: `e` on a received message opens its read-only Markdown copy in the window's embedded editor when your editor is a terminal editor, as a draft does (PERSO-92).** It opened in a new terminal window before; the pane closes when the editor exits, and a GUI editor still gets the file outside the app.
- **Desktop: a search typed in the list header after leaving another one runs, where it kept spinning (PERSO-115).** A query that does not parse, such as `from: borrmann` with a space after the colon, ends the search with the parser's own message and its caret, the words the TUI's search form shows; the TUI and the desktop now build the query through one shared function in `mp-core`.
- **Desktop and TUI: quitting the editor with `:wq` puts the focus back on the list (PERSO-124).** This holds for a draft and for a received message opened read-only; an editor that exits with an error keeps the pane and the focus.
- **`mp search --local`, and the TUI's and desktop's local search, answer `filename:` and `--filename` (PERSO-130).** A case-insensitive substring match on the stored attachment names, which the store already kept; the query was refused before although the help listed it.
- **Two daemon integration tests no longer flake under load.** The config-reload test waits for the startup reports its snapshot still owes, and the fake-ready hook starts no account runtimes.
- **`operation.cancel` stops `contact.rebuild`, `calendar.rsvp` and `send.invite` before their commit point.** A rebuild cancelled before its cache write leaves the cache untouched, and an RSVP or invitation cancelled before its SMTP submission is not sent and leaves no outbox row; before, the cancel only stopped the client waiting.
- **Desktop: `version_info.app_version` reports the bundle version instead of the desktop crate's 0.1.0.**
- **Desktop: the app announces its bundle version to the daemon in `initialize` instead of the desktop crate's 0.1.0 (PERSO-128).** A bundled app sends `mp`'s version and `tauri dev` still sends 0.1.0; the daemon does not check the client's version, so no handshake changes.
- **TUI: quitting the editor that `r`, `cf` or `cn` opened puts the focus back on the list, as `e` does (PERSO-129).** An editor that exits with an error keeps the focus.
- **Log records from concurrent `mp` processes no longer interleave mid-line.** Each record reaches the dated log file in one append.

### Changed
- **Graph accounts need no app registration (PERSO-164).** `mp config init`, `mp config add-account` (option 4) and the desktop wizard's Graph preset use the built-in mailypoppins app when the client ID is left empty, and the tenant defaults to `common`, which takes work, school and personal Microsoft accounts.
- **`new`, `edit`, `reply`, `forward`, `mark-approved`, `mark-draft`, `archive` and `save` print only the selector or path when stdout is not a terminal (#0144, PERSO-145).** `sel=$(mp new x)` now captures a selector a later command can take.
- **Desktop: the palette hides Reader: HTML and Reader: text while a draft is shown (PERSO-143).** A draft's preview ignores the saved reader mode, so the two commands did nothing there.
- **Desktop: the focused pane's frame is square where it meets the neighbouring pane (PERSO-95).**
- **TUI: on a list row `Enter` moves focus into the body pane and marks the message read, as in the desktop client (PERSO-92).** In a terminal under 80 columns it also zooms the body pane. `e` opens the message in `$EDITOR`: a draft for editing, received mail as its read-only Markdown copy.
- **Reply and forward drafts mark the boundary above the quoted original with `<!-- mp:quote -->` instead of `{{SIGNATURE}}` (PERSO-114).** Drafts that still carry `{{SIGNATURE}}` keep working, and the TUI preview labels the boundary as the quoted message.
- **Desktop: the window opens without a title bar or traffic lights on macOS, with its rounded corners (PERSO-97).** Drag it by the sidebar header or the margin around the content, resize it from its edges; the Window menu's Close Window (Cmd+W), Minimize (Cmd+M), Zoom and Enter Full Screen (Ctrl+Cmd+F) work as on any Mac window.
- **Desktop: every notice disappears by itself (PERSO-82).** Information and warnings, including the blocked-link notice and the notice line, leave after 8 seconds; failures, including a failed update, leave after 20 seconds and keep their Dismiss button. A notice under the pointer stays, and the activity log keeps every line.

### Performance
- **Opening a large mailbox decodes the streamed rows straight into typed rows, about three times faster on the client (PERSO-106).** A broken stream shows in the desktop as a protocol error rather than an internal one.

## [0.11.0] - 2026-10-08

### Added
- **The desktop app can update itself from GitHub Releases (#0139).**
  - At launch, at most once a day, the app checks for a newer version; the App menu's "Check for Updates…", the palette's "Check for updates" and the Settings line's "Check now" check at once and say the answer on the notice line.
  - A newer version shows as "Update to X.Y.Z" at the sidebar's foot and in the palette; choosing it shows the download's progress on a card in the activity area, which then offers "Restart now" or "Later", asks about drafts still open in the embedded editor before a restart, and on a failure says why with a link to the release page.
  - An update downloads, has its signature checked against the key the app ships with, and replaces `mailypoppins.app` in place while the app and its daemon keep running; a restart then stops the daemon and opens the new version, which starts a daemon of its own version.
  - A release now carries the signed updater archive (`mailypoppins-desktop-aarch64-apple-darwin.app.tar.gz` and its `.sig`) and `latest.json`, and becomes the latest release only once that manifest is uploaded; a tag whose version differs from `Cargo.toml` publishes no manifest.
  - The app bundle is signed ad hoc until the Apple signing of #0012.
- `scripts/install-local.sh` pulls and installs `mp` and the desktop app from source on a Mac in one run: `cargo install`, `pnpm bundle` with that `mp` as the sidecar, the running app quit and the new one swapped into `/Applications`, one daemon restart (through launchd when the login agent is loaded), the app relaunched; `--no-pull`, `--no-gui`, `--allow-dirty`, `--dry-run`.
- **`mp send --invite` sends all-day events and updates of an invitation already sent (#0140).**
  - A bare date as `--start` (`--start 2026-12-24`) sends an all-day event, which calendars show in the all-day row; without `--end` it is that one day.
  - `--end` names the last day, inclusive: `--start 2026-12-24 --end 2027-01-08` covers 24 December through 8 January, and `--duration 3d` covers three days.
  - The preview shows the dates of an all-day event instead of a UTC instant.
  - `--uid <UID> --sequence <N>` re-sends an invitation as an update: give the UID of the one already sent and a higher sequence (the first send is 0), and calendar clients replace the event instead of adding a second one. `send.invite` takes the optional `sequence`.
- **The desktop client shows which pane has the focus, and `gr` focuses the reader.** The sidebar, the list or the reader, whichever the keys act on, has a thin line in the focus colour just inside its edge, in the dark and the light theme. `gr` and the palette's "Focus reader" move the focus to the reader, beside `gm` for the sidebar; from Contacts, Calendar or Settings the palette's row brings Mail back first. Tab and Shift+Tab still cycle the panes as in the TUI.
- **The desktop client's Save and Attach file dialogs open the system's folder and file picker (#0131).** Browse beside the Directory and File fields opens the macOS picker; what you pick fills the field, with your home directory written `~`, and typing a path still works.
- **A contact rebuild, an RSVP or an invitation being sent can be cancelled from the desktop client (#0131).** While one runs, a card in the activity area shows it with Cancel; the daemon may still finish the rebuild or send the reply, and the notice says so.
- **The daemon serves what the desktop client used to work out for itself (#0131).**
  - The desktop's Forward wizard picks a signature, as the New draft wizard does, and passes it to `draft.forward`, which always took one.
  - The desktop's New draft wizard has the TUI's inline Body: a body typed there is written above the signature and the draft is done without the editor. `draft.create` takes `body` and `headers`, so the daemon writes the whole file.
  - A `draft.list` row carries the draft's `bcc:`, and the desktop's `ce` fills its dialog from the listed row.
  - `draft.create`, `draft.reply`, `draft.forward` and `draft.create_from_message` answer the subject the draft was written with.
  - `mp_client`'s session keeps a refusal's `data` (`mp_client::session::refusal`), so the desktop shows a broken draft's diagnostics as the daemon sent them.
  - A sent draft's outcome names its `Message-ID`, which `send.draft` and `send.approved` answered empty.
  - The daemon lists the signatures and an account's default (`signature.list`), which the desktop's wizards read instead of the directory.
  - The daemon lists, attaches and removes a draft's attachments (`draft.attachments`, `draft.attach`, `draft.detach`), with the checks the TUI's `ta` makes; the desktop's Attach file dialog and the preview's Remove go through it.
  - The desktop's Fetch of a server-only hit waits on the daemon's end-of-operation event instead of asking every 100 ms.
- **The desktop client checks that the daemon runs its own version of mailypoppins (#0132).**
  - A daemon left running by another install of `mp`, or by a `cargo install` not followed by `mp daemon restart`, now shows the restart screen naming both versions and the `mp` the app would start, instead of serving the window from an older engine; Restart replaces it with the matching one.
  - The same screen replaces the reconnecting banner when the daemon comes back as another version while the window is open.
- **A tagged release builds the desktop app for the Mac, with its own `mp` inside (#0132).**
  - Each release now carries `mailypoppins-desktop-aarch64-apple-darwin.dmg` for Apple silicon, with the `.app` as a `.tar.gz` beside it; drag `mailypoppins.app` to Applications and it starts its daemon with the `mp` it ships, so nothing else has to be installed.
  - The app is not signed yet (#0012): allow it once under System Settings > Privacy & Security ("Open Anyway" after the first blocked launch), or run `xattr -dr com.apple.quarantine /Applications/mailypoppins.app`.
  - `ln -s /Applications/mailypoppins.app/Contents/MacOS/mp /usr/local/bin/mp` puts the app's `mp` on your `PATH`, so the CLI, the TUI and the app run one version.
  - From a checkout, `cd clients/desktop && pnpm bundle` builds the same app and DMG.
- **The desktop client repeats a held key, keeps its colours in the editor, shows what a prefix key continues with, and completes recipients (#0137).**
  - A held `j` or `k` repeats in the list and in the embedded editor alike; a value you set yourself with `defaults write` still wins.
  - Neovim and Vim in the embedded editor take the app's own colours in the dark and the light theme, and follow a theme change at the next editor started; Settings' "Editor colours" keeps your own colorscheme instead, and every editor gets `MP_DESKTOP_THEME` for a config of your own.
  - After a prefix key such as `c` or `g`, a small popup at the bottom lists the keys that can follow, titled by the family as in the TUI, and goes away on the next key or after 1.2 s.
  - To, Cc and Bcc in the compose dialogs complete your contacts as you type, as the TUI's wizard does.
  - The highlighted row in the palette, the key help and the completion list is visible in the dark theme, and the app menu has Settings… on Cmd+,.
  - A terminal editor in `MP_DESKTOP_EDITOR` or the editor setting, such as `nvim`, opens `config.toml`, the daemon's log, a signature and an `invite.ics` in a terminal window, where before it started with no terminal at all.
- **The desktop client runs your terminal editor inside the window (#0130).** A draft you create, reply to, forward or edit opens in Neovim, Vim or Helix in the reader pane, with your own configuration and plugins, while the message list stays usable beside it; the editor comes from `MP_DESKTOP_EDITOR`, the editor setting, `$VISUAL` or `$EDITOR`, else the first of `nvim`, `vim` and `hx` found, also in the Homebrew directories, so a launch from the Finder finds them. Every save updates the list at once. Quitting with `:wq` shows the draft's preview, `:q!` drops only the unsaved changes and never the file, and an editor that crashes leaves the draft as last saved with a Reopen button. Selecting another message while the editor runs asks whether to keep editing in the background, close the editor or stay, and closing the window asks whether to close the editor or stay. A GUI editor such as VS Code or Zed still opens the draft in its own window.
- **The desktop client has a light theme, a plain-text reader, a filter in the key help, and runs a terminal editor in a terminal (#0136).**
  - Settings' Theme buttons and the palette's "Theme: dark", "Theme: light" and "Theme: system" switch the window between the dark palette, a light one on cream, and whichever the system uses; dark stays the default.
  - `tt`, the reader toolbar's HTML and Text, Settings' Reader field and the palette show a message's stored plain text instead of its HTML, in a monospaced block with quoted lines muted, and the choice is remembered; in the TUI `tt` opens the thread, which the desktop does not have yet.
  - The `?` key help has a filter field that narrows the keys as you type, by key, description or section, and keeps the sections in their usual order.
  - A terminal editor in `$VISUAL` or `$EDITOR`, such as nvim, vim or hx, now opens your drafts in the first terminal found among Ghostty, kitty, Alacritty, WezTerm and Terminal.app, where before it was skipped.
  - With `MP_DESKTOP_FIXTURE=1` an editor handoff says the editor was not launched and names the command it would have run.
  - mailypoppins has a logo: an umbrella rising from an envelope, its hook below, a cream monoline on an ink tile with an orange ferrule. It is the desktop's app icon, the website's logo and favicon, and lives in `assets/logo/` with a wordmark.
- **The desktop client has the TUI's Calendar and Contacts views, manages signatures, and sets up accounts (#0131).** The keys are the TUI's, each is also in the palette, and `MP_DESKTOP_FIXTURE=1` has a simulation for every outcome below.
  - `Space c`, `Space a` and `Space m` switch between Contacts, Calendar and Mail, as do the sidebar and the palette; Settings is a fourth view, from the sidebar or the palette.
  - The Calendar view lists the agenda of the selected account, upcoming only until `t` shows the past; `r` reads it again, Enter or `e` opens an event's `invite.ics` in your editor, and an updated or cancelled invitation shows without a refresh.
  - An invitation in the reader shows its event with Accept, Tentative and Decline, and `tv`, or `V` in the Calendar view, opens the same choice; the buttons say why when an invitation cannot be answered, such as one on a Microsoft Graph account.
  - New invitation, in the Calendar view or the palette, sends a calendar invitation from a small form.
  - The Contacts view lists your ranked contacts with a fuzzy search on `/`; Enter or `n` writes to a contact, `v` sends it as a vCard, `c` copies its address and `r` rebuilds the index.
  - `cs` opens the signatures, to create, rename, edit in your editor, delete and pick the account's default.
  - `sl` shows everything the window reported since it started, with a filter; `!` hides the notices, never a send that is still held; `sc` and `sf` open `config.toml` and the daemon's log in your editor.
  - The reader's Copy menu copies the sender's address, the `mp://` link or the subject.
  - Settings shows the configuration the daemon runs, reloads `config.toml`, stores an SMTP or IMAP password, and signs a Microsoft 365 account in with a device code; a `config.toml` the daemon refused shows as a banner with the line.
  - Add account walks through the CLI's four providers, and a daemon with no `config.toml` yet opens on a setup screen that writes the first one.
- **The desktop client writes, sends and follows mail through the outbox (#0131).** The keys are the TUI's, each is also in the palette, and `MP_DESKTOP_FIXTURE=1` has a simulation for every outcome below.
  - `cn` opens a small wizard for the recipients, the subject and the signature, then opens the new draft in your editor.
  - `r` or `cr` replies, `ca` replies to all and `cf` forwards, from the list, the reader's toolbar or a search hit that exists only on the server.
  - Drafts open in your own editor, taken from `MP_DESKTOP_EDITOR`, a setting, `$VISUAL` or `$EDITOR`, or the first of VS Code, Zed, Sublime Text and Cursor found, else the default text editor; each save shows in the Drafts list at once, and `e` and `ce` edit a draft or its recipients.
  - `cA` and `cD` approve a draft or put it back, and the Drafts list shows each draft's status and flags a file that does not parse.
  - `x` asks before it approves and sends the draft under the cursor and `cX` before it sends every approved draft, both with the daemon's undo hold; the card then says Sent, Send cancelled, Failed or Partly delivered, and a partial delivery never reads as a plain failure.
  - `go` or the sidebar's outbox line opens the outbox, which lists what is queued, failed, owes its Sent copy or went to only some recipients; `R` retries and `d` discards a row, each after a warning about what it may do.
  - `to` opens an attachment, `ts` saves attachments into a directory you type, `tb` opens the message in the browser, and `ta` attaches a file to a draft, whose preview lists its files with Open and Remove.
  - `F` or the Fetch button downloads a server-only search hit into the local store and opens it.
  - The bottom left shows how many changes are still waiting for the server: outbox rows, sends in flight and your latest actions.
- **The desktop client archives, deletes, moves, flags and marks mail read, and shows a held send counting down (#0131).** The keys are the TUI's: `a`, `d`, `u`, `*` and `M` act on the message under the cursor, or on every row marked with `v`, `Ctrl+a`, Shift+click or Cmd+click, and each action is also in the palette, on the row's toggles and in a toolbar above the open message. Archive and delete ask first, as in the TUI, and delete on a draft discards it. A change shows at once and reaches the server 1.5 s after your last one; a change the server refuses comes back, with a notice at the bottom right that says how many. The daemon has no undo for an archive, a delete or a move, so neither has the window. Opening an unread message with Enter, a double-click or Tab into the reader marks it read, and moving through the list marks nothing. A send any client is holding shows its countdown with a Cancel button, and `u` cancels it as in the TUI; `ss` and `sS` sync the selected account, and `X` dismisses the newest notice. `MP_DESKTOP_FIXTURE=1` now starts with a held send to try this on.
- **A desktop client for the Mac reads your mail from the same daemon as the CLI and the TUI (#0129).** It is read-only for now: your accounts and their mailboxes with counts and sync health, the message list, the reader, and local and server search, in a dark window whose sidebar folds to an icon rail and then to one pane at a time as the window narrows. The keys are the TUI's, read from the same keymap `mp dump-keys` prints, `:` opens a command palette that lists every action (the ones a later milestone brings are shown disabled, with the milestone), and the macOS menus run the same actions. A message renders as its own document in a frame that runs no script and loads nothing remote, under the daemon's Content-Security-Policy sent as a header; every navigation out of it is refused and shown under the message, and only the "Open in browser" button beside it opens a browser. The app never opens your store itself: it starts the daemon with `mp daemon start` when none is running, shows a screen rather than working around one it cannot reach, and asks before restarting a daemon of the wrong version. To try it from a checkout, with `mp` on `PATH` or named by `MP_DESKTOP_MP_BIN`, run `cd clients/desktop && pnpm install && pnpm tauri dev`; `MP_DESKTOP_FIXTURE=1` runs it on bundled sample mail with no daemon at all. It is macOS only and not yet packaged or signed, and `clients/desktop/README.md` has the rest. Nothing else you run changes.
- **The desktop client's risk spike has numbers behind it (#0128).** Nothing you run changes: a throwaway Tauri app on the Mac painted the message list in 364 ms, opened a 320 KB HTML message in 13 ms and stayed at 161 to 181 MB, all inside the plan's targets, and the reader will load each message from its own `mpmsg://` address under the message's own Content-Security-Policy; the record is `docs/baselines/gui-spike-m0.md`.
- **The daemon can run a command when a matching message arrives (#0135).** Add `[[accounts.hooks]]` entries to an account: a `name`, the `mailbox` to watch (default the inbox), a `match` table and an `exec` command. After every sync that brought mail in, each new message that passes every criterion of `match` runs the command once, with the message as JSON on stdin and a private directory holding the raw `.eml`, the Markdown rendition and the attachments. The criteria are the sender, the recipient (plus address included), a subject pattern and any header. The sender check never trusts `From:` alone: `authenticated_from` passes only when the receiving server's own topmost `Authentication-Results` (the one `authserv_id` names, `mx.google.com` for Gmail) records a DKIM pass for exactly the `From:` domain, so a forged header, a header added by another hop and a missing one all fail; an SPF pass counts only with `accept_spf = true`, because an SPF record that includes a shared platform such as Microsoft 365 passes SPF for every customer of it. A hook fires once per message and never for mail that was already there when it was added; its cursor lives beside the store in `hooks-state.json`, so a store rebuild does not replay it. The command is killed after `timeout_secs` (default 60), and its exit status and stderr go to the daemon log. `mp hooks list` shows each hook with its cursor and last run, `mp hooks test <hook> <selector>` shows every criterion's verdict for a stored message without running anything, and `mp hooks replay <hook> <selector>` runs it again, behind the same checks. See `docs/daemon-operations.md` for the configuration and the JSON.
- **The daemon syncs each account on its own every fifteen minutes (#0134).** It already synced when new mail reached the inbox, and only then, so a message moved or read in another client, a change in any other folder, a queued change waiting to be retried, or a connection the server had quietly dropped stayed stale until you synced by hand. Now an account that has gone `sync_interval_secs` without a sync gets a quick one, and any sync resets the wait, so an account you sync often is not synced twice. Set `[accounts.imap] sync_interval_secs` to change the interval (default `900`, minimum `60`) or to `0` to turn it off; a config reload applies it. Microsoft Graph accounts are not synced on a schedule yet.
- **The daemon hands out a message's HTML as a string, for the desktop client.** `message.html` answers the same page `message.materialise_html` writes to a file, byte for byte (UTF-8 charset, the Content-Security-Policy tag that blocks scripts and remote content, embedded images inlined), without a file to open or a handle to release; `mp_client::queries::message_html` is the typed read. A page over 8 MiB is refused with a pointer to `message.materialise_html`, which serves it as a file. Nothing you run changes.

### Fixed
- **A `<meta http-equiv="refresh">` tag with a stray quote in it is stripped from the browser rendition too.** The tag was found with a pattern that read every quote as the start of a quoted value, so a quote inside an unquoted value (`content=0;url=https://x/?a"b http-equiv=refresh`) made it miss the tag, while a browser reads that quote as an ordinary character and follows the refresh, which the Content-Security-Policy tag cannot stop. The tag is now read the way a browser's HTML parser reads it, and every `<meta` in the page is checked, including those inside comments, `<noscript>` and `<template>`. This covers both the file `message.materialise_html` writes and the string `message.html` answers.
- **An archive, delete, move or flag change made in the TUI reaches the server on its own now (#0133).** The daemon queued the change and waited for a sync that nothing scheduled, so it stayed local until you synced by hand or new mail happened to arrive. It now sends the queued changes 1.5 s after your last one, as one batch for a whole selection, without running a sync; a change the server refuses is rolled back, the rows come back, and the status line says how many. Changes left queued by a daemon restart go out within seconds of the daemon coming back, and a batch that collides with a send finishing on the same account is retried instead of waiting for the next sync.
- **A mailbox of more than about 34 000 messages opens in the TUI and the desktop client (#0138).** The whole mailbox travelled as one answer, which past that size is over the daemon's 16 MiB response limit, so the mailbox opened empty. Both clients now ask for it with `message.list_stream`, which sends the rows in chunks of about 1 MiB that the client collects into the same list as before, and the daemon's side of a 50 000-message mailbox takes 111 ms where the single answer took 534 ms on the same machine. The TUI and the desktop client require the new method when they connect, so after upgrading run `mp daemon restart` once: a daemon of an older version is refused with the restart message instead of opening large mailboxes empty. `message.list` is unchanged, and `mp list-messages` and `mp dump-mailbox` still use it.
- **The desktop's reader scrolls the message from the keyboard in HTML mode, and the app's keys work after a click in the message (PERSO-81).** `j`/`k`, the arrows, `Ctrl+d`/`Ctrl+u`, `PageDown`/`PageUp`, `G`, `gg`, `Home` and `End` moved only the header block above the message, and once you had clicked into the message no app key reached the app until you clicked outside it again. The reader frame now runs one script of the app's own, admitted by a nonce in the Content-Security-Policy that is drawn afresh each time a message loads, which scrolls the message and hands the keys pressed inside it to the app; the message's own scripts and handlers still run nothing, and the frame still cannot reach the app. `gg` in the reader goes to the top of the message instead of the first row of the list.
- **The desktop's message list no longer misses new mail after you leave a mailbox and come back while it is still loading (PERSO-80).** The list kept the answer it had asked for before you left and dropped every later read, so mail a sync brought in stayed hidden until the next sync.

### Changed
- **Releases no longer ship Intel macOS builds.** The `x86_64-apple-darwin` archive of `mp` is gone from the Releases page and the Homebrew formula, and the desktop app is built for Apple silicon only. On an Intel Mac, build from a checkout with `cargo install --path .`.
- **The desktop client's failure notices and blocked-link warning leave by themselves after twenty seconds.** A failed batch, sync or send, a partial delivery on a held send's card, and the reader's "Link blocked" notice used to stay until you dismissed them. They now leave after 20 s, and a notice under the mouse pointer waits until the pointer moves off it. Dismiss still closes one at once, the activity log (`sl`) keeps every notice, and a failed send stays in the outbox.
- **A daemon connection whose call timed out is closed, for a client that stays open.** The late answer used to stay owed on the connection, so the next call on it failed with a protocol error naming the wrong request id. Now the timeout closes the connection, tells the daemon so at once, and every later call on it answers "closed", which is the signal to open a new one; a call dropped by the caller's own timeout does the same. Every `mp` command already exits after a timeout, so nothing you run changes.
- **The terminal client lives under `clients/tui`, and the part of it any client needs is in `mp-client` now.** Nothing you run changes: the daemon session thread, its event stream and the `Queries` door moved from the TUI crate into `mp-client` (`mp_client::session`, `mp_client::events`, `mp_client::queries`) so the desktop client can share them, and the TUI re-exports them under their old paths.
- **`mp-client` carries everything a client needs that is not drawing, so the desktop client starts from the same reads the TUI makes.** Nothing you run changes. The typed reads (the mailbox listing, the sidebar counts, the preview body, the conversation, the agenda, the invitation card and its `.ics`, the search hits) and the row deltas that keep an open list current moved from the TUI into `mp_client::queries`, answering the protocol's own row types; the TUI keeps only the step from those rows to what it draws, and `mp list-messages` decodes its rows with the same function. The TUI's event watermark is `mp_client::StateTracker` now, and the tracker stopped treating a skipped revision number as lost data: the daemon merges queued events and the older number never travels, so a client that re-bootstrapped on every merge was doing a full state reload for nothing. A call can be given its own time limit (`call_within`), and the connect, subscribe, start and wait sequence every `mp` command that runs an operation opens with is `mp_client::operation`, which the CLI now calls.
- **The log directory stays under 200 MB.** Nothing ever deleted a log file, a long-running daemon kept writing into the file of the day it started, and every rendered message wrote its whole HTML parse as debug lines, so `<data_dir>/logs/` reached several gigabytes. A process now moves to a new file each UTC day and after 20 MB, deletes the oldest log files once the directory passes 200 MB, empties `daemon.log` past 10 MB, and logs a dependency only from `INFO` up. The first `mp` run after upgrading trims an existing directory.
- **A client that connects to the daemon now sees each account's real sync health.** The bootstrap snapshot reported `unknown` for every account whatever the last pass did; it now carries the verdict of the last completed pass, and `sync.completed` keeps it current. The snapshot's pending holds, running operations and failing diagnostics are typed in `mp-protocol` with the same shapes `send.hold_status`, `operation.status` and `diagnostic.health` answer, so a GUI decodes one type per shape. Nothing on the wire changes apart from the `sync_health` value.

### Performance
- **Opening a large mailbox costs the daemon less and no longer holds one of its workers.** `message.list` formats each row's sort date from the column ingest stored instead of parsing the `Date:` header again, serialises rows borrowed from the store instead of cloned, and reads on the blocking pool; at 50 000 rows the method is 10 to 16% faster and the answer is byte-identical. Past about 34 000 rows that answer exceeds the 16 MiB response cap, which `message.list_stream` (#0138, under Fixed) answers (`docs/baselines/message-list-unbounded.md`).

## [0.10.0] - 2026-09-24

### Added
- **`mp completions <bash|zsh|fish|elvish|powershell>` prints a shell completion script.** Save it with `mp completions zsh > "${fpath[1]}/_mp"` or load it with `eval "$(mp completions bash)"`; it reads no config and never contacts the daemon.
- **The email list pages with `Ctrl+d`/`Ctrl+u` (half page), `PgDn`/`PgUp` (full page) and `Home`/`End`.** Sized to the visible list, clamped at both ends; the pre-daemon `tui-keys.json` capture is now a subset check rather than a byte pin.
- **`mp outbox list --json` and `mp list-mailboxes --json` print the listing as JSON on stdout.**
- **`mp list --json` prints the listing as JSON.** The same rows the table shows, for a script to read without parsing columns.
- **`mp daemon restart` takes `--grace-secs` like `mp daemon stop`, and `start` and `restart` say the daemon started.** The grace is how long work already running may settle before the old daemon goes.
- **The global `-A` reaches every per-account command.** `mp contacts`, `mp calendar rebuild`, `mp cutover` and the `mp config` account commands lost their own `--account` for it; `mp calendar rebuild`, `mp contacts rebuild` and `mp cutover` still cover every account when it is absent.
- **A reply goes to the `Reply-To:` mailboxes, every one of them, and falls back to `From:`.** Reply-all keeps the original sender in `cc:` and never repeats a `Reply-To:` address there.
- **The terminal window is its own crate now, and it cannot reach your mail without asking the daemon (#0126).** The last unit of the move that started five releases ago: everything the window is - the list, the keys, the panes, the overlays - is `crates/mp-tui`, which links the shared configuration and parsing code, the wire types and the socket, and nothing else. It cannot open your store, your keyring or your mail server, and that is now a compile error rather than a rule someone has to keep. Nothing you press changes and nothing you look at moved: the twenty golden frames, `mp --help` and `mp dump-keys --json` are byte-identical, and the same 2 414 tests run. One thing behaves differently in a corner nobody should ever reach: a window whose daemon connection wedged at startup now shows an empty list and an empty preview with a line in the log, where it used to read your store directly behind the daemon's back.
- **The conversation overlay, the reply to a hit only the server has, and the drafts list are the daemon's now (#0126).** Nothing you press changes and nothing you look at moved, which is the point: `tt` still opens the thread a message belongs to, `r`, `R` and `w` on a search hit that is not in your store still quote what is on screen without downloading it, and the Drafts list still catches up when an agent or `$EDITOR` writes a file behind the application's back. What changed is who does the work. The conversation is folded where your store is, because which messages share a thread is a query over every mailbox of the account and the window holds one mailbox at a time. The reply to a server-only hit travels as the message rather than as an address, which is what keeps the reply key from silently downloading the message the way the overlay's separate `f` key does. And the once-a-second scan of the drafts directory is gone: the daemon has watched every account's drafts directory for a while now and says so, so the list reacts to a write in any account rather than only the one you are looking at, and it no longer costs a directory walk four times a second whether anything changed or not. One thing was removed outright: the outbox counts the window read on every account open and every finished sync went nowhere, since the badge that showed them left with the old status bar.
- **The contacts refresh no longer freezes the window, and the agenda moved to where your mail lives (#0126).** Pressing `r` in the contacts view walked every message of every mailbox on the drawing thread: on a real account that is seconds of a window that does not repaint. It is a daemon operation now, so the view stays live while it runs and the same four lines you have always read appear when it finishes, the two refusals that protect a good cache from a thin rebuild included. Nothing else about it changed. Under the surface two more things left the TUI: the agenda the calendar view shows is built by the same code the daemon serves it from, in the crate that owns your store rather than in the client that displays it, and the invitation source `Enter` opens in `$EDITOR` is read over the socket like every other read. The TUI's action layer now reaches your store, your mail server and the send path through daemon methods and through nothing else.
- **The search overlay fills in as the server answers, and the last thing the TUI dialled itself is the daemon's now (#0126).** Pressing `ff` used to show the local hits, then sit on `Searching server...` until every mailbox had answered and paint the lot at once, from an IMAP session the TUI opened on a thread of its own. The search runs in the daemon now and each hit lands as it arrives, so a slow folder no longer holds up the fast one, a message found both locally and on the server still appears once, and a folder the server refuses is reported at the end instead of losing you the other four. `f` on a server-only hit ingests it through the daemon too, and pressing it on a message that is already there says so rather than fetching it twice. Opening a message read-only in `$EDITOR` (`Enter`, `e`) and copying its path or its `mp://` name (`y`) go the same way; the rendition is still the store's own Markdown, still read-only, and the copy is reclaimed when you leave the editor. Nothing you look at moved: the twenty golden frames, `mp --help` and `mp dump-keys --json` are byte-identical. `mp search`'s own server leg is deliberately not routed yet and still opens its own session.
- **The rest of the shared half followed it (#0126).** The second of the three units that put the TUI behind a crate boundary, and like the first it changes nothing you run: `contacts`, `draft` and `reconcile` are split at the line where they stop being about a file and start being about your store, the engine-free halves join `crates/mp-core` beside the rest, and the four RFC 5322 address-string helpers move out of the sending code that happened to own them. Every old path still resolves, the help surface and the key dump are byte-identical, and the test count did not move: 87 tests followed their code into the new crate and the guard that counts them was raised to say so. One thing did change under the surface: the draft preview asks the daemon where the file is and reads it itself, rather than opening your store to look the draft up.
- **The shared half of mp is its own crate now (#0126).** Nothing you run changes and nothing you look at moved: this is the first of the three units that put the TUI behind a crate boundary, and all it does is move the modules the client and the engine both read - configuration, secrets, the OAuth2 token cache, signatures, RFC822 parsing, iCalendar, the search grammar, the `mp://` selector grammar and the shared types - out of the root package into `crates/mp-core`, re-exported under every path they had. The help surface, the key dump and the twenty golden frames are byte-identical, the test count did not drop, and the 329 tests that moved with the code are counted in their new home by the same guard that has watched the workspace layout since Phase 2.
- **The daemon can be left running now: it starts at login, holds the undo-send window itself, stops without dropping work, and can be asked how it is doing (#0125).** Until this release the daemon was something a client started when it needed one. Four things change that. The undo-send window moved out of the TUI: pressing send parks the message for `email.send_hold_secs` in the daemon rather than in whichever window you happened to send from, so the countdown is the same countdown in every window you have open, `u` cancels it from any of them, and quitting the TUI mid-window no longer refuses to quit. It cancels the send and leaves the draft approved, which is what closing the last window has always meant and now says so. `mp send` and `mp send-approved` still send immediately, and `send_hold_secs = 0` still opts out. Stopping is graceful: `mp daemon stop` cancels every armed hold, tells every connected client that the daemon is leaving, waits up to ten seconds (`--grace-secs N` to change it) for work already running to settle, releases the account locks, and names on stdout anything it had to cut short. `SIGTERM` runs the same sequence, so a daemon stopped by the system at logout is as careful as one you stopped by hand, and a TUI whose daemon goes away says `Daemon stopping` and reconnects rather than dying with it. `mp daemon install-service` writes a systemd user unit on Linux or a launchd agent on macOS and enables it, so the daemon is up before you open anything; `--check` reports whether one is installed, `uninstall-service` removes it, and an install over a file you edited yourself is refused rather than overwritten. The macOS half is written and pinned against a committed fixture but has never been run against a real `launchctl`, which is the one part of this release that wants a careful first try. And the daemon answers questions about itself: `mp daemon health` prints one line per account and one per check (the configuration file, the stores, the socket, the log) with a verdict and an exit code a script can branch on, `mp daemon logs` tails the structured log with a level filter and no banner around it, and `mp daemon support-bundle` writes a directory holding the configuration, the health report, the status, the version and the log with every password, client secret and token struck out of all five, `secrets.enc` and the token cache never copied at all. A check whose status moves is announced to every open window, where it lands in the activity log rather than over whatever you were doing. One bug was found by the sustained-load tests this release also adds: the daemon remembered every operation it had ever run, about 0.8 KiB each, forever, so a long-lived daemon grew without bound and got slower as it went. It now keeps the last 256 finished ones and forgets the rest, which on a 60-second mixed load run took it from 113 to 767 holds a second.
- **The TUI now answers from the daemon too, so the whole of mp is one engine behind whatever you have open (#0124).** Until this release the TUI opened your store itself on every cursor move, ran its own IMAP IDLE thread per account, and held the account's engine lock for as long as it was running, which is why `mp sync` in another terminal refused to do anything while it was up. The list, the counts, the preview body, the agenda, the invitation card, every archive, delete, flag and move, both sync keys, send-approved and RSVP all go over the socket now, and the watcher moved into the daemon with them. What you should notice is that the two halves of mp stop being rivals: a message archived in the TUI is at its new address for `mp list-messages` in the next terminal immediately, a sync started from either one is the same pass rather than two fighting for the same mailbox, and the mail that arrives while you are reading reaches the open window as an event instead of as a poll. Nothing you look at moved. The twenty golden frames are byte-identical, `mp --help` and `mp dump-keys --json` are byte-identical to the capture taken before any of this work started, and the twenty overlay keys that no test can press were walked by hand against a daemon-backed build and recorded key by key. Startup is unchanged too: with a daemon already running the first frame is on screen in 7 ms against the old binary's 6, and if there is none the TUI starts one and paints in 35 ms, once per daemon lifetime. When the daemon dies under it, the TUI says `The daemon is not reachable; reconnecting…` on the activity line, starts a replacement and re-reads the whole state from it; what it deliberately does not do is open your store itself to carry on, because two engines on one account is the thing this architecture exists to prevent. Two behaviours changed and are worth knowing. An account whose mail you have never synced now comes up `blocked` with the line telling you to run `mp sync` first, where a half-built local database would otherwise report an empty inbox as though that were the truth. And an attachment or an HTML rendition you open from the TUI is materialised into the daemon's own handle directory, which pins it against the retention sweep while your viewer has it open and reclaims it ten minutes later, rather than into a temp directory that lived until the system cleaned it. Two things stay where they were on purpose: the undo-send hold is still the TUI's own, moving into the daemon next phase, and the server leg of the search overlay is the last part of the TUI that still dials IMAP itself.
- **Every `mp` command now answers from the daemon, and the code that used to answer it in process is gone (#0123).** Until this release the daemon was a cargo feature that shipped disabled, and `cargo install --path .` gave you an `mp` that opened your store, your secrets and your mail server itself. From here there is one build: the feature is gone, a command that touches your mail talks to a background daemon over a Unix socket, and if none is running it starts one and retries, then exits 4 naming `mp daemon run` if that fails too. Nothing you type changes and nothing you read changes: every one of the six migrated slices - reading mail, drafts, archive/delete/open/save, sync and watch, sending and the outbox, and the whole of `mp config`, `mp contacts`, `mp calendar`, `mp invite`, `mp store gc` and `mp cutover` - is compared byte for byte against a binary built from the pre-daemon tag, over seeded fixtures, for every flag and every refusal, and `mp --help` is byte-identical to the baseline captured before any of this started. What you should notice is speed. A one-shot query that read the store in process cost 42 ms and costs 10 ms now, because the daemon is already holding the configuration and the open database and your command pays a round trip instead of an open; a search is 41 ms to 10, a message read 44 to 11, a drafts listing 42 to 9. The exception is a whole-mailbox NDJSON export, which is slower routed (86 ms to 121) because several megabytes now cross a socket, and the first command with no daemon running pays about 65 ms extra once to start one. Five commands deliberately never contact a daemon, so they still work when nothing is listening: `mp daemon *` itself, `mp --help`, `mp --version`, `mp dump-keys` and `mp config path`; `mp config init` is deliberately not among them, since it wants to know where the configuration is before it asks you anything. Three behaviours changed and are worth knowing. `mp watch --mailbox` other than INBOX now watches INBOX and says so on stderr, because the continuous watcher has always been INBOX-only and a per-mailbox one is a second connection class nobody has asked for. `mp contacts search` / `mp contacts stats` against an account with no local store now fail with a reason where they used to print an empty index. And a relative path in a draft's `attachments:` list, `attachments: [report.pdf]` with no leading `~` or `/`, now means the file next to the draft rather than the file in the directory you were standing in when you typed `mp send`: the daemon reads the draft and sends the message, no attachment path is ever sent to it, and the directory a daemon was started from is not one anybody chose. An entry written as `~/…` or as a full path is unaffected, and so is one you attached from the TUI, which stores the path you picked. Under the surface, the direct engine paths every migrated command used were deleted, a thousand lines of them, and a new test walks the client sources for anything that opens a store, a secret backend, a network backend or an engine lock, holding what is left to a written list of seventeen with a reason each: the server half of `mp search`, which no slice migrated and which still dials IMAP or Graph itself; the startup line that warns about missing SMTP credentials, which prints before any socket exists; `mp config show`'s password column and OAuth token line, which are read locally on purpose because a redacted read is not allowed to probe your keyring; and the two `config.toml` setup wizards, which prompt, test the connection you just described and write the file in one interactive pass. The TUI is unchanged and still calls the library directly; it moves next.
- **The daemon now owns an account, its configuration, its drafts on disk and the files a viewer has open (#0122).** Phase 3a gave the daemon a spine that owned nothing; this is the phase where the ownership moves, and it is the first one with a change you can see without the `daemon` cargo feature. Two `mp` processes could always sync the same account at once: the per-account engine lock guarded the two queue drains only, so `mp sync` in one terminal and an open TUI in another both downloaded and ingested the same window into the same store. The lock now covers the ingest half too, and a second engine is refused before it opens a session, which costs no login and no server traffic. The refusal is a success rather than an error, the shape a refused outbox drain already had: `mp sync` prints `Sync skipped: another engine is syncing '<account>'; leaving the ingest to it` and exits 0, and the TUI says the same thing on its status line. The Microsoft Graph path still runs its own loop outside the engine and is not covered. Everything else is still behind the feature and still invisible to an installed `mp`, whose help output is byte-identical to the pre-daemon baseline in both builds. Inside it, an account runtime holds that lock for as long as the daemon lives, so the daemon is the account's engine rather than a visitor: it runs the same three-phase tick the TUI does, drains the outbox before the mutation queue at each end, joins a second sync to the one already running instead of starting a rival, and reports itself blocked rather than fighting an engine another process holds. Two read connections per account sit beside it, so a preview read is answered while a list load and a write are in flight. A finished tick is published as counts and a severity, never as a rendered sentence: `sync.completed` carries what was saved, skipped, pruned, rebound and deferred, and the wordings the CLI and the TUI print are derived from those counts by one shared function, so a GUI can render its own without reverse-engineering a string. The configuration moves in too. The daemon holds the live snapshot, and a reload validates the whole candidate before it stops anything, then stops removed accounts, restarts changed ones, starts added ones and announces itself last, so everything the reload did is already true when a client hears about it; an edit that does not parse leaves the previous configuration running and reports the file and the line. A first run with no `config.toml` can write one through the daemon, a password set through it is redacted in every log line, error and read-back, and removing an account releases its engine lock before the call returns. Two settings were quietly wrong and are fixed by the same work: an account with no `[accounts.smtp]` table at all loaded port 0 where an account with an empty table loaded 465, and the same omission asked for an unbounded body fetch instead of the 30-second default. The one-second poll the TUI runs over the drafts directory moves into the daemon and covers every account's drafts and the shared signatures directory, so an external edit becomes an event. An editor's save dance is one event about the final state rather than a storm: a temporary file renamed over the target, an original renamed away and recreated, and four saves in a row all settle once. A draft that will not parse stays a row a client can see, with the line the parser choked on, and it blocks approval instead of vanishing; the daemon never rewrites or restores a draft it could not read, which is also why a draft with no id is announced under its file name rather than having one written into a file an editor may be holding open. Finally, an attachment or an HTML rendition a client materialises is a handle, and a live handle pins the cached blob behind it, so the retention sweep cannot delete a file out from under a viewer that has it open; the sweep's two safety rules are untouched, `--force` still overrules the fat-finger guard and never a pin, and an unreleased handle is reclaimed by expiry rather than by deletion.
- **The daemon can now hold state, tell clients when it changes, and run work that outlives the call that asked for it (#0121).** Still nothing you run changes: this is all behind the same `daemon` cargo feature as #0120, `cargo install --path .` ships an unchanged `mp`, and `mp --help` is byte-identical to the pre-daemon baseline in both builds. What landed is the spine the ported clients will hang off. Methods no longer sit in a hand-written match in the server: each one declares whether it reads, changes state at once, runs long enough to be worth cancelling, or is work only the client's own process can do, and what its answer carries follows from that declaration rather than from what its author remembered. The daemon derives the capability list it advertises from that same table, so a method cannot be served without being advertised or advertised without being served. `state.bootstrap` hands a client the whole state it mirrors, plus the revision it was captured at, as one serialised operation: the connection is registered for events before the snapshot is taken, and the client drops every event at or below the revision it was given, which together mean a change made anywhere around a bootstrap arrives exactly once, never twice and never not at all. After that, changes arrive as events on the connection, and the shape of an event is chosen for what a client does with it: a small whole thing (an account becoming ready, a draft changing) is replaced outright, while a count is an instruction to re-read one query, which is what lets a hundred count changes for one mailbox collapse into one thing to do. Each connection has its own outbound queue holding at most 512 events or 4 MiB, so a client that stops reading costs the daemon a bounded amount of memory and delays nobody; when it overflows, the daemon throws away that connection's queued state events and asks it to bootstrap again rather than sending it a story with a hole in it. Long-running work answers immediately with an id and reports progress as events, any connection can read or cancel any operation because the daemon serves one person's mail and a sync started from a GUI should be watchable from the terminal beside it, a cancel is a fact by the time it answers rather than a promise, and closing a client's socket cancels only the work that connection declared client-scoped. A third read-only method, `mailbox.list`, answers one account's sidebar hierarchy with its counts, from the same hierarchy the TUI sidebar builds, so the two cannot disagree about which mailboxes an account has. None of it takes an account's engine lock, so a running TUI or `mp sync` still keeps working beside the daemon.
- **The daemon exists, speaks a pinned protocol, and answers two read-only questions over a socket (#0120).** Nothing you run changes: `cargo install --path .` still ships an `mp` that contains not a byte of this, because the whole of it sits behind a `daemon` cargo feature that stays off until the clients are ported. What landed is the transport the CLI, the TUI and a later GUI will all share. Two new crates carry it: `mp-protocol` owns the wire, and `mp-client` owns one connection and the handshake on it, neither of them depending on mp itself, so a GUI can link the client alone and cannot reach the engine by accident. The protocol is JSON-RPC 2.0, one message per line over a Unix socket, capped at 1 MiB per request and enforced on the buffer rather than on a completed line, so a client that streams past the cap without ever ending its frame is cut off instead of buffered. Every public shape has a committed JSON fixture that is parsed, re-serialised and compared byte for byte on every test run, which makes a change to a field name or an error number a deliberate act with a changelog entry rather than a diff nobody notices. `mp daemon run`, `start`, `status`, `stop` and `restart` manage the process. A start takes an advisory lock whose lifetime is the file descriptor's, so the kernel releases it however the process died, and it holds that lock across both the spawn and the wait for readiness, which is what makes two simultaneous starts produce one daemon rather than two racing for the same socket. Readiness is a real round trip over the socket, not the appearance of a file, because a socket inode exists before anything is accepting on it. The runtime directory is user-only and tightened rather than trusted on every start, the socket is created at mode 0600 with no window at a looser one, and a socket left behind by a crash is removed only after a connection attempt proves nobody is listening and the file is ours: anything else, a regular file at that path, another user's socket, a stray permission bit, is reported with its reason and left exactly where it is, because a daemon that deletes files it does not understand is a daemon that deletes your mail. A client that cannot work with this daemon is told why, in terms it can act on. A mismatched protocol range, a capability the daemon does not offer, and a data or config directory that differs from the daemon's each have their own error, and the directory one names all four paths so you can see which override to drop. `daemon.status` and `daemon.stop` deliberately answer before any of that negotiation, which is what lets `mp daemon status` describe, and `mp daemon restart` end, a daemon this build cannot otherwise talk to. Two domain methods are served, `account.list` and `message.list`, and both only read; neither takes an account's engine lock, so a running TUI or `mp sync` keeps working while the daemon answers listings beside it. A listed row carries both of a message's dates, the sort key every stack orders by and the `Date:` header a listing prints, because neither can be derived from the other and a client that had only the first would have to open a store to render a column. The response direction has a cap of its own, 16 MiB, read by both sides from one constant: the daemon refuses to write a reply above it and says so on the request's own id, and a client sizes its decoder by it, so an oversized answer is a named error on both ends rather than a truncated frame on one and a dropped connection on the other. `mp --help` is byte-identical to what it was before any of this, in both builds, which is the property the phase is really measured on.
- **The four decisions the daemon's protocol rests on now have numbers behind them (#0119).** Nothing in mp changes: this is a throwaway benchmark harness outside the build, four decision records, and a proof. The protocol the daemon will speak is expensive to change once clients read it, and three of its shapes are questions a preference cannot settle, so they were measured against the real store through the real read path before Phase 2 fixes anything. A JSON-RPC round trip over a Unix socket costs 0.024 ms more at p95 than the same read done as a direct library call, which is 0.5% of the 5 ms budget the plan set, so JSON-RPC stays and the cache-and-prefetch contingency that was hanging over the preview path is not needed. A 5000-row mailbox travels whole, kept current by row-level delta events, because per sync event whole and paged are both sub-millisecond and paging would move jump-to-date, the metadata filter and select-all to the server, which is a behaviour change inside a migration whose whole criterion is that behaviour does not change. A payload over 1 MiB travels as a temp-file handle rather than a frame, which takes a 10 MiB body 32% faster because the body never gets JSON-escaped, and one frame below that threshold. An account holds two read connections, where one puts a preview read behind whatever long read is already running (11.4 ms worst case) and four buys nothing over two. The ordering algorithm that will let two clients share one authoritative state was also built and raced: a mutation forced at each of the five points around a bootstrap reaches the client exactly once, either in the snapshot or as one event, with no boundary needing a fallback. And the dependency question the plan left open is answered in writing, from crates.io rather than memory: no new crate is adopted, `schemars` reopens at Phase 7 and nothing else reopens on a date, and verifying a connecting client's uid needs no crate at all, since tokio already implements it on both Linux and macOS.
- **The behaviour mp has today is written down, so the move to a daemon can be checked against it rather than remembered (#0118).** mp is being restructured around a background daemon that owns every store read, every network call and every durable operation, with the CLI and the TUI as clients of it and a native GUI after that. The acceptance criterion for all of it is that nothing you can observe changes, and that criterion needs something to compare against, so this release freezes the current surface as committed artifacts under `docs/baselines/pre-daemon/`: the whole `mp --help` surface (50 screens, captured by a script that reimplements the walk the help snapshot test performs, so the two cannot drift), `mp dump-keys --json` (92 bindings, verified byte-identical to the copy the website publishes), and an inventory of the 152 keys the TUI dispatches by hand inside its overlays, which `dump-keys` cannot see and which a port would otherwise drop silently. Beside them, `docs/parity-matrix.md` classifies all 131 capabilities of the CLI and the TUI into what the GUI must deliver, what is a machine-facing surface for scripts, what is an operator diagnostic, what is daemon administration, and what is a one-way migration, each with the source that implements it today and the coverage that tests it. A new test walks the TUI's own sources and asserts that the set of engine modules it imports still matches a checked-in list of 12, so the boundary the migration has to close cannot widen while it is being closed. One instrument was added to the product itself: the store read that builds the preview body is now timed separately from the paint (`[TIMING] tui_preview_query` in the log), because the daemon puts a round trip in the middle of exactly that read and the two costs have to be separable before it does. `examples/mkfixture.rs` builds a deterministic offline mail store so the benchmarks in `docs/baselines/pre-daemon/workloads.md` can be rerun by anyone, with the numbers this host could take recorded next to the five that need a terminal and a real account and are marked `NOT TAKEN` rather than approximated. Nothing here changes what mp does: no command, flag, key or output moved, the 18 golden frames and the help snapshot are untouched, and the whole of it is documentation plus one log line.
- **A sync that keeps downloading the same messages now says so (#0115).** For weeks, every pass on one account re-downloaded the same 16 messages, about 34 MB, from the same mailbox, and reported it as an ordinary sync: nothing errored, so nothing was logged above info, and a pass that downloads mail it already holds looks exactly like a pass catching up on a backlog. #0112 fixed the cause; this is the detector, so the next instance is loud instead of silent. A pass that saw the whole mailbox, downloaded everything it owed and wrote all of it has nothing left to fetch, so mp now remembers what such a pass downloaded, per mailbox, and counts how many consecutive passes downloaded exactly the same messages. At two in a row it warns in the log with the mailbox, the account, the count and the UID range, again at three, then every tenth pass, so a bug that persists for a week stays visible without a line per tick. The TUI status line carries `fetch not converging on <mailbox> (see the log)` and turns amber rather than showing a green "Synced", and `mp sync` prints a warning line per affected mailbox; its exit code is unchanged, because nothing failed, what is wrong is that the work repeats. Only a complete pass counts: one cut short by the fetch deadline (#0113), one whose listing came back short, one that failed to write a message, and a dry run all leave the count untouched rather than resetting it, since they are expected to leave work behind. A mailbox renumbered server-side clears the count with the rest of its cursor state, and so does the first pass that finds nothing new, which is the fetch converging. The detector watches IMAP accounts only: Exchange accounts synced over Graph run a separate loop that never reports it, since the account this came from is an IMAP one.
- **Holding `j` or `k` no longer builds a backlog of frames (#0108).** The loop read one terminal event and repainted, so a held navigation key queued repeats faster than a paint could finish and the cursor lagged the key by the whole backlog, each frame paying a full preview rebuild. Queued events are now folded into the model first and painted once, which is one frame per burst instead of one per repeat. The drain is bounded by a batch cap and a 50 ms budget, so a paste or a stuck key cannot freeze the screen, and it stops on any action that hands the terminal to `$EDITOR` so those keystrokes still reach the editor rather than the app. Event order is untouched, so leader keys (`g`, `c`) and window resizes behave exactly as before. Every paint is also timed in the log now (`[TIMING] tui_draw`), which is the instrument the rest of the preview-latency work is measured with.
- **Signatures are app-managed Markdown files, with a TUI overlay to manage them (#0107).** A signature used to be an `[accounts.signatures.<name>]` table in `config.toml` carrying its content either inline as `text` or as a `path` to a file, so one concept had two representations and adding, renaming or removing a signature meant hand-editing TOML; an inline `text` signature could not be edited persistently at all. A signature is now one Markdown file at `~/.config/mailypoppins/signatures/<name>.md`, where the file name without its extension is both the key and the display name, so the filesystem is the whole index and creating a signature is creating a file. Inline `text` is gone. Which signature an account starts with is not config either: it is app state, recorded in a new `state.json` under the data directory, so `config.toml` carries no signature keys at all. The new `cs` overlay, listed in `?` and reachable from the command palette, covers the rest: it lists the signatures with the default starred, `Enter` sets or clears the default, `e` opens the selected file in `$EDITOR`, `n` prompts for a name and creates it, `r` renames, and `d` deletes behind the usual confirmation. A name that is not a safe file stem is refused with a reason rather than silently rewritten, so asking for `../evil` never quietly produces `evil`. Existing configs migrate on the first run after the upgrade: every `[accounts.signatures.*]` entry is written out to its own file, inline text and `path` file alike, the old default is preserved, and a notice says the tables are now dead and can be deleted. The old layer was per-account and this one is flat, so when two accounts carry the same entry name with different content the second is written to `<account>-<name>.md` and that account's default points there; identical content keeps sharing one file. An entry the migration could not copy out, an unusable name or a `path` that no longer reads, is named on stderr and the notice then stops saying the tables can be deleted, since they hold its only copy. That migration never rewrites `config.toml` (the #0022 precedent of warning rather than editing the user's file), is idempotent, and never overwrites a signature file you have since edited. The hard-break normalisation and the `<!-- mp:sig-start -->` sentinel splicing of #0106 are unchanged, as are `-s <name>` and `--no-signature`.
- **A draft's signature can be picked and edited from the TUI, on a new and an existing draft (#0106).** The compose wizard has a new Signature field between Subject and Body that shows which named signature the draft uses. Cycle it with Up/Down or Ctrl+n/Ctrl+p to choose among the account's configured signatures, and press `e` (or Ctrl+e) to open the selected one in `$EDITOR`. A `path` signature is edited in place and re-read on submit; an inline `text` signature is edited on a temp copy and applied to that draft only, never written back to `config.toml`. The same field rides along when you edit an existing draft's recipients (`ce` in Drafts): changing the selection re-splices the signature block in the draft body, and a plain recipient edit leaves it untouched. The active selection is recorded in the draft's `signature` frontmatter field (absent means the account default), and the spliced block is wrapped in `<!-- mp:sig-start -->` / `<!-- mp:sig-end -->` sentinel comments so a re-splice can find it; both send paths and the preview strip the sentinels, so they never reach a recipient or the screen. This is Part 2 of #0106; Part 1 was the hard-break rendering.
- **Search shows local hits instantly and merges the server's behind them (#0105).** The `ff` overlay used to answer only after the IMAP round trip. Submitting now runs the same query against the local FTS index first, so hits from synced mail render in milliseconds with the footer saying `N local hits; searching server...`, and the server pass keeps running in the background. When it lands, its hits merge into the visible list (deduplicated by Message-ID, sorted by date) without moving the cursor off the entry it was on, and the footer flips to the final count, the same immediate-then-refined flow Apple Mail and Outlook use. A term the local index cannot answer (`to:`, `cc:`, `filename:`, mixed OR groups) skips the local pass silently and is covered by the server pass; a search re-submitted while an older one is still in flight drops the stale result instead of merging it.

### Performance
- **Opening a conversation is served by a `messages_thread` index.** No full account scan and no temp B-tree; an existing store gains the index on its next open.
- **A limited `message.list` is paged in SQL, with the mailbox counted separately.** A listing capped at N rows no longer reads the whole mailbox first.
- **Every mailbox listing reads its invite set through a partial index on `message_blobs`.** An existing store gains the index on its next open.
- **The daemon builds a reply by moving the result in.** `result_value` no longer deep-copies it through `to_value`.
- **The TUI decodes listed rows from a borrowed `Value`.** Its queries no longer clone the whole response before deserialising it.
- **Startup runtimes open their stores in parallel again.** They share the configuration swap lock rather than taking it in turn, so each store's first-open `PRAGMA integrity_check` no longer waits for the previous account's; a swap still waits for all of them.

### Changed
- **`mp daemon` and `mp account` are listed in `mp --help`.** Both were hidden while the daemon was behind a cargo feature; only the debug `--daemon` flag stays hidden.
- **The pre-daemon help byte-identity gates are retired.** The help text may now evolve after the cutover; the sync and send slices check only that each subcommand still offers the pre-daemon flags, and the divergences are listed in `docs/baselines/pre-daemon/README.md`.
- **A message is marked read when you open it, not when the cursor passes over it (#0110).** #0087 made the trigger "the preview shows this row", and because the preview follows the cursor there is no cursor move that is not an open: walking an unread inbox with `j` / `k` marked every row on the way past and queued a `\Seen` op for each, so triage converged state on the server before you had decided anything, and every keypress paid a store open and a write transaction on the UI thread for it. The read bit still converges on open, but the open now has to be one you performed: `Enter` or `e`, and a focus move into the body pane (`Tab` / `Shift+Tab`). `j` / `k` and `J` / `K` mark nothing, so the list is yours to walk. Everything else is unchanged: the write still goes through the same durable path as the manual toggle (#0039), so the local `\Seen` and the owed server op commit together and survive the next sync (#0004); drafts and already-read rows are no-ops; `u` still toggles either way, and a row you toggled back to unread stays unread until you open it again. Coming back to Mail from Contacts or Calendar with the body pane focused is a restore, not an open, and marks nothing.

### Removed
- **HTML mail is no longer re-rendered from its own markup in the preview pane (#0111).** #0091 fed the pane a message's HTML through html2text's rich interface so that headings, lists, tables, links and emphasis survived. Every cursor move paid for it on the UI thread inside the draw: a store open, and on the IMAP path (where there is no separate HTML blob) a read of the entire raw message and a walk of its MIME tree, followed by a span-dense re-render. The one-slot memo behind it only ever saved a repaint on an unchanged row, never a move. The pane now shows the plain text that ingest already flattened out of the HTML, word-wrapped the same way plain mail and drafts always were, so a keypress costs one store open, one indexed lookup, one blob read and one wrap. The cost is the one #0091 set out to remove: links, emphasis, tables and lists collapse into a wrapped block. `b` and `tb` still open the message in the browser with the sender's own layout and images, which is the answer for mail a terminal cannot lay out anyway. This is the last of the four removals in the preview-latency plan, after #0108, #0109 and #0110.
- **Inline images are no longer drawn in the preview pane (#0109).** #0010 shipped `cid:`-referenced images as pixels for terminals that speak kitty, iTerm2 or sixel, and a `[image: name]` line everywhere else. The cost was paid on every cursor move by every row with attachments, on the UI thread, inside the draw: a store open, a full raw-RFC822 read and MIME walk, and a decode per referenced part, thrown away as soon as the cursor moved again. The images themselves are still one keypress away at full size, since `b` and `tb` open the message in the browser with them embedded, so the pane loses a thumbnail and the navigation loses its most expensive per-keypress item. The attachment affordance is unaffected: the headers pane still carries its `Attach:` paperclip line, and `to` / `ts` still list the parts by name. `.html` companions still carry their images, and the startup graphics-capability query the terminal used to be asked is gone with the rest. The `ratatui-image` and `image` dependencies go too, 16 packages out of the lock file.

### Fixed
- **A send, sync or search that finished while the TUI was reconnecting no longer leaves the spinner running (#0121).** After every re-bootstrap the TUI asks `operation.status` about each operation it still awaits and lands the result line the lost `operation.finished` would have shown; an id the daemon no longer knows is dropped.
- **Non-ASCII text no longer panics a slice.** `strip_mailto` on a non-ASCII `CAL-ADDRESS`, a draft filename's date, attachment picker names (now truncated by display width) and `floor_char_boundary` when no character fits the width.
- **`extract_email_address` looks for `>` only after `<`.** A `>` in the display name no longer cuts the address short.
- **`search before:` and `after:` refuse a date that is not on the calendar.** `2024-02-31` is an error rather than garbage sent to the server.
- **Repeated `after:`/`before:` terms narrow the local search the way they narrow the server's.** The latest `after` and the earliest `before` win instead of the last one written.
- **A search value with a line break or a NUL is refused before it reaches IMAP.** On a plain server and on Gmail's `X-GM-RAW` alike; a CRLF would have ended the `SEARCH` line and started a command of its own.
- **Exchange search values are percent-encoded.** `from:a+b@x.com` no longer turns into `a b@x.com`, and `&`, `#` and `"` no longer break `$filter` and `$search`.
- **An invite time in a DST fold or gap keeps its zone.** `TZID=Europe/Berlin` at 02:30 on the October change-over resolves to the earlier instant, and a spring-gap time moves forward per RFC 5545, rather than falling back to an offset-less wall clock the agenda then read in the viewer's zone.
- **Contact sightings are compared as instants.** `first_seen`/`last_seen` are stored in UTC, so a `-08:00` message no longer loses to an earlier `+00:00` one, and the display name follows the newest message.
- **Diagnostics refreshes are serialised.** Two account tasks refreshing at once could publish `diagnostic.check_changed` out of order and leave the ledger stale for a sweep.
- **Two held sends no longer share one undo slot, and a daemon restart no longer leaves a dead hold behind.** `u` cancels the newest hold and the others keep counting; after a reconnect to a new daemon instance the holds are taken from `send.hold_status` rather than kept from the old one.
- **`operation.cancel` on a held send stops the send.** It cancelled the operation record and let the hold fire anyway; now it takes the hold's own cancel path first.
- **A `config.reload` that flips `secrets_backend` is refused until the daemon restarts.** The backend is fixed at startup, so accepting the change made `set-password` write to the old backend while `config.get` named the new one.
- **Account names are validated.** Empty names, `/`, `\`, NUL, `.`, `..` and names differing only by case are refused, since a name is a directory.
- **`config.toml` is rewritten atomically.** A crash or full disk during `config add-account` no longer leaves a truncated file.
- **The installed service points at the binary the user ran, not its canonical path.** A Homebrew Cellar path would have vanished at the next `brew upgrade`; a relative `XDG_CONFIG_HOME` now falls back to `$HOME/.config`.
- **A reply to a server-only search hit honours `Reply-To:` too.** The TUI now carries the header on `draft.create_from_message`.
- **A refetched move placeholder is dropped when its mutation rolls back, and the drain keeps going past a bad row.** The rollback no longer leaves a ghost row, and one row that fails no longer stalls the rest of `pending_ops`.
- **A row whose UID a UIDVALIDITY reset handed to another message is unbound, not overwritten.** Each message keeps its own row and identity.
- **A config reload retires the old runtime before starting its replacement.** The replacement takes the engine lock instead of coming up blocked behind a tick in flight.
- **The account watcher belongs to its runtime, so a reload leaves one watcher triggering ticks.** The old watcher's IDLE round in flight still holds its connection for up to 300 s.
- **A startup runtime defers to a configuration swap that got there first.** A reload during startup no longer leaves a runtime for a removed account or a stale one over the swap's.
- **A stopping client that hangs up no longer holds the shutdown driver.** A report guard releases it.
- **Events still queued when a shutdown settles reach the client before the connection closes.** `daemon.shutting_down` no longer loses the race against the close.
- **A daemon log line is read with the UTC offset of its own date, not today's.** A line written before a DST change keeps its real instant.
- **A previous daemon's leftover handle directories are removed at startup.**
- **Files open with `xdg-open` off macOS, spawned with null stdio.** The opener was macOS `open` everywhere, and nothing the viewer prints lands on the TUI screen now.
- **The search overlay keeps a hit whose archive failed and says so.** It no longer vanishes from the list as though archived.
- **`--all-accounts` beside `-A` is refused on `mp send-approved` and `mp store gc`.** Whichever order the two are written in.
- **The per-call daemon timeout follows the client's connect timeout.** `DAEMON_TIMEOUT` and `CONNECT_TIMEOUT` can no longer drift apart.
- **Help lines no longer repeat clap's own default, and `-A` no longer claims `(default: first in config)`.** That default was wrong on `mp calendar rebuild`, `mp contacts rebuild` and `mp cutover`.
- **The `mp dump-keys` header names the real keymap path.**
- **A bullet list no longer renders a size larger than the prose around it in Apple Mail (#0127).** A message whose body mixed paragraphs and a list came out of Apple Mail's reading pane with the bullets a quarter larger than everything else, while Outlook rendered the same bytes uniformly. The markup was not at fault: the `<ul>` sat inside the styled wrapper `<div>` exactly where it belonged, and WebKit laid the message out uniformly when given it as-is, in quirks mode, and inside a document carrying Mail's own `MUIWebDocument.css`. What Mail did was keep the wrapper's `font-size` for the `<ul>` and fall back to its own default for every `<p>`, and apply the wrapper's `line-height` nowhere. The mistake was ours: the whole message carried its font once, on that wrapper, and let it inherit, which leaves any client free to lose it for part of the content. Gmail and Outlook had already forced the `<head><style>` copy to be duplicated onto the wrapper for the same reason, and this is the same lesson one level deeper. The converter now stamps the style block's declarations onto each element it emits, so every `<p>`, `<ul>`, `<ol>`, `<li>`, `<blockquote>`, heading and table cell carries the font family, size and line height itself, and every link its colour. The `<style>` block and the wrapper stay for the clients that honour them. A `style` attribute the converter already wrote, the `text-align` on an aligned table cell, is extended rather than replaced and still wins, since it comes last in the block. `<pre>` and `<code>` take the size and line height only, so a code block keeps whichever monospace family the client picked. The quoted original of a reply or forward is passed through untouched: it carries the sender's own styling and is not ours to rewrite. The default `font_size` also moves from `12pt` to `16px`, the same computed size in a unit fewer clients mangle; an existing `config.toml` keeps whatever it says, so change it by hand to follow.
- **One slow mailbox no longer holds a whole sync tick (#0113).** A sync asked for every new message in a mailbox with a single command and then waited for it, however long it took: one tick spent 160 seconds downloading about 34 MB from a Sent mailbox, and while a tick runs, nothing else does, so every other mailbox, every other account and every archive, delete or send queued in the TUI waited behind it. The download is now cut into batches of 20 messages, and on a TUI sync each mailbox gets a time budget, 30 seconds by default, configurable per account as `[accounts.imap] body_fetch_deadline_secs` (`0` for the old unbounded behaviour, maximum 600). A mailbox that runs out of budget stops between batches, keeps everything it has downloaded, and picks the rest up on the next sync from where it stopped, so a large backlog arrives over several ticks instead of blocking one. The batches are taken newest first, so what a stopped pass has is the newest mail and what it owes is the backlog. A pass that stopped early is treated exactly like any other incomplete pass: it deletes nothing, since a message it did not download may be the copy that would justify a deletion elsewhere, and it does not advance the point a server-side flag delta resumes from, so no read or answered marker made in another client is skipped. It says so too, once in the log per mailbox and on the status line as `N mailbox(es) stopped at the fetch deadline (resuming next sync)`. `mp sync` is never cut short whatever the config says, since the sync you run by hand is the one that has to converge; nothing about a batch already asked for is abandoned mid-flight, so a connection is never left holding an unread answer.
- **An archive, a delete or a send done during a sync no longer waits for the next sync to reach the server (#0114).** Acting on a mail in the TUI commits the change locally and queues the server half, and that queue was drained once per sync tick, at the start. Anything queued while a tick was running therefore sat until the tick after it, so for the length of a sync every other client kept showing the mail unarchived and the message unsent, and a tick is not always quick: one on the TUM account took 160 seconds before #0112 fixed what made it long. The queue and the outbox are now drained at the end of the tick as well as at the start, on the IMAP path, on the Graph path and in `mp sync`, so a change made while a sync is in flight reaches the server when that sync finishes. The end-of-tick drain also runs when the sync itself failed, which is the case that matters most, since a tick that dies on a refused login or a dropped connection is usually a long one. A drain with nothing to do still costs one row count and says nothing, so an idle account is untouched, and a drain that had to roll a failed mutation back reports it on the status line exactly as the start-of-tick one always did. One change of behaviour in `mp sync`: a mutation queue that cannot be drained at all, an unreadable store or an unusable account, is now reported as a warning and the sync continues, where before it aborted the command before reading anything.
- **A mailbox that is renumbered server-side no longer loses a message (#0117).** When a mailbox is deleted and recreated, IMAP hands out a new UIDVALIDITY and renumbers everything in it, and mp absorbs that by following each message to its new number. Only the pass that noticed the renumbering was allowed to do so, and a pass downloads at most a window (100 messages on a TUI tick, 50 on `mp sync`), so on a larger mailbox every row below that window kept a number the new numbering had already given to a different message. The visible half was a duplicate: that message was downloaded again on a later pass and written a second time. The half that mattered was silent. A number a row still claims is a number the fetch skips, and the server keeps listing it so nothing prunes the row either, so the message the server actually holds there was never downloaded and never would be, a full sync included, while the flags the server reported for it were applied to the wrong row on every pass. A pass that detects a renumbering now takes every row still sitting on a number it did not itself verify off that number, which frees the number for the message that now wears it and leaves the displaced row rebindable, so it takes its own new number back, with the thread assignment and the attachments that ride on it, as soon as a pass downloads its message. Which pass that is follows from where the row sits: a tick asks for the top of the mailbox, and the rows this repairs are below it by construction, so the recovery completes on the next full sync rather than on the next tick, and until then those rows hold no number, which makes them invisible to the prune and to the flags the server reports. That is still the difference between a store that heals and one that does not, because before this the recycled number sat in the skip list and blocked a full sync exactly as it blocked every other pass. Rows on numbers the server does not list are left where they are. The #0112 rebind gate is untouched, so several server-side copies of one message still get one row each, and a second pass over an unchanged mailbox still moves nothing. A store that already carries the damage from a renumbering that happened before this release is not repaired by it, because the repair runs only on a pass that sees a renumbering, and that one is over. Forcing one is a one-line edit to the cursor the sync keeps, with `mp` not running: `sqlite3 ~/.local/share/mailypoppins/<account>/store.sqlite3 "UPDATE sync_cursors SET uidvalidity = 0 WHERE mailbox = 'inbox';"`. `sync_cursors.uidvalidity` is the UIDVALIDITY the last pass recorded for that mailbox, its `mailbox` key is mp's own name for it (`inbox`, `sent`, `archive`, or the server name for any other configured mailbox), and 0 is a value no IMAP server hands out, so the next pass reads it as a renumbering, unbinds the stale rows, and a full sync after that puts every message back on one row. Deleting the account's `store.sqlite3` also works and costs a full re-download of the mailboxes, but the outbox lives in that file and is the one table that is not a cache, so `mp outbox list` has to report it clear first or the messages still waiting to be sent go with it.
- **Sending no longer files several copies of the message in the Sent mailbox (#0116).** Six messages sent within a few minutes ended up on the server 6, 5, 4, 3, 2 and 1 times. Every one of those copies was appended by mp: the outbox drain that files a Sent copy runs once per send, and it was re-entrant per account, so each new send started a drain that picked up the rows the drains already in flight had not finished and appended them again. A slow APPEND widened the window, and a 19.7 MB message taking 5.8 seconds was enough for six drains to overlap. The duplicate guard could not catch it either, because it only ran on a retry and these were all first attempts. The drain now runs under the same per-account lock the mutation queue uses, so at most one drain per account exists at a time whether the other one is in this process or in another `mp`, and a drain that is refused the lock does nothing rather than duplicating work; the one holding the lock files what its refused peers left, so nothing waits for the next tick. The APPEND attempt is also committed to the row before the request goes out rather than after it comes back, which is what lets the next drain tell "this was never appended" from "this was being appended by a process that died": the second case now searches the Sent mailbox before appending, and finds the copy. A first attempt still costs no search. This stops new duplicates; the copies already on the server stay there, and removing them is a decision the upgrade does not take.
- **Sync no longer re-downloads the same messages on every tick (#0112).** A mailbox holding more than one server-side copy of a message could not be mirrored, so the fetch never converged: on the TUM account every pass reported an identical `Store fetch for 'Sent Items': 16 new, 84 already ingested` and one tick spent 160 seconds re-downloading about 34 MB. The cause was in ingest. When a fetched UID was not in the store, ingest looked the message up by `Message-ID` in that mailbox and moved the row it found onto the new UID. That lookup exists to absorb a UIDVALIDITY reset, but it ran unconditionally, so several copies of one message shared a single row whose UID flipped to whichever copy was ingested last, leaving the other copies out of the skip list, reported new on the next pass, downloaded in full, and rebinding the row back, forever. Nothing errored and nothing was logged, which is why it ran for weeks. Ingest now moves a row onto a new UID only when the UID that row is parked on is not one the server is currently listing for the mailbox, and a declined move is logged at warn with both UIDs. A UIDVALIDITY reset still rebinds, including onto a number the renumbered server lists, and a renumbering that hands N copies new UIDs now produces N rows rather than collapsing them; a row parked on the local move sentinel and a sent-copy placeholder are still rebound onto their real UID. A backend that cannot say what the server holds, and a pass whose enumeration came back short, both fall back to the old unconditional behaviour. One user-visible consequence, and it is the mirror being honest: messages the collapse used to hide now appear as the separate copies they are on the server, so the Sent mailbox shows duplicates that were always there. They are two messages on the server, and removing them means deleting one there, which is a decision the upgrade does not take; #0116 is the ticket for stopping new ones being created.
- **A multi-line signature keeps its line breaks again (#0106).** Since the Markdown-native signature of #0103, a line-oriented signature (name, title, address, links) collapsed into one wrapped paragraph, because CommonMark treats a lone newline as a soft break. Signature Markdown now passes through a hard-break normaliser as it is resolved, so every non-blank line followed by another gets the two trailing spaces that force a line break in the HTML part, while blank lines stay paragraph breaks. A line already ending in a space is left as-is, so the RFC 3676 signature delimiter (two hyphens and a space) keeps its exact form. The plain-text part carries the padding as invisible trailing whitespace. This is Part 1 of #0106; TUI editing of signatures is Part 2.
- **Search results are no longer a dead end (#0104).** Hits in the `ff` overlay had a full action set (open, reply, forward, archive, attachments) but nothing said so: the footer kept showing the form keys, and a declined action wrote to the status bar the overlay covers, so pressing `Enter` looked like nothing happened. The footer now advertises the list keys whenever the result list has focus, and every decline speaks in the overlay's own footer line. The actions themselves grew the missing halves: `Enter` closes the overlay and puts the mail-list cursor on the hit (mailbox switch included), `e` keeps the read-only `$EDITOR` view, `y` materialises the hit's Markdown rendition and copies its path to the clipboard, and `f` fetches a server-only hit into the local store (by Message-ID with its real UID on IMAP, from the already-fetched payload on Graph), after which it behaves like any synced message.
- **`x` can send an unapproved draft again, and the draft-status keys are back (#0092).** Approve-and-send on a draft still in `status: draft` failed with "Email not approved for sending. Current status: draft" even though the file on disk had just been approved: `validate_then_approve` returned the copy it had parsed before the approval write, and the send path checks the in-memory status. It now returns a re-parse, so the single `x` key approves and sends in one step as intended. The #0092 keybinding redesign had also dropped the flat `A` / `D` / `X` keys without rehoming them, leaving approve, unapprove and send-all-approved reachable only from the CLI; they are back in the compose family as `cA`, `cD` and `cX`, Drafts-only and still echoing the letters they carried before.
- **A release with a long notes section no longer fails the publish job.** The v0.9.0 notes exceeded GitHub's 125k character cap on a release body and the API rejected them with HTTP 422. Notes over 120k characters are now truncated at a line boundary and end with a link to the full `CHANGELOG.md` section.
- **The Homebrew tap job finds the checksum assets again.** The formula renderer fetched `mailypoppins-<target>.tar.gz.sha256` while the release workflow uploads `mailypoppins-<target>.sha256`, so every checksum lookup 404'd and the tap update failed on v0.9.0.
- **An HTML signature no longer lands as raw HTML in the draft, sends doubled, or renders at the wrong size (#0103).** When an account's signature was an HTML file (a rich signature exported from another client), three things went wrong: the raw HTML was spliced into the Markdown body you edit; the send path then injected the signature a second time at the `{{SIGNATURE}}` marker, so the HTML part carried it twice; and the injected copy kept its own styles while the typed body did not, so signature and body rendered at different sizes. The signature source is now converted to Markdown as it is read (`[text](url)` links and line breaks preserved), so the draft is always Markdown and never raw HTML, and that one spliced Markdown signature is the single source for both the plain-text and HTML parts of the sent mail, rendered through the same converter as the body so it inherits the body font. The send-time HTML injection is gone; the `{{SIGNATURE}}` marker now only marks where the quoted reply begins. The outgoing HTML also carries the font as an inline style on a wrapper `<div>`, not just in a head `<style>` block, so it survives clients (Gmail, Outlook) that strip `<style>` and body and signature stay the same size there too. Markdown and plain-text signatures are unaffected.

### Security
- **A mail header can no longer write frontmatter keys into a reply or forward draft.** An RFC 2047 encoded-word can decode to a newline; every header-derived scalar is now a double-quoted YAML string with control characters, line separators and characters outside YAML's printable set escaped.
- **The browser rendition runs under `default-src 'none'` and loses every `<meta http-equiv="refresh">`.** The refresh strip decodes character references first, so `&#114;efresh` is caught too.
- **The setup wizard writes its answers as escaped TOML strings and refuses to save a config that does not parse.** A quote or a backslash in an answer can no longer inject a key.
- **The data directory and everything under it is created owner-only (0700).** Accounts, stores, blobs, tokens and logs; an existing wider tree is tightened on the next write, so a 0755 home no longer exposes mail to other local users.

## [0.9.0] - 2026-08-30

### Added
- **HTML-dominant mail renders as readable styled text in the preview, not a flat wrap (#0091).** An HTML-only or HTML-dominant message used to reach the preview as plain text flattened at ingest and then re-parsed as Markdown, so its headings, lists, tables, links and emphasis collapsed into a single word-wrapped block. The preview now renders such a message's own HTML directly through html2text's rich interface, mapping its per-span annotations (strong, emphasis, links, code, CSS colours) onto the pane's styles, so the structure the sender wrote survives. Plain-only mail, drafts, and any message html2text cannot parse fall back to the previous rendering, so nothing regresses and the pane never blanks. The `b` / `tb` open-in-browser escape hatch is unchanged, for the mail a terminal still cannot lay out. No new dependency: html2text was already vendored for the ingest-time conversion, which is why the ticket's original "pick an external tool (w3m / lynx / pandoc)" premise was set aside in favour of the already-present crate, for zero-install portability across every release target. (Reversed by #0111.)
- **A sent message is held briefly before hand-off, so it can be undone (#0090).** Pressing send used to hand the message to SMTP the instant the confirm dialog closed, with no reprieve. A send in the TUI is now parked for `email.send_hold_secs` (default 20 seconds) before it reaches the transport: the status line shows `Sending in Ns (press u to undo)`, and `u` in that window cancels the send outright, transmitting nothing and leaving the approved draft in place to send again or edit. When the window elapses the send proceeds exactly as before. The window is configurable under `[email]`; set `send_hold_secs = 0` to opt out and send immediately, the previous behaviour. The hold sits ahead of the shared send path, so it covers both SMTP and Microsoft Graph accounts and both the plain send and the approve-and-send that the single `x` key performs. It is scoped to the interactive TUI; `mp send` and the batch send-approved run are unchanged.
- **Each account can carry a signature, appended to the draft body on compose, reply, and forward (#0099).** A signature used to exist only as an HTML file injected into the message at send time through a `{{SIGNATURE}}` placeholder, invisible while you edited the draft and unusable for the common Markdown-first case. An account now defines its signature under `[accounts.signatures]` as a Markdown snippet, given inline with `text` or by a `path` to a Markdown file (`text` wins when both are set), and it is spliced into the draft body when the draft is created: after the body for a new message, in the reply area above the quoted content for a reply or forward. The signature is therefore visible and editable in the draft rather than added on send. An account with no configured signature adds nothing, exactly as before, and the `-s <name>` / `--no-signature` flags still pick or skip it. The `{{SIGNATURE}}` placeholder is kept in reply and forward drafts as the boundary the send path splits on to place the quoted original, but it no longer carries any signature text of its own. One-time consequence: a draft created before this change holds only the bare placeholder, so it now sends unsigned; re-create (or hand-sign) drafts that predate the upgrade.
- **A draft can gain an attachment from the TUI, no hand-edited YAML (#0098).** Attaching to an existing draft was deferred at the data-layer rebuild, so the only way to add one was to open the draft `.md` in `$EDITOR` and hand-edit its `attachments:` frontmatter, then trust the paths at send time. `t a` on a Drafts row now prompts for a file path (in the same one-line slot the jump-to-date prompt borrows) and appends it to that draft's `attachments:` list. The path is stored verbatim, `~` and all, so it is the very entry `mp send` expands and sends, the write counterpart of #0016's `t o` / `t s` which resolve and open a draft's existing attachments. A path that is not on disk is named on the status line and the prompt stays armed, so a typo is a correction rather than a silent bad entry; the action is Drafts-only and says so elsewhere.
- **The compose wizard takes a short body inline, no `$EDITOR` (#0097).** Every message used to force the editor round-trip: `n` opened the wizard, submit launched `$EDITOR` on the draft `.md`, and only there could a body be typed. The wizard now has a multi-line Body field after Subject, so a one-line reply can be typed and submitted without leaving the TUI. `Enter` on the body inserts a newline; `Ctrl+g` submits from anywhere. A non-empty body is written straight into the draft, which lands in Drafts under the normal approve-then-send lifecycle; leaving it empty keeps the old behaviour and opens `$EDITOR` on the draft, still the fast path for long bodies or replies that quote other mail. The Body field is a `New` compose only: Forward always opens `$EDITOR` on the quoted draft and Edit-recipients rewrites headers in place, so both skip it.
- **A command palette runs any action by name (#0100).** `:` or `Ctrl+p` opens a fuzzy finder over the runnable action catalogue: type part of an action's name, `Enter` runs it against the current context, `Esc` closes. It is the recall path for a forgotten chord, complementing the mnemonic families' fast path for a remembered one. The list derives from the same `KEYMAP` the help overlay, hint bar and website table read, so it needs no second action list and cannot drift; the held-back rows are the ones the palette cannot run (hand-dispatched overlay input, the family leaders, the key-reading view/mailbox/account jumps, and the palette opener itself). Typed characters are literal, so a family leader filters rather than arming a chord.
- **The header pane shows Bcc, Reply-To and an attachment marker, and its scroll is bounded (#0096).** The headers pane was thin: it showed From, To, Cc, Subject and Date, and hid the rest. It now adds a Reply-To row and a Bcc row whenever the message carries those headers (blank values draw no row), and a paperclip `Attach:` line whenever the message has attachments, so the `t o` / `t s` open- and save-attachment actions that already work from the pane have a matching affordance. The `j`/`k` scroll is now clamped to the wrapped content height, so it can no longer run past the last header into an empty void. Reply-To and Bcc are captured at ingest and reach the pane for stored (IMAP) mail; the schema bump refills the cache from the server on the next sync.

### Performance
- **The TUI paints before it opens any store (#0003).** Startup used to build
  every account's state up front, and each `AccountState::new` opened that
  account's `store.sqlite3` to read its counts and outbox; the first open of a
  file runs a full `PRAGMA integrity_check` (~240 ms on a 44 MB store), so five
  accounts meant ~1.2 s of blank terminal before the first frame. The shell now
  paints immediately with zeroed counts and a `··` loading marker, and the
  per-account store opens (with their integrity checks and, on failure, the
  drop-and-rebuild path) run on background threads after the first frame. Each
  account fills in its counts, outbox badge and, for the active account, its
  open mailbox as its store finishes opening; the startup auto-fetch is
  sequenced after the open so a sync never races the first open of the same
  file. Switching to an account whose store is still opening shows an
  `Opening …` status instead of a wrong empty list, and never blocks the UI.
- **The preview body is wrapped once, not every frame (#0093).** Parsing the
  inline markdown and word-wrapping the whole message into styled lines used to
  run on every render, so every scroll keystroke and every idle tick redid work
  proportional to the body length. The styled lines are now memoised, keyed by
  the body content, the pane width and the inline-image set, and only the
  scrolled window is rendered, so a scroll costs the visible height rather than
  the whole body. The cache rebuilds on a selection move, an async body
  arrival, a re-ingest under the cursor, and a terminal resize.
- **The TUI redraws only when something changed (#0093).** The event loop
  called `terminal.draw` on every iteration, roughly four times a second at
  idle, rebuilding all widget content each tick. It now tracks a dirty flag and
  skips the draw when nothing moved; input, resize, watcher events, background
  results and drafts changes all mark the frame dirty, and the busy spinner
  keeps its own slow tick, so idle CPU drops toward zero without stalling any
  background update.
- **The mailbox listing is served by an index, not a sort (#0094).** Loading a
  mailbox filtered by `(account, mailbox)` and sorted by `date_sort DESC, id
  DESC` with no index behind the sort, so SQLite built a temp B-tree on every
  load, and each row paid a correlated `EXISTS` subquery for its invite badge.
  A new `messages_list` index on `(account, mailbox, date_sort DESC, id DESC)`
  lets the listing walk straight off the index, and the invite flag now comes
  from a deduplicated `LEFT JOIN` rather than a per-row subquery, so a mailbox
  switch or a reload is one index scan with no temp sort. The listing content
  is unchanged; the schema version bumps to 7, which rebuilds existing stores
  from their cache on the next open.
- **Network actions share one tokio runtime instead of building a fresh one
  each (#0095).** Every background sync, send and search, plus the IMAP and
  Graph watcher threads, used to call `tokio::runtime::Runtime::new()` on their
  own thread and tear the whole runtime down when the op finished, spinning up
  a worker thread per core and a blocking pool every time. They now `block_on`
  a single lazily-built multi-thread runtime that lives for the process, so an
  action pays the work and not the thread-pool churn. Blocking semantics are
  unchanged: each call still blocks its own OS thread, and no path nests one
  runtime inside another.

### Changed
- **Opening a message in the preview marks it read (#0087).** Reading a message
  used to leave its read bit untouched, so triaging a full inbox meant pressing
  `u` on every row; the read state now converges on open. Showing a message in
  the preview pane sets its read bit through the same durable path the manual
  toggle uses (#0039), so the local write and the owed `\Seen` op commit
  together and the change survives the next sync round-trip (#0004). It fires
  once per open, not on every scroll or idle tick; draft rows and already-read
  rows are no-ops; and `u` still toggles either way, so a message can be marked
  unread again. (Reversed by #0110.)
- **Send approves and sends the current draft in one confirmed step (#0089).**
  `x` acts on the selected draft wherever it is selected; an unapproved draft
  gets one warning dialog ("Draft is not approved. Approve and send?") whose
  confirmation approves and sends together, and an approved draft keeps the
  plain send confirm. The approved flag is persisted only after the draft
  parses and validates, so a refused send no longer leaves an approved marker
  behind (the old confirm-then-error dead end is gone).
- **BREAKING: the TUI keymap moved to an nvim-style mnemonic prefix scheme (#0092).**
  The old flat single-key map, whose meaning changed with pane focus, is gone; there is no
  compatibility layer. High-frequency triage stays flat in every reading pane (List, Headers,
  Body): `j`/`k` move or scroll, `J`/`K` next/previous message, `Enter`/`e` open, `r` reply,
  `a` archive, `d` delete, `u` toggle read, `*` flag, `M` move, `x` send the current draft, and
  `Esc` clears a selection or returns to the list. Everything rarer moved under one of five
  family leaders, each with a which-key popup of its continuations: `f` find (`ff` search all
  mail, `fm` filter the list, `fF` flagged-only), `c` compose (`cn` new, `cr` reply, `ca`
  reply-all, `cf` forward, `ce` edit recipients), `g` go (`gg`/`G` top/bottom, `gj`/`gk` and
  `J`/`K` next/prev, `gt` date, `gm` mailboxes, `ga` switch account), `t` thread/attachment
  (`tt` conversation, `to`/`ts` open/save attachment, `tb` open in browser, `tv` RSVP), and `s`
  system (`ss`/`sS` quick/full sync, `sl` activity log, `sc` config, `sf` log file). Every
  message action now resolves identically whichever reading pane holds focus, so acting on the
  message you are reading no longer needs a focus hop; `Tab` cycles in reading order (Sidebar,
  List, Headers, Body); and no live binding is hidden from the `?` help overlay any more. Body
  half-page scroll moved to `Ctrl+d`/`Ctrl+u`. Sending an unapproved draft with `x` now approves
  it as part of the send. The separate approve (`A`), mark-draft (`D`) and send-all (`X`) keys,
  the account-cycle backtick and `Ctrl+1-9`, and the `\`/`L`/`Ctrl+e`/`Ctrl+l` bindings were
  removed; batch approve and send-all remain on the CLI (`mp mark-approved`, `mp send-approved`).
  The help overlay and the website key table are both generated from the one `KEYMAP` table, so
  they moved with it.
- **Search is one entry point, and the in-list filter no longer reads bodies on the UI thread
  (#0088).** The three former search gestures are collapsed: `ff` opens the unified search over
  sender, subject and body that reaches the server and every mailbox (built on the #0086
  grammar, run off the UI thread with a visible searching state), and `fm` narrows the loaded
  list by metadata, including the sender, which the old `/` could not match. The retired `\`
  content search is gone at the code level too: its `SearchContent` action and the
  `sync_search_bodies` bulk blob read that decoded and lowercased every message body inline on
  the first keystroke (the freeze on a large mailbox, performance audit §b.3) were removed, so
  the in-list filter now only touches the rows already loaded. Body search keeps the FTS
  whole-token semantics of the unified entry rather than the old `\` substring scan (a
  deliberate change flagged in #0043).

### Added
- **Folder entries in `attachments:`.**
  A draft's `attachments:` frontmatter now accepts a directory path, not only individual files.
  A folder entry attaches every regular file directly inside it (sorted by name, subfolders and dotfiles skipped), so a batch of files can be named by one folder rather than listed one by one.
  File entries behave as before, and the two can be mixed in the same list.
  Draft validation warns when a named folder holds no files.
  The expansion is shared by the SMTP and Graph send paths.
- **One search grammar across every backend (#0086a).** `mp search` now speaks a
  single grammar that a single parser lowers to one AST and four renderers, so
  the server path and `mp search --local` finally read the same input (the
  #0043 two-grammar debt is closed). New in the grammar: `has:attachment`,
  `(a OR b)` groups and bare `a OR b`, `filename:`, quoted phrases everywhere,
  and custom `after:` / `before:` dates (`since:` aliases `after:`); the old
  `in:` and `message-id:` directives still work. Every field also has a flag
  (`--from --to --cc --subject --body --filename --has-attachment --after
  --before`) that builds the identical query, so
  `mp search --from boss@corp.com --has-attachment 'invoice OR receipt'` equals
  `mp search 'from:boss@corp.com (invoice OR receipt) has:attachment'`. On Gmail
  (`X-GM-RAW`) and Microsoft Exchange (`$search`/`$filter`) every term including
  the attachment test runs server-side; plain IMAP (RFC 3501) has no attachment
  search key, so that residue is answered from the local store's synced mail and
  the run prints a warning that un-synced mail is not covered. A malformed query
  is now an error with a caret pointing at the problem, never a silent search
  for fewer conditions. Two behaviour changes fall out of parentheses and `OR`
  becoming grammar: a bare multi-word query is now AND-ed per word rather than
  matched as one contiguous IMAP `TEXT` phrase (quote it to keep the phrase),
  and `--local` refuses `to:`/`cc:`/`filename:` (not indexed) with a clear
  message instead of searching them as literal text. The TUI's server-search
  overlay inherits the richer grammar for free.
- **Outlook-shape TUI search form (#0086b).** The server-search overlay (`f`) is
  now a field form instead of one line: a `Search In` scope toggle (Current
  Mailbox / Current Account, per-account only, no All-Accounts), `From`, `To`,
  `Subject`, `Keywords` (free text incl. `a OR b` groups and quoted phrases),
  custom `After` / `Before` date fields, an `Attachment` toggle, and an
  `Advanced` raw-grammar line that accepts the full #0086a grammar and surfaces
  its parse error verbatim. Tab / Shift+Tab cycle the fields, Space flips the
  toggles, Enter searches, Esc closes, reusing the compose wizard's
  conventions. A non-blank `Advanced` line takes over and greys the structured
  fields; otherwise the structured fields build a `search::Query` AST directly
  (no string concatenation) through the same lowering path the CLI uses. An
  empty form is a no-op. No new key binding: `f` still opens the overlay.
- **Retention enforcement (#0060).** The `[retention]` disk cap is now acted on:
  a sweep runs after every `mp sync` and on demand via `mp store gc`. It is the
  first code path in mailypoppins that deletes user data, so every deletion
  decision is pinned by a test. The store is a cache, so eviction removes only
  cached blob *files* (and their refcount rows), never a `messages` row: the
  message list stays complete and a re-ingest re-materialises an evicted body.
  A two-strike marker makes the first over-cap sweep *warn only* (`store at X /
  cap Y, will prune on next run`) and persist a store-level marker; the next
  over-cap sweep evicts, and dropping back under the cap clears the marker.
  Eviction order is age horizon first (attachments then bodies past their
  horizon), then attachment blobs oldest-first, then body blobs oldest-first,
  stopping the moment the store is back under the cap; a blob a message still
  references inside its horizon survives. `mp store gc --dry-run` prints what
  would go; a sweep that would reclaim more than half the store's blob bytes is
  refused without `--force` (a fat-finger guard while on-demand re-fetch of an
  evicted body, #0085, does not yet exist). The default cap is 10 GB
  (per-account `max_disk_bytes` overrides still win), and `mp config show` now
  reports retention as enforced. Raw RFC822 blobs are not evicted (the order
  names only attachments and bodies).
- **Pane zoom (#TKT-0044).** `z` gives the focused pane the whole content
  area, herdr-style, and `z` again restores the split -- a zoomed email list
  gains its contact column back, a zoomed preview reads at full width. The
  zoom follows the focus, so `Tab` under a zoom moves it to the next pane
  instead of stranding one, and the hint bar's badge says `BODY ZOOM` so the
  hidden panes are never mistaken for empty ones. The hint and status rows are
  never hidden by it. Mail view only: Contacts and Calendar are a list and a
  detail card that already resize themselves, and `z` is swallowed there.
- **Inline images in the preview pane (#0010).** A message whose HTML body
  points at its own image parts with `cid:` URLs now shows them as pixels, not
  as nothing: the terminal is asked once at startup what it can draw
  (`ratatui-image`'s capability query -- kitty, iTerm2 or sixel), and each
  referenced image is decoded once per cursor move and painted into rows the
  text flow reserves for it. Only inline-referenced images are drawn; an
  attached photo the body never mentions stays an attachment. Every terminal
  that cannot draw pixels keeps exactly the pane it had, plus a
  `[image: filename]` line per image -- halfblocks were rejected on purpose,
  and no escape byte is emitted anywhere that has not said it understands one.
  A Graph row (no RFC822 to walk), an undecodable part, and anything over 8 MB
  or 40 megapixels degrade to the same placeholder, per image. (Reversed by
  #0109.)

### Added
- **iMIP cancellations and updates, receive side (#0031).** A `METHOD:CANCEL`
  now does something: the event it names is marked cancelled everywhere it is
  shown -- the red "Cancelled by the organizer." banner leads the shared event
  card in the mail preview and the Calendar detail, and the agenda row keeps
  its `cancelled` badge. It is a tombstone, never a deletion: the invite, its
  `invite.ics` and every field on the card stay readable, because an event the
  organizer called off is still something the user may want to look at. A
  re-issued invite with a bumped `SEQUENCE` supersedes the copy already
  stored, and the older copy says so on its card instead of pretending to be
  current. Identity is `(UID, RECURRENCE-ID)` and the version chain is
  `(SEQUENCE, DTSTAMP)`, so a CANCEL naming one occurrence of a series kills
  that occurrence only (the series row lists it and lives on), and a replayed
  or re-delivered copy at an equal or lower version can never clobber newer
  local state. `V` refuses to RSVP a cancelled or superseded version rather
  than mailing an answer the organizer has already moved past. All of it is
  derived on every pass from the stored `invite.ics` blobs and never
  persisted, so arrival order is irrelevant: a CANCEL that reaches the mailbox
  before its invitation applies exactly the same. A malformed or UID-less
  CANCEL costs itself and nothing else. Send-side updates and cancellations
  (re-sending with a bumped `SEQUENCE`) remain open as #0084.

### Added
- **Jump to a date in the mailbox list (#0017).** `g t` arms an inline
  `date:` prompt over the list and Enter moves the cursor to the newest
  message on or before what was typed: `2024-03-07`, `2024-03`, `2024`,
  `today`, `yesterday`, `last week`, `2 months ago`. Nothing is filtered --
  the rows above and below stay exactly where they were, which is the
  difference between this and `/` -- and the jump is a binary search over the
  already date-sorted list, so a mailbox with thousands of rows costs the same
  as one with ten. A date older than the whole mailbox parks on the oldest
  message and says so; a date the grammar cannot read leaves the prompt up
  with the accepted forms on the status line. The grammar is closed on
  purpose: no natural-language date library, because a wrong guess would
  silently land the cursor in the wrong year.

### Added
- **`o` opens a draft's attachments (#0016).** The key only ever worked on
  received mail; on a draft it declined with a status line pointing at the
  `attachments:` list it would not read. It reads it now: the paths in the
  draft's own frontmatter, `~` expanded the way the send path expands it, so
  what `o` opens is the file that will be sent rather than a temp copy of it.
  Zero, one and many attachments behave as they do for received mail (nothing
  to show says so, one file skips the picker, several open it), in List,
  Headers and Preview focus, and `O` saves them for the same reason. A listed
  path that is no longer on disk is named on the status line instead of being
  skipped silently -- that stale path is the `mp send` failure the key is being
  pressed to find out about. No binding changed, so the help overlay and the
  website key table are untouched.

### Added
- **`mp search --local`, ranked full-text search over the store (#0043).**
  Search is a `SELECT` now, not a stream over files: `mp search --local
  <query>` answers from the store's FTS5 index, offline, over every synced
  mailbox of the account at once, best match first. `--mailbox` narrows it to
  one mailbox, `-n` caps the hits and `--full` prints the bodies. The
  server-side `mp search` is untouched and stays the default; the TUI's `\`
  body filter is also untouched, and stays the substring filter it has been
  since #0038 (the reasoning is in `src/tui/app/types.rs`).

  The query is translated rather than passed through: every term becomes a
  quoted FTS5 literal, so `c++`, `(draft)` and a stray quote are searched as
  the text they are instead of failing as syntax. `"a phrase"` matches
  adjacency, a trailing `*` is a prefix, and `subject:`, `from:` and `body:`
  restrict a term to one column. Ranking is bm25 with the subject weighted
  above the sender and the sender above the body, so a word in a subject line
  outranks the same word buried in a quoted reply chain.

  No schema change and no new maintenance: the index has been written inside
  the same transaction as the `messages` row since #0038 and removed by every
  delete path (re-ingest, `mp delete`, the TUI's `d`, the sync prune), which
  the new tests now assert from the query side, through
  `store::search::index_drift`. A whole-account search over a 712-message
  store answers in ~20 ms.

- **Microsoft Graph incremental sync via `/messages/delta` (#0042).** A Graph
  account used to enumerate every message in every folder on every pass, just
  to work out what was new. A quick sync now walks `/messages/delta` from a
  `deltaLink` persisted per folder in `sync_cursors`, downloads only the
  messages that changed, and applies read-status from the same change set.

  The token asserts one thing, "at the moment it was minted, the store held
  every message the folder listed", and every rule around it exists to keep
  that true: it is minted with `$deltatoken=latest` *before* the enumeration it
  is stored alongside, only by a pass that saw the whole folder and wrote every
  message in it, and only together with the folder id it is bound to (Graph's
  UIDVALIDITY equivalent, so a folder deleted and recreated under the same name
  drops its token). A full `mp sync` always relists, which is the periodic
  whole-folder observation the prune leans on; a 410, a 404, an unparseable
  page, a page cap and a chain that ends without a resume point all throw the
  token away and enumerate in the same pass. Deletions are deliberately not
  taken from the delta: a `@removed` entry names the message by Graph id and
  the store keys Graph rows on `internetMessageId`, so a pass whose delta
  reports a removal escalates to the full enumeration and the prune keeps its
  existing source of truth with the #0065/#0072/#0074 coverage gates on
  unchanged inputs. The #0074 ingest bound applies to the token as well as to
  the prune, so a message the store cannot write cannot wedge the delta chain.

  Not yet verified against a live tenant: no Graph account is configured on the
  machine this shipped from, and the acceptance run is split out as #0082. Every
  fallback above is the pre-#0042 pass, so an assumption that turns out wrong
  costs a full enumeration rather than a missed message.

- **`mp cutover`, the end of the file-era `.md` layout (#0040).** Received mail
  used to be one Markdown file per message under the account directory; it has
  lived in the SQLite store since the data-layer rewrite, and the old
  `inbox/`, `archive/`, `sent/` and slugified-mailbox directories have just
  been sitting there since. `mp cutover` closes the transition: it mints an
  `id:` frontmatter field into any draft that has none -- the one-time draft
  import, and the only thing in the old tree the server cannot give back --
  so that draft resolves through a selector and shows up in `mp list`, and it
  then names every dead directory with its `.md` count and size and prints the
  `rm` line that removes it. It deletes nothing itself and runs only when
  invoked: there is no migration on startup. Re-running it writes nothing (the
  ids are already there), and `--dry-run` writes nothing at all.

  This also closes TKT-0047 by construction: the reconcile walk that could be
  fed a forged `method: REPLY` from a sender-controlled `.md` attachment is
  gone, invite statuses are folded from `invite.ics` blobs of message rows, and
  a regression test now pins that a forged attachment cannot move a `PARTSTAT`.

- **`mp show` and `mp list-messages`, a read surface over the store (#0062).**
  After a sync, received mail was reachable only through the TUI or through
  `mp dump-mailbox`, which is a parity oracle emitting NDJSON envelopes rather
  than something to read. `mp list-messages` prints one line per stored message
  with its full selector -- one mailbox with `--mailbox`, otherwise every
  mailbox of the account grouped in sidebar order with `-n/--limit` applied per
  mailbox -- in the order the TUI list shows. `mp show <selector>` prints the
  headers, the attachment list and the body of one message, taking the same
  selector grammar as every other message command (a bare Message-ID is enough
  when it is unambiguous, and a selector naming another account reads that
  account's store). Both are offline: they open no connection and answer from
  the store alone. A body the store no longer holds prints as a note rather
  than an error, and `mp show --json` emits one object whose body is a JSON
  string, so a body that opens with `---` cannot be misread as frontmatter.

- **A flagged-only view in the mail list (#0079).** `F` narrows the list to
  starred messages and widens it back, finishing the half of #0007 that shipped
  the `\Flagged` round-trip and its marker but not the filter. It is a local
  read-side view over rows already loaded, so it costs no server call: the flag
  bit is in the store. It composes with the `/` search rather than replacing it
  (what you see is the intersection), the list title names whichever narrowings
  are on, and the status line keeps showing how many of the mailbox's messages
  are visible.

- **Durable mutation queue and single-engine lock, the #0039 core (internal).**
  Archive, delete, move and mark-read now have a durable home (`src/pending_ops.rs`)
  that commits the local store change and the server op it owes in one
  transaction, so a crash between the two can no longer lose a flag change or
  strand an optimistic move. A background drain retires confirmed ops, backs off
  transient failures, and past a retry budget rolls the local state back to the
  server's and surfaces the failure. A non-blocking `flock` on
  `<account_dir>/store.lock` (`src/engine_lock.rs`) makes at most one process the
  engine for an account, so `mp sync` and an open TUI cannot double-drain. This
  ships the durability plumbing only; the TUI and CLI still mutate the way they
  did, and wiring them onto the queue is the follow-up half of #0039. No
  user-visible behaviour changed.

### Removed
- **The file-era invite rewriters (#0069, internal).** `draft::set_event_rsvp`
  and `draft::set_event_attendee_status` edited an invite's `.md` frontmatter in
  place, which is the shape of the receive path the store cutover deleted; RSVP
  state has come from store rows since #0038, and neither function had a caller
  outside its own tests. They are gone with `AttendeeUpdate`, the two YAML
  helpers only they used, and `types::InboxFrontmatter`, whose one surviving
  reader (the Markdown-rendition format-parity test) now owns it as a fixture.
  The TUI RSVP flow is unchanged.
- **Two dead seams left by the mutation-queue wiring (internal).** `App`'s
  always-zero `bg_mutations` field and its per-account save/restore are gone:
  mutations stopped being background jobs when #0039 wired the queue, so the
  counter had nothing left to count. `ops::run_ops` and its `homogeneous`
  batch-detection helper are gone too: the durable queue drains one row at a
  time through `run_op` and no consumer ever called the batch form. The
  `imap_client` batch primitives it wrapped (`batch_move_on_server`,
  `batch_delete_on_server`) stay, so a future multi-op drain has something to
  build on.

### Changed
- **The test harness no longer mutates the process environment (#0077).**
  Fixtures pointed `MAILYPOPPINS_DATA_DIR`, `TMPDIR`, `HOME` and
  `MAILYPOPPINS_CONFIG_DIR` at a tempdir with `std::env::set_var` and restored
  them on drop, guarded by a crate-wide mutex. The mutex only serialised the
  *writers*: every other test thread was concurrently reading the same
  environment through `getenv` (`tempfile::tempdir()` reads `$TMPDIR`), which
  is a data race on `environ` in a multi-threaded process rather than merely an
  unsynchronised read, and it forced every data-dir test to run one at a time.
  The overrides are thread-local now (`config::test_env`), so a fixture's paths
  are invisible to every other test, no lock is needed and the tests stay
  parallel. Materialised message files resolve through `parse::test_temp_root`
  instead of an overridden `$TMPDIR`. No shipped code path changed: the seams
  are `#[cfg(test)]`.

- **IMAP sessions are persistent and shared, not one per operation (#0041).**
  Every IMAP operation used to open its own connection: archiving three
  messages meant three TCP handshakes, three TLS handshakes and three LOGINs,
  and a sync of three mailboxes meant three more. `src/imap_client/pool.rs`
  now keeps authenticated sessions for the life of the process, keyed by
  server and user; syncs, queued mutations, batches and searches borrow one
  and give it back. This rewrites the one-session-per-operation invariant in
  `docs/architecture.md`, with the owner's approval. Reuse is guarded rather
  than assumed: every borrower re-`SELECT`s, a session idle over 20s is
  `NOOP`-probed before it is trusted and one idle over 10 minutes is dropped,
  connecting retries with backoff, and an operation that failed poisons its
  session instead of returning it, so a half-read response can never be
  misread as the next borrower's answer. The IDLE watcher keeps its own
  dedicated connection, because IDLE blocks the one it runs on.

- **CONDSTORE flag deltas where the server advertises them (#0041).** On a
  server with CONDSTORE (Gmail, Dovecot), a sync now `SELECT`s with
  `(CONDSTORE)`, remembers the mailbox's `HIGHESTMODSEQ`, and asks pass 1 for
  `(UID FLAGS) (CHANGEDSINCE n)` instead of restating every flag in the
  window. The gate is unanimous and strict, because a missed flag change is
  invisible: no CAPABILITY, no `HIGHESTMODSEQ` in the SELECT response, no
  stored resume point, a UIDVALIDITY change, or a server whose modseq went
  backwards all fall back to the full-window flag fetch, which is what keeps
  #0004 fixed. A resume point is only recorded by a pass that saw the whole
  mailbox, so a capped quick sync can never narrow what a later full sync
  asks about. Proton Bridge advertises neither CONDSTORE nor QRESYNC and takes
  exactly the path it took before, unchanged. QRESYNC and UIDPLUS are split
  out to #0081.

  Review follow-up: "saw the whole mailbox" had one hole. The early return for
  an empty window asserted whole-mailbox coverage unconditionally, so
  `mp sync -n 0`, a prune-only pass that fetches no flags at all, recorded
  the server's `HIGHESTMODSEQ` anyway, and the next `CHANGEDSINCE` started past
  every flag change made in between. Both return paths now ask one function,
  `window_is_whole_mailbox(window_len, listed_len)`: an empty window covers
  only an empty mailbox. Confirmed live against Gmail, where a `-n 0` pass with
  a stale stored resume point left it stale (the pre-fix binary advanced it).
  Separately, a batch move or delete whose trailing `EXPUNGE` fails now poisons
  the pooled session: the caller's ops still succeeded, but a half-read EXPUNGE
  leaves bytes in the stream that the next borrower inside the 20 s probe
  window would read as its own answer.

- **The sync orchestration moved behind a `SyncBackend` trait (#0059).** The
  loop that ingests a pass, keeps the #0074 arrival mark, applies flags,
  records cursors and defers the prune used to live between the IMAP calls in
  `imap_client::store_sync`, which is why none of it had a test: driving it
  meant standing up an IMAP server. It now lives in `sync::engine::run_sync`,
  the transport is one trait method (`fetch_targets`), and
  `imap_client::ImapBackend` is its first implementation, with
  `sync_mailboxes` as the wiring around it. The sync types (`SyncTarget`,
  `SyncResult`, `FreshObservation`, and the fetch result now called
  `MailboxFetch`) moved out of `imap_client` into `crate::sync`, so `graph.rs`
  no longer imports them from the other transport's module.

  Nothing about a sync behaves differently: same phases, same order, same
  parallel per-mailbox fetch. What is new is that the engine is now driven by a
  fake backend in tests, offline, and the properties that were previously
  asserted by re-walking the loop's calls by hand (the arrival mark under an
  unwritten UID, its three-pass give-up bound, the failure counts a UIDVALIDITY
  reset clears) are pinned through the real loop instead, alongside new
  coverage of the deferred prune pass, its account-wide gate, `dry_run` and the
  flag application.

  The Graph backend is unchanged and still runs its own copy of the loop: the
  IMAP/Graph parity half of #0059 stays parked with the Graph backend itself.

### Fixed
- **The literal `{{SIGNATURE}}` marker no longer rides along in a message's
  `text/plain` part (#0102).** The plain-text alternative of a sent reply or
  forward was `body_markdown` verbatim, and nothing replaced the
  `{{SIGNATURE}}` placeholder there: only the HTML path consumed it and the TUI
  preview substituted it for display, so a recipient whose client rendered the
  plain part saw the literal `{{SIGNATURE}}` mid-message. Pre-existing before
  #0099 and masked because most clients prefer the HTML part. The plain part is
  now built by dropping the marker and collapsing the blank lines it padded down
  to a single paragraph break, on both the ordinary send and the invite plain
  part; the signature text itself, spliced into the body at draft time (#0099),
  stays, and the HTML splice behaviour is unchanged.
- **A hand-written numeric `id:` in a draft is rejected loudly instead of
  silently re-identifying the draft (#0083).** `id: 123e456` or
  `id: 1234567890123456` typed into frontmatter by `$EDITOR` or an agent is a
  YAML *number*, not a string, so the field read back as absent and the next
  drafts-index refresh minted a replacement into the file: the draft's identity
  changed under every selector and index row, with no error anywhere (this was
  #0077's root cause). Such a file is now skipped with the reason named --
  `frontmatter 'id:' is a number, not a string: quote it (id: "...")` -- through
  the existing #0080 skipped-draft path, so `mp list` prints the path and the
  TUI Drafts list shows the broken file rather than a re-identified one. The
  file is not rewritten. A quoted `id: "1234567890123456"` is a string and is
  honoured verbatim; nothing is coerced. `set_draft_id` now also writes the id
  double-quoted, so the round trip is shape-stable whatever the id contains.

### Fixed
- **The hint bar no longer truncates mid-word, and `d Delete` is back on the
  default-width frame (#0078).** The bar lays every hinted binding of the
  context out end to end on one line and ratatui clipped whatever did not fit,
  so at 120 columns the mail view ended `... Reply / Reply-al` and both
  `a Archive` and `d Delete` were gone: one long description silently cost the
  bindings to its right. `KeyBinding` now carries an optional `short` label
  beside `desc`, used by the hint bar alone -- `Enter / e Open (read-only)`
  rather than `Open in editor (mail read-only)` -- and the bar drops whole
  `keys` + label pairs that do not fit, marking the cut with an ellipsis
  instead of a half word. The help overlay (`?`) and `mp dump-keys` still show
  the full descriptions, and `website/src/data/tui-keys.json` regenerates
  byte-identical. The Contacts and Calendar rows now fit at 120 columns
  outright.

- **A draft id is no longer occasionally read back as a number, silently
  changing the draft's identity (#0077).** `drafts::new_id` minted 16 random
  hex characters and the drafts index writes them into YAML frontmatter
  unquoted, but a plain hex string is not always a YAML string:
  `8808e70039225152` is a float in scientific notation and a 16-digit id is an
  integer. About one id in a thousand had one of those shapes. A float-shaped
  id deserialised the `id:` field to `None`, so the next refresh minted a
  *different* id, the old selector stopped resolving and the draft's preview
  and index row went with it; an integer-shaped one failed deserialisation
  outright and the draft was dropped from the index as unparseable. Minted ids
  now start with a letter, which no YAML number can, and the round trip is
  pinned by a test over 2000 ids. This was the mechanism behind all three
  intermittent test failures in #0077, none of which was a temp-dir or env-var
  race after all.

- **A full sync no longer wipes the delta resume point a delta sync recorded
  (#0041).** `record_mailbox_cursor` wrote `highest_modseq` and `deltalink`
  unconditionally from the caller's struct, and every path that is not a delta
  fetch passes `None` for them. So the first ordinary pass after a CONDSTORE
  or Graph-delta one erased the token, the next pass found nothing to resume
  from, silently fell back to the full window with no error anywhere, and the
  delta would have flapped in and out of use forever. Both columns are now
  carried forward with `COALESCE`, `None` means "this pass has nothing to say"
  rather than "clear it", and the one path that must clear a modseq, a
  UIDVALIDITY reset, does so explicitly. Found in the #0054 review and fixed
  before the first real modseq was ever written; it protects #0042's
  `deltaLink` too.

- **A failed ingest now holds the prune gate shut (#0074).** A message the sync
  downloaded and then failed to write counted as covered, so the pass reported
  itself complete, persisted no arrival mark, and the next pass stood on a floor
  above a message the server still lists: the one remaining way the prune gate
  could open over a hole in the store. The mark is now derived from what the
  pass actually wrote, so an unwritten UID pulls it under itself and the gate
  stays shut until some pass writes the message. The retry is bounded by a new
  `ingest_failures` table (schema v6): after three failed passes the UID is
  given up on with a loud log line and stops holding the prune back, which keeps
  a message the store rejects every time from suspending the prune for the whole
  account for good. One unwritable message never stops the rest of the batch;
  the ingest loop continues past it as it always did. Schema v6 means existing
  stores are dropped and refilled on the next open, as every version bump does.

- **The give-up bound now covers Graph accounts too, and survives a UIDVALIDITY
  reset honestly (#0074 review).** The Graph sync path folded an ingest failure
  into its coverage tuple with no bound at all, so one message the store rejects
  every time kept an Outlook account's prune suspended for good: exactly the
  deadlock the bound closes on the IMAP side. It now runs the same
  `ingest_failures` counter, giving up loudly after three failed passes and
  clearing the count on every success. Separately, the counters are keyed by UID
  and a UIDVALIDITY reset renumbers every one of them, so the rows for a
  renumbered mailbox are now dropped at the reset: a fresh message landing on a
  reused UID gets its own three attempts instead of inheriting a stranger's
  give-up, and rows for UIDs the server stops listing are reclaimed.

- **The website no longer describes the file era (#0070, docs).** The published
  pages still showed a per-mailbox local directory tree, a `.md` plus companion
  `.html` per received message and a `_attachments/` sibling directory, none of
  which the binary has written since the store cutover. The data-directory
  layout, the first-sync walkthrough, the attachment and HTML answers in the FAQ
  and the draft-format attachments section now describe rows and blobs, and say
  which paths are still real: drafts, and the per-message directory a forward
  materialises its source's attachments into.

- **Contacts rebuilds are deterministic and no longer erode a populated corpus
  (#0067).** A message whose `Date:` header is absent or unparseable used to be
  stamped with the wall clock, so it floated to the top of its frecency tier and
  got a different value on every rebuild; it now gets a constant timestamp and
  sinks, the same rule the store's `date_sort = 0` marker applies to those rows.
  A rebuild that comes back with under a fifth of the cached corpus is refused
  as a partial read (the zero case was already refused, #0053), and both `mp
  contacts rebuild` and the TUI say how many they found against how many they
  kept. A corrupt `contacts-cache.json` no longer makes a rebuild fail: it warns
  and counts as empty, so rebuilding repairs it. A cache-save failure in the TUI
  refresh is no longer overwritten by the success status one line later. And a
  `default_from` written as `Name <addr>` now filters the user's own address out
  of their own contact list.

- **The mutation queue converges a crash-replay instead of surfacing a false
  failure (#0039 review, internal).** A move, delete or mark-read whose server
  half landed just before a crash used to replay against a message the source
  folder no longer held; the IMAP move/delete and Graph mark-read backends
  reported that not-found as a plain error, so the drain retried it to the
  budget, parked a succeeded op as `failed` and rolled the local state back
  under it. Those backends now return a typed `ops::NotFoundOnServer`, and the
  drain treats it as a converged replay (retire the row, keep the optimistic
  write). Direct CLI and TUI callers still see the same user-facing "not found"
  error, so deleting a message the server no longer holds still reports it.

### Changed
- **The post-send `\Answered` / `$Forwarded` write is off the send path and
  durable (#0076).** Flagging the source of a reply or a forward used to open a
  full IMAP session per mailbox the source was filed in, on the tail of a
  successful send: three logins for a message held in inbox, archive and sent,
  multiplied per draft by `mp send-approved`. It now commits the local flag and
  a single multi-mailbox `set_answered` op on the `pending_ops` queue in one
  transaction, and the background drain writes every folder over one IMAP
  session at the next sync or startup. The send path spends no network at all
  on bookkeeping, and a flag write that fails is retried instead of lost. The
  durability rules are unchanged: the enqueue happens after delivery and touches
  no outbox row, so bookkeeping still cannot fail, delay or re-send a message,
  and a refused flag op is never rolled back, because the reply did go out.
- **Archive, delete, move and flag toggles are now durable, in the TUI and the
  CLI alike (#0039).** Both frontends route every mutation through the
  `pending_ops` queue: the local change and the server op it owes commit in one
  transaction, so a crash between the two can no longer strand an optimistic
  move or lose a flag change. In the TUI the change is instant and the server op
  is retired in the background by the drain at the next sync or fetch (it builds
  no connection and adds no traffic when nothing is owed); a refusal is rolled
  back there and named in the sync line. This retires the per-mutation server
  threads and, with them, the "Quick sync queued (N ops pending)" stacking a
  sync used to log once per keypress. `mp archive` and `mp delete` keep their
  synchronous feel, enqueueing and then running the op in the same call, and
  still print the same not-found error for a message the server no longer holds.

- **The Contacts and Calendar views got a visual-polish pass (#TKT-0048).**
  They now share the Mail list's cursor-row convention (a raised surface fill
  carrying the selection foreground, in place of the solid green highlight each
  view had invented) and, in the widest layout, own the full frame the way Mail
  does: the ranked list fills the left column and the detail pane the right
  one. The mailbox sidebar and the blank left-middle slot that used to sit
  beside these views off the Mail view are gone; the view switcher stays pinned
  bottom-left. Purely cosmetic, no key bindings or data changed.

- **IMAP sync fetches its mailboxes in parallel now (#0005).** A sync used to
  SELECT each mailbox in turn on one connection, paying the round-trip latency
  once per mailbox; it now opens one connection per mailbox and overlaps them,
  turning `N * latency` into roughly one. On a warm three-mailbox account this
  cut `mp sync` from about 1.9s to 0.7s (Gmail) and 2.5s to 1.3s (Exchange).
  The fan-out is capped by a new per-account setting, `[accounts.imap]
  fetch_concurrency` (default 4, range 1-8); set it to 1 to restore the old
  single-connection behaviour if a server throttles. Only the network fetch
  runs in parallel, ingest still writes to the store serially in mailbox order,
  so nothing about the prune or flag behaviour changes.

- **The config directory is now `~/.config/mailypoppins/` (#0022).** It was
  `~/.config/email/`, which was the last user-visible place the old name
  survived. Your existing directory is moved for you, once, the next time you
  run `mp`, and the move is announced on stderr. Nothing inside it is read or
  rewritten, so passwords, signature files and account settings come across
  untouched. If the move cannot be done, `mp` says so and prints the exact `mv`
  to run rather than starting up against an empty config.

  One thing the move cannot fix for you: a value in `config.toml` that points
  *into* the old directory, such as a signature at
  `~/.config/email/signatures/work.html`. The file moved, the string in your
  config did not. `mp` names every such key, its old value and the exact
  replacement, once, right after the move, because otherwise the first you
  would hear of it is a message going out unsigned.

  Both `config.toml` and `secrets.enc` live there. A new
  `MAILYPOPPINS_CONFIG_DIR` env var overrides the location, mirroring
  `MAILYPOPPINS_DATA_DIR`; setting it skips the move entirely.

- **The OS keyring service is now `mailypoppins` (#0022).** Only relevant if
  you opted into `secrets_backend = "keyring"`. Nothing is lost: a password not
  found under the new name is looked up under the old `email-cli` one, and your
  next `mp config set-password` files it under the new name for good.

- **The Cargo package and library are now `mailypoppins` (#0022),** not `email`.
  Invisible unless you build from source, where imports read
  `use mailypoppins::...`. The installed binary is still `mp` and the version
  string is still `mailypoppins X.Y.Z`.

- **A sent draft records `sent_via: "mailypoppins X.Y.Z"` (#0022),** not
  `email-cli X.Y.Z`.

### Fixed
- **A draft whose frontmatter will not parse no longer vanishes silently
  (#0080).** A YAML mistake in `$EDITOR`, such as an `attachments:` list item
  written `-"/path"` without the dash-space, made the whole frontmatter
  unparseable; the drafts index skipped the file with only a log line, so the
  draft dropped out of the TUI Drafts list and `mp list` while sitting on
  disk. The skip is now surfaced. `mp list` prints a warning block after its
  listing naming each skipped file and its parse error (exit code unchanged),
  and the TUI shows the file in the Drafts list as an unopenable error row: a
  warning glyph, the filename, the theme's error colour, and the parse error
  in the preview pane. `Enter`/`e` on that row opens the raw file in `$EDITOR`
  so the YAML can be fixed, `d` deletes it, and send/approve decline cleanly.
  A bare or empty `attachments:` key was already tolerated and still is; no
  other malformation is auto-repaired.
- **A cross-account `mp://` selector now resolves against the account it names
  (#0073 follow-up).** Commands opened the store for `-A`/the default account
  before parsing the selector, so `mp delete mp://tum/drafts/<id>` under a
  different default searched the wrong account's index and failed with a
  right-looking `no match … of tum/drafts`, while `mp delete -A tum <same>`
  worked. Every selector command (delete, reply, forward, archive, save, open,
  path, edit, mark-approved, mark-draft, validate, preview) now resolves the
  account from the selector first, then opens the right store and, for received
  mail, loads the right server credentials. Commands whose transport is bound
  before the selector is parsed (`mp send`, `mp invite`) refuse a cross-account
  selector loudly ("selector names account X but this command is bound to Y")
  rather than acting on the wrong account.

### Added
- **See a message's whole conversation (#0008).** `T` on a message in the list
  opens a conversation overlay: every message that belongs to the same thread,
  oldest first, across every mailbox of the account (a reply sitting in Sent
  shows beside the original in Inbox). `j`/`k` move through it, `Enter` opens
  the highlighted message (switching mailbox when it lives in another one), and
  `Esc` closes. Each row carries its date, sender, mailbox and the same status
  glyph the list uses; a caret marks the message the overlay was opened from.
  The grouping is derived from the `In-Reply-To` / `References` headers ingest
  already resolves into a per-message `thread_id`, so no re-parsing or extra
  sync happens when the overlay opens, and a message whose relatives are not
  downloaded says so rather than opening a one-line overlay. `mp dump-mailbox
  --json` now carries a `thread` field beside `invite`, the conversation key,
  so a script can group related mail without touching headers; this closes the
  "list the related emails" half of #TKT-0051 that threading was always meant
  to own.

- **Flag important messages with a server-backed star (#0007).** `*` on a
  message in the list toggles the IMAP `\Flagged` system flag, marking it
  important the same way every other mail client does. A flagged row shows a
  coloured flag glyph before its subject, and the star is orthogonal to the
  read state, so a message can be flagged and still unread. The toggle is
  optimistic: the local store updates instantly and a background `UID STORE`
  mirrors it to the server, exactly like the read/unread toggle; if the server
  refuses, both halves roll back. It rides the same flag column and sync
  semantics as the read/answered/forwarded axis, so a star set or cleared in
  another client comes back on the next sync, and `mp dump-mailbox` reports
  `flagged` in its flags array. With a multi-select active, `*` flags the whole
  set, flagging when any is unflagged. On a Microsoft Graph account the star is
  kept locally but not mirrored, because that backend stays read-only-aware for
  now; a local filtered flagged view is deferred to #0079.

- **Delete a draft (#0073).** A draft could be created, edited, approved and
  sent, but never removed: `mp delete` only spoke the received-mail selector
  grammar, and the TUI `d` key reported "nothing to delete" on a Drafts row.
  `mp delete mp://<account>/drafts/<id>` now removes the draft file and its
  index row, and `d` on a Drafts row does the same behind the usual
  confirmation. Deleting is local-only, so there is no server round-trip; the
  same index rescan that heals a hand-deleted file drops the row.

  An approved draft is a queued send, so deleting it is refused unless you pass
  `--force` (or demote it first with `mp mark-draft`), and a draft an active
  outbox submission still holds is refused outright, on any flag, so a delete
  cannot pull a send's file out from under it (#0063). `mp delete --sent`
  clears every `status: sent` draft of an account in one call, which is the
  upgrade path for a directory of already-sent drafts left behind by an older
  build.

- **Read a received message in your editor again (#0075).** `Enter` or `e` on
  a message in any mailbox opens it in `$EDITOR`, as Markdown with the headers
  in YAML frontmatter and the body below them. This worked before every message
  moved into the store; the files went, and nothing replaced what they were good
  for, which is searching, folding, and copying out of a long thread with the
  tools you already have rather than through a preview pane.

  The copy is read-only and temporary. It is rendered from the store when you
  press the key, written mode 0444 so the editor opens the buffer read-only, and
  deleted when the editor exits. Nothing reads it back, so an edit forced past
  the read-only buffer reaches nothing, and the status line says so on the way
  out. The frontmatter carries `from`, `to`, `cc`, `subject`, `date`,
  `message_id`, the mailbox, the attachment names, and the whole second status
  axis (`read`, `answered`, `forwarded`).

  `Enter` and `e` on a Drafts row still open the draft file for editing, as
  before. In the IMAP search overlay the same key opens any hit that is already
  in the local store.

- **A second status axis: read, answered, forwarded (#TKT-0051).** A message
  used to have one bit of history, read or unread. It now carries three, and
  they are independent: the list's marker column shows a dot for unread, a
  reply arrow once you have answered it, a forward arrow once you have
  forwarded it, and nothing for a message you have only read. Unread wins over
  the two history glyphs, because new mail is what the list exists to surface.

  The state is never typed in. Sending a reply marks the message it answers,
  sending a forward marks the message it forwards, locally and on the server
  (`\Answered` and the `$Forwarded` keyword every other client already
  writes), and the reverse direction works too: a reply you sent from your
  phone shows up here on the next sync. The flag is written after the message
  has actually gone out, so a reply draft you abandon claims nothing. Reply and
  forward drafts record their source in a new `in_reply_to:` /
  `forwarded_from:` frontmatter key, which is what the post-send step reads.

  Nothing has to be re-downloaded for this: the axis lives in the flag column
  the store already had, and the next sync fills in the two new bits for
  everything in its window. `mp dump-mailbox` reports them as `answered` and
  `forwarded` beside `seen`. On a Microsoft Graph account only the read bit
  syncs, because Graph exposes the other two through extended MAPI properties;
  what mailypoppins sets there is kept locally and is not erased by a sync.

### Changed
- **A mailbox is identified by its role, not by a directory path (#0064).**
  The types still described a filesystem namespace the store cutover deleted: a
  sidebar mailbox carried a `PathBuf`, the role was a bare string compared
  case-insensitively in half a dozen places, and `EmailStatus` carried `inbox`
  and `archived` variants that were file placement states rather than draft
  states. There is now one `MailboxRole` type (`inbox`, `archive`, `sent`, or
  an unmapped mailbox holding its server name), the sidebar carries the store
  key itself, and `status:` in a draft is one of `draft`, `approved` or `sent`
  and nothing else. `mp sync --mailbox INBOX` files its rows under `inbox`,
  where the sidebar and the selectors look for them, instead of under a second
  `INBOX` key nothing lists.

  One real bug falls out of the merge. The sidebar built its store key by
  slugifying the server name of an `[[mailboxes.extra]]` mailbox while sync
  ingested that mailbox under the server name verbatim, so an extra mailbox
  named `Team/Reports` listed empty, counted zero, and swallowed any message
  quick-moved into it under a key sync never reads. Both sides now use the one
  key. For anyone with such a mailbox, the synced rows were the ones that could
  not be reached: they carry the server name, and the slug-shaped filter behind
  the sidebar, `mp dump-mailbox` and `--mailbox <slug>` never matched them, so
  the mailbox read as empty everywhere. What did carry the slug was a row a
  quick move had written under it, which is the half that has to be re-filed.
  The selectors and the dump keep spelling a synced row's mailbox segment with
  the server name, as they always did, and `--mailbox` now takes the server
  name or the sidebar label rather than the slug.

  A `.md` file whose frontmatter says `status: inbox` or `status: archived` no
  longer parses. Nothing has written one since the receive path stopped writing
  files, and no draft was ever created with one.
- **One send implementation behind `mp send`, `mp send-approved` and both TUI
  send keys (#0058).** Sending a draft was written out four times, each with
  its own copy of the recipient parsing, the attachment reading, the quoted
  HTML lookup, the SMTP-or-Graph choice and the post-send bookkeeping, so every
  durability fix had to be made four times and the copies had already drifted:
  the TUI's send-approved never refreshed the drafts index, `mp send-approved`
  over Graph skipped an attachment it could not read and sent the mail without
  it, and a Graph transport error there aborted the whole batch instead of
  counting one failure. `send::send_draft(&draft, &SendContext)` is now the
  single orchestration: it builds the bytes (which is where the approved-status
  requirement lives), commits the outbox row, submits over whichever transport
  the context names, and retires the draft file. The four call sites keep only
  what differs between them, the prompt, the wording and the exit code. Reply
  and forward draft creation was duplicated the same way and is now
  `draft::create_draft_from_source`, one build-rewrite-mint-reindex sequence for
  `mp reply`, `mp forward` and the TUI's `r` / `R` / `w`. Net 200 lines of
  duplication gone, with the two behaviour changes that follow from sharing one
  path: an attachment that cannot be read fails the send everywhere rather than
  being dropped in silence, and the contacts index is bumped on every send that
  reached a recipient, including one whose draft file could not be retired
  afterwards. That second one changes `mp send-approved` over both transports
  and the TUI's single-draft send key; `mp send` and the TUI's send-approved
  already bumped unconditionally. `mp send-approved` now also names the reason
  on the line that says every recipient failed.

  Four smaller changes ride along, each one narrowing a place where the outcome
  of a send was reported wrongly. A draft file that cannot be retired after the
  message has gone out no longer turns the TUI's send key into `Send failed`:
  the failure is a logged warning and the status line reports the send that
  actually happened. `mp send-approved` over Graph now finishes the batch and
  exits 0 with a sent/failed tally, where a transport error used to abort the
  remaining drafts and exit 1, which is what the SMTP loop always did.
  `mp reply` and `mp forward` now exit 1 without printing a selector when the
  drafts-index refresh fails after the draft file is written, instead of warning
  and printing a selector nothing can resolve yet; the id-collision notices on
  that path moved from stderr to the log, where the rest of that scan's warnings
  already were. And the TUI's attachment-read failure is worded
  `Failed to read attachment: <path>`, the wording the CLI already used.

### Fixed
- **An IMAP host that answers nothing at all is given up on after 30 seconds
  (#0076).** Opening a session had no connect timeout, so a host that swallows
  the SYN rather than refusing it, a dropped route or a firewall configured
  that way, held whatever asked for that session for the operating system's own
  timeout, over two minutes on Linux. A sync, the idle watcher and the flag
  write that follows a reply all sat on it. Only the TCP connect is bounded,
  and generously: a server that answers and then goes quiet fails its read on
  its own, and a slow link on a good day must not lose its connection to this.
- **A first sync no longer switches the removal prune off for the whole
  account (#0072 sweep review).** The arrival gate derives the line it holds a
  pass to from what the mailbox is known to have held, and an empty store knows
  nothing, so the first capped sync of a mailbox bigger than the download window
  persisted a mark of `0`: a line demanding that every message the server lists
  be in the store before any pass counts as complete, which a window of 50 or
  100 never reaches, and which could not rise again because the carried mark is
  combined with `min`. Since the prune needs *every* mailbox complete before it
  applies anything, one such mailbox held back removals across the whole
  account, and the schema v5 rebuild plus a capped default (`-n 50`, and 100 for
  the TUI's quick sync) put every store in exactly that state on the first sync
  of the previous build. First contact is not an arrivals situation: with no
  cursor row and no rows, everything the server lists is backlog, which is the
  distinction the gate is built on, so that pass now hands nothing to the next
  one. It still reports itself short, which costs one conservative pass and
  nothing more. The bulk-move deferral the mark exists for is unchanged, because
  a mailbox that has been synced before *has* a cursor: a mailbox emptied
  elsewhere and then bulk-moved into holds no rows at all, and the top its
  cursor recorded is what the 200 copies a 100-UID window could not take are
  still measured against. A store the previous build wrote has its marks of `0`
  cleared once, on the first open by this one; that sweep is stamped in `meta`
  and never runs again, because a mark of `0` stays the right answer for a
  mailbox that held no message at all when it was last synced.
- **A bulk move no longer loses its messages one sync after the gate deferred
  it, and store schema v5 (#0072 review).** The prune gate held a pass back
  when a message that had arrived above the mailbox's high-water mark was not
  ingested, and recomputed that mark from the store on every pass, so it
  protected exactly one. Move 300 messages into a mailbox whose quick sync
  downloads the last 100 UIDs: the first pass defers correctly, the second one
  stands on a mark its own ingest has just raised to the top of the folder,
  finds the 200 copies it never fetched sitting *below* it, declares itself
  complete and prunes the source rows of messages the store holds no copy of
  and a positional window will never go back for. The mark is now persisted in
  the sync cursor (`sync_cursors.arrival_mark`, hence the schema bump) and the
  next pass is held to the lower of carried and derived. It clears the moment a
  pass reaches through it, which any full sync does, and also when the missing
  messages stop being listed at all, so it cannot deadlock. `mp sync -n 0`,
  which computes a full removal set and downloads nothing, no longer reports
  itself as complete coverage and forces the gate open. As always there is no
  migrator: an existing store is dropped and rebuilt empty on first open, the
  outbox is carried across, and the next sync refills it from the server.

  One behaviour worth knowing rather than fixing rides along, now written down
  in the ticket, in `docs/lessons-learned.md` and on the site's FAQ: on Gmail,
  archiving removes the `INBOX` label and the copy in All Mail keeps its
  original low UID, so it is not an arrival, no gate can wait for it, and while
  the inbox row is pruned on the next quick sync the archived copy is re-filed
  only by a full sync. On servers that implement a move as copy-and-expunge
  (Exchange, Dovecot) one pass does both halves.
- **`mp sync --mailbox <name>` files an extra mailbox's messages under the key
  the rest of the product reads (#0064 review).** The role came from the string
  typed on the command line while the server name came from the configured
  mapping, so `--mailbox projects` against a mailbox configured as `Projects`
  selected the right folder on the server and ingested its messages under
  `projects`, a key the sidebar never lists and no selector resolves. Both
  halves of a sync target now come from one mapping, and a `--mailbox` name
  that matches no configured mailbox is an error that names the ones that do,
  rather than a sync into a key nothing reads. That strictness reaches one case
  beyond the extra mailboxes: `mp sync --mailbox inbox` on an account whose
  config has no `[mailboxes.inbox]` used to work by accident, because the name
  was passed to the server verbatim and most servers resolve `inbox` to `INBOX`,
  and now errors. Plain `mp sync` never synced that mailbox for such an account
  either, and the error names the mailboxes that are configured.
- **A rebuild salvages a long-lived outbox again (#0066 review).** Reading the
  rows a damaged page hid works by probing positions the listing never named,
  and the probe started at position 1 whatever the table held. An outbox that
  has drained and refilled for years keeps its live rows at positions far above
  that, so the probe budget was spent entirely on the empty range below the
  first row and recovered nothing. It now starts where the table says its rows
  start.
- **An RSVP reply queues the `from:` address it validated (#0063 review).**
  `build_draft_message` was fixed to carry the normalised address; its twin on
  the RSVP path still stored the raw one, so an account address like
  `Doe, Jane <jane@example.com>` built a reply that failed every submission it
  would ever get.
- **A message archived in another client now leaves the local inbox on the
  next sync (#0072).** The prune diffed the store's UIDs against the download
  window only, the last `--limit` UIDs the fetch had read, so a message the
  server had stopped listing was invisible to it as soon as it sat below that
  window: archiving the oldest mail elsewhere, which is what everyone does
  first, left rows that no number of quick syncs could ever remove. The
  enumeration was there all along, `UID SEARCH ALL` returns the whole mailbox
  and only the download is capped, so the diff now runs against it. One clamp
  survives, at `UIDNEXT - 1`, which is the line between a UID the server issued
  and a placeholder this client wrote for a Sent copy the server has not filed
  yet. Two conditions hold the prune back for the whole pass rather than risk a
  wrong deletion: a mailbox whose listing came back shorter than its own
  `EXISTS`, and a pass that did not ingest every message that arrived above
  what the store already held (a bulk move whose destination window could not
  hold every copy). Both are reported now instead of passing for a clean sync,
  and a full sync applies what a capped one held back. IMAP also runs the age
  guard that already protected a just-sent copy on the Graph side.
- **A recipient the server refused is now recorded, retried and reported,
  instead of vanishing with the status line (#0063).** SMTP runs once per
  recipient here, so a submission has one verdict per recipient; the outbox took
  the first 250 as "accepted" and threw the rest away, which meant a message one
  of its two recipients never got was filed as a clean success and nothing ever
  retried or named the recipient who was refused. Each verdict is now committed
  to the row's envelope: who took it, who was refused for good and why. A retry
  attempts only the recipients that are in neither list, so a recipient that
  answered 250 is never spoken to twice, including across `mp outbox retry`; a
  5xx stops that recipient rather than being retried forever; a recipient that
  gave no verdict at all still parks the whole row for a human. A message that
  went out to some of its recipients and not to the others reaches `done` and
  keeps the note, so it stays in `mp outbox list` as `partial` with the refused
  addresses named, and in the TUI's badge as `OUTBOX 1 (1 partial)`, until it is
  discarded. No schema change: the verdicts ride in the existing `envelope`
  column, and a row queued by an older build reads as "nothing recorded yet".
- **One draft is one submission, however many times send is pressed (#0063).**
  The TUI could send the same draft twice, because the cursor send and an
  approved batch it is by definition also in each reach the send path on their
  own thread, and every build mints a fresh `Message-ID`, so the second run
  looked like an unrelated message to both the outbox and the Sent dedup search
  a retry uses. The outbox row now carries the draft it was built from and
  refuses a draft that already has a row it owns; the send path holds a
  process-wide slot per draft for the length of the send. A `failed` or `done`
  row does not hold the gate, so a deliberate re-send after a human has looked
  still works.
- **A send that failed before the transport no longer parks itself as "may have
  been delivered" (#0063).** The exactly-once marker is committed immediately
  before the SMTP session opens, but an error raised on the way in (an
  unparseable envelope sender, a transport that would not build) propagated with
  the marker still set, so the next resume read it as a submission that died
  inside the conversation and parked a message that had provably never been
  sent. Both send paths now record that failure as the clean pre-submission one
  it is, which clears the marker and leaves the row submittable.
- **A `from:` with a comma in the display name no longer dead-ends a draft, and
  a busy outbox no longer lets a send past the gate (#0063 review).** Three
  fixes from the review of the above. A draft whose `from:` reads
  `Doe, Jane <jane@example.com>` was checked in its quoted form and then queued
  in its raw one, so it enqueued cleanly and then failed every submission it
  would ever get; because the queued row holds the gate and `mp outbox retry`
  refuses a row that has not been submitted, `mp outbox discard` was the only
  way out. The address that is checked is now the address that is queued.
  Second, two processes sending at the same moment could collide on the outbox
  in a way SQLite reports as a busy database, and that error was treated as "no
  store available", which sent the message with no outbox row and no duplicate
  gate at all; a busy outbox is now reported as a retryable error and only a
  store that will not open buys a send without a record. Third, two accounts
  each holding a hand-written draft with the same `id:` no longer refuse each
  other's send.
- **A store rebuild no longer discards queued mail or orphans its blob files
  (#0066).** `Store::open` answers an unusable store file, a schema version that
  moved, a failed `integrity_check`, a file that will not open as a database, by
  deleting it and creating an empty one, on the grounds that the store is a
  cache the next sync refills. That is true of every table but `outbox`, which
  is the record of what has been submitted to a mail server and which no sync
  can reconstruct: a message accepted by SMTP but not yet copied to Sent, or one
  queued for a retry, simply stopped existing, with nothing said to the user
  although `mp outbox list` presents those rows as durable send state. The v4
  bump (#0054) triggered that path for every account at once. Unfinished rows
  (`pending_send`, `sent_pending_append`, `failed`) are now read out of the old
  file before it goes, column by column and by name so an outbox of an older
  shape still comes across, and written into the new one with a reference on the
  raw RFC822 blob each one points at. `done` rows owe nothing and stay behind;
  a row whose state is unreadable is carried as `failed` rather than as
  something a driver would re-submit.

  The blob files were the other half: they survived the rebuild while the
  refcount rows did not, so everything the next sync did not fetch again became
  a permanent orphan that nothing reclaimed. The rebuild now sweeps the blob
  tree against the rebuilt `blobs` table, taking misplaced blobs and `.tmp`
  leftovers with it, and keeping exactly what the carried outbox rows point at.
  Anything that could not be carried is named in a `store-rebuild-<timestamp>.txt`
  note next to the store and in the log line the rebuild already emitted, which
  now counts what was carried, what was discarded and how many blob files were
  swept.

  The review of that change found the salvage reading the old outbox in one
  scan, which a damaged page ends for good: SQLite resets the statement on a
  step error, so every later read answers "no more rows" and the whole tail of
  the table disappeared with the note reporting nothing discarded (196 of 400
  rows carried, 204 unnamed, on the probe). The salvage now reads row by row,
  addressing each row by position and then going back for every position the
  listing itself never named, so a damaged page costs the rows it holds rather
  than every row behind it (372 of the same 400), and whatever is still
  unreachable is counted and named in the note. A submission marker that was written but
  cannot be read as a timestamp now parks its row as `failed` instead of
  salvaging as empty, which the send path would have read as "never submitted"
  and handed back to SMTP. The blob sweep no longer walks a symlinked `blobs/`
  root, where it could have deleted the store file it had just rebuilt. A
  salvage reads at most 10 000 rows and says so when the table held more, and the
  note file's timestamp carries milliseconds so two rebuilds in one second
  leave two notes.
- **A failed sync is now visible without reading the log, per account and per
  exit code (#0071).** #0068's account-level `error!` line put the failure in
  the log file; it was still invisible on screen, because the outcome of a sync
  only ever existed as one shared status line and the last writer won. The last
  writer is whichever account is slowest, which is never the one that failed
  fast: `perso` failed after 54 ms and `tum` overwrote the line with
  `Fetch complete` fifteen seconds later, every tick, for seven weeks. Each
  account now carries its own `SyncHealth` (`Unknown` / `Ok` / `Failed` with the
  reason, the time and a consecutive-failure count), written when that account's
  own result lands, so a failure survives every later success of a different
  account and clears only when that same account syncs cleanly. Every sync path
  writes it: the startup multi-account fetch, the watcher-triggered quick sync,
  `F`, `S`, IMAP and Graph alike. The TUI reads it in two places that no status
  line can race away, a three-row block under the sidebar's mailbox list
  (`⚠ sync failed x12 15:42` and the wrapped reason) and a `⚠` marker on the
  failing account in the status-bar account strip, next to the unseen badge. The
  status line that reports the failure now names its account too.

  `mp sync` gained `--all-accounts`, a loop over exactly the single-account
  body: one account's failure no longer stops the others, every failure is named
  on its own line and again in a closing `1 of 3 account(s) failed to sync:
  perso`, and the run exits 1. One code for any failure, partial or total, and
  the same code for `--all-accounts` as for a single named account, because the
  caller writing `mp sync --all-accounts || alert` is the reader this exists
  for; a distinct partial code is only legible to a caller that already knows
  how many accounts are configured. The single-account form already exited
  non-zero and still does.

  Three review follow-ups ride along. `mp sync --all-accounts` no longer counts
  a local-only account as a failure: an account with no IMAP host and no Graph
  config is the drafts-only case the TUI already supports, so the run prints
  `- <name>: local-only, skipped` and leaves the exit code alone, where it used
  to exit 1 on every run of a config that legitimately holds one.
  `--all-accounts` and `-A/--account` now conflict instead of the selector being
  ignored in silence. An `mp sync` with no account to sync says so instead of
  reporting `✗ : <error>` for the empty default account.
- **An account whose sync fails now says so in the log (#0068).** A sync that
  died at the account level, a refused IMAP login above all, produced one
  transient TUI status line and nothing else: in a multi-account sync the
  accounts that succeeded overwrote that line seconds later, so a Proton Bridge
  that had been signed out since June went unnoticed for seven weeks while
  roughly 2900 logins were refused. The per-mailbox failure right below it had
  warned all along; the account-level one now logs at error level too. The
  persistent surface this also wants, a per-account health mark in the TUI and
  an `mp sync` that exits non-zero naming the failed accounts, is #0071, above.
- **A Graph account with an unloadable Graph config no longer sends over SMTP
  (#0058 follow-up).** Both TUI send keys chose their transport by asking
  whether a `GraphConfig` had loaded, but `AccountState` loads that config
  best-effort, so a Graph account whose config failed to load fell through to
  whatever SMTP config happened to be configured and sent the mail from there,
  under an identity Graph would have stamped. The choice is now the account's
  `auth_method` alone, which makes that case the `Graph not configured` error it
  was always meant to be, and makes the status reachable.
- **The Graph prune no longer deletes the copy of a message you just sent
  (#0065).** Sending through Graph files the local copy under a uid derived
  from our own `Message-ID`, but `sendMail` transmits JSON and Exchange stamps
  an id of its own, so the Sent folder never lists the message under the
  identity the store gave it: the prune #0055 added saw an orphan and deleted
  it, releasing the raw MIME with it, which for a Graph account is the only
  copy there will ever be. A row dated within the watcher's longest poll
  interval is now left alone, which carries the copy through the window where
  the server has not filed the item yet without making it immortal: once the
  server's own copy is in the store, the later pass still clears the duplicate.
  Five more hardenings on the same two functions. The folder enumeration keys
  on the trimmed `internetMessageId`, matching what ingest stores, so a padded
  header can no longer make every message look new *and* vanished at once, a
  delete-and-re-download loop every sync. The enumeration walks the folder
  newest-first and gives up after 250 pages, so a message can neither be shifted
  out of an unordered page window by a concurrent arrival nor silently dropped
  by an endless `nextLink` chain. **A capped quick sync no longer prunes at
  all**: with `-n 100` and a larger backlog, the inbox rows of a hundred
  messages moved to Archive at once used to go in the pass that had not yet
  downloaded their archive copies, leaving them with no row anywhere until the
  backlog drained; the prune now waits for a pass that saw every message in
  every mailbox. Batch sub-request ids are percent-encoded, and a throttled
  sub-response's `Retry-After` paces the rest of the pass rather than being
  ignored, with a give-up after fifty failures so a systematically failing first
  sync costs one pass and six log lines instead of one request and one warning
  per message.

  A follow-up review of that work closed the hole left in the middle of it. The
  prune gate asked only whether `limit` had capped the download, so a mailbox
  whose messages were throttled or failed inside the batch reported a complete
  pass while holding none of them: a sync whose Archive fetch came back empty
  could still prune the inbox rows of messages that had moved there, which is
  the exact loss the gate was built to prevent. A pass now counts every way it
  can come up short, a message asked for and not returned and a message
  downloaded but not written included. Three smaller ones alongside it. A
  sub-response header that is a number rather than a string no longer fails the
  parse of its whole batch, which would have meant zero downloads for that
  folder on every pass with the prune suspended throughout. If a tenant rejects
  the newest-first enumeration, the folder is re-walked unordered instead of
  never syncing again. Throttling no longer spends the failure budget meant for
  requests that cannot succeed, a 503 carrying a `Retry-After` is read as the
  throttle it is, and the pause it asks for is taken before the next chunk goes
  out rather than after the last one, where it delayed the sync for nothing.
- **A Graph sync now converges, prunes, and says so in the timing log
  (#0055).** The sync fixes the IMAP path got over the last months had never
  reached the Graph backend, which still behaved like the file era. Six defects
  went together. **Mail archived or deleted in Outlook web now disappears
  locally**: the folder enumeration already covered every message, so the ids
  the store holds and the server no longer lists are the vanished set, pruned
  after every mailbox has been ingested, the same ordering the IMAP side uses so
  an archived message always has its archive row before its inbox row goes. **A
  message that is new to the store but old on the server is downloaded once**
  instead of being re-detected on every sync forever: detection looked at the
  whole folder while the download asked for the most recent `$top` messages, a
  mismatch a `skipped.min(20)` fudge admitted to; messages are now fetched by
  their own id, twenty per Graph `/$batch` call, newest first so a capped pass
  still takes the arrivals a user is waiting for. **The TUI watcher compares the
  set of inbox ids rather than how many there are**, so one arrival plus one
  archive inside the same minute is no longer invisible, and it keeps one client
  instead of building a fresh one every poll, which saves the connection pool
  and the network refresh of an unexpired token (the cached token blob is still
  read and decrypted on every pass). **A revoked Graph token now reaches the
  user**: it used to be one silent failed request per minute forever, and is now
  a widening poll interval sharing the outbox's backoff curve, up to 15 minutes,
  plus a visible watch error after three consecutive failures. A sync's
  per-message read-flag updates land in **one transaction per mailbox** on both backends
  rather than one commit per message, and the Graph sync path carries the same
  `[TIMING]` marks as the IMAP one.
- **A contacts rebuild no longer wipes the frecency index (#0053).** The
  extractor was the last thing still walking the `.md` tree the store cutover
  deleted: it found zero messages, and `mp contacts rebuild`, the cold-cache
  build and the TUI refresh key each cached that nothing over a corpus months
  of use had accumulated. The rebuild now reads the same `messages` rows the
  TUI and `mp dump-mailbox` read, taking the from/to/cc headers and the
  observation role straight off the row (its `mailbox` column), so it produces
  the index the mail actually supports: 1733 contacts on the largest live
  account, top ten unchanged against the pre-rebuild corpus. Two guards sit
  behind it: **an empty rebuild never replaces a populated cache**, it says so
  on the console and in the log and leaves both the file and the TUI's loaded
  index alone. That is what an account whose store holds no rows yet now does
  instead of losing what the send/sync hooks had collected for it.
- **The Body pane fills for a draft row.** Selecting a draft in the TUI showed
  its headers and an empty body: the preview's memo was keyed on the store row
  a draft does not have, so the key never built and the pane was never filled.
  The memo is now keyed on the entry, message or draft, and a draft row reads
  its markdown from the file the drafts index points at. The lookup is a plain
  read on the UI thread, never a re-index. A row whose file has gone from under
  the index previews empty rather than failing the frame.
- **A sent draft leaves `drafts/`.** Sending rewrote the draft's `status:` to
  `sent` and left the file where it was, so a message that was already gone sat
  in the TUI's Drafts list and in `mp list` forever with nothing left to do to
  it. A send that reached **every** recipient and got an outbox row now deletes
  the draft file: the copy that matters lives on the server, which the durable
  outbox APPENDs to Sent and ingest reads back into the store. A **partial**
  send keeps the file, marked `sent`, because it is the only thing that names
  the recipients who did not get it, and so does a send the outbox store could
  not record, whose only local copy the file is. Sending such a draft again is
  a hand edit rather than a command: `mp send` only builds an `approved` draft
  and neither `mark-approved` nor `mark-draft` will touch a file that says
  `status: sent`, so the user edits `status:` back to `approved` themselves,
  after trimming the recipient lines, because a re-send delivers to everyone
  the file still lists including the ones who already received it. Applies to
  `mp send`, `mp send-approved` and both of their TUI equivalents, over SMTP and
  over Graph. A file hand-edited to `status: sent` is still listed, unchanged.
- **Sync prunes the rows the server no longer lists (#0038 follow-up).** A
  message archived, moved or deleted in another client kept its local row
  forever, and because ingest identity is per mailbox the same message was
  inserted again when the archive synced: the user saw it in two mailboxes at
  once. Sync now compares what the store holds against what the server listed
  and **deletes the local rows the server no longer lists in that mailbox**,
  clamped to the numeric range the fetch window actually covered, so a short
  `-n 50` window can only ever prune inside what the server proved and a
  UIDVALIDITY reset prunes nothing. The prunes are applied after every target
  mailbox has been ingested, so a message that merely moved is already present
  at its destination before its source row goes: it is never absent from the
  store, and its body blob is never released or deleted from disk in between.
  The count is reported by `mp sync` and in the TUI status line. The Graph
  backend still has the same gap and is untouched.
- **The list reloads after a fetch or a sync (#0038 follow-up).** Both only set
  a status line, on a comment that stopped being true when the read path moved
  onto the store: the user pressed refresh and nothing refreshed until a mailbox
  switch or a restart. Every per-mailbox cache of the synced account is now
  dropped, the open mailbox is reloaded off the UI thread the way a mailbox
  switch reloads it, and the sidebar counts are recomputed.
- **The queued-sync status line stops stacking.** One `s` on a busy account
  produced roughly four "Quick sync queued" activity lines a second for as long
  as the background work ran: the event loop released the parked action on one
  condition and the action re-entered a gate reading another. Release and gate
  are now the same condition, and re-parking the same action is silent.
- **Keypress lag and slow startup from a full-file `integrity_check`.** The
  check walks every page of the store (240 ms on a 44 MB file) and ran on every
  open, which the TUI does per call: once per keypress on the preview path and
  ten times before the first paint. It now runs once per file per process. The
  first open still validates in full and still triggers the drop-and-rebuild on
  failure, a rebuilt file is validated on its own next open rather than
  inheriting the dead one's verdict, and a file that fails is walked again
  rather than remembered as checked.

### Removed
- **The dead code the store cutover orphaned, and the last three strings that
  still described the file era (#0057).** Nine items whose callers went with
  the `.md` tree: the `select_inbox_email` draft picker that walked an inbox
  directory, the four `.md`-path helpers in `parse.rs`
  (`attachments_dir_for`, `account_dir_for_email`, `list_attachments`,
  `parse_email_date_prefix`), the `SaveFrontmatter` struct that described how a
  fetched email was written to disk, `config::resolve_mailbox_dir`, and the
  write-only `sent_dir` / `archive_dir` / `inbox_dir` fields carried on every
  account's TUI state. The fourteen tests that existed only to exercise them
  went too, which is the whole of the 820 to 806 suite delta. `open_store`, the
  opener that returns `None` rather than creating a store for an account that
  has never synced, moved from `tui::app` to `store` beside `Store::open`, so
  the contacts extractor and the dump path no longer reach into the TUI module
  for it. **`mp config show` stops printing mailbox directories that do not
  exist**: `[local paths]` now names the store, the blob directory and the
  drafts directory, and `[mailboxes]` maps each role to its server folder and
  nothing else. The `src/graph.rs` module comment no longer claims the client
  integrates with a local `.md` + `.html` + `_attachments/` layer, and `mp
  --help` now describes the whole product rather than the drafts half of it.

### Changed
- **The documentation and the two outputs that still described the file era
  (#0056).** `docs/architecture.md` is the file every session is told to read
  first, and it still taught "emails are files": a `.md` per message with an
  `.html` companion, a module map naming files that were deleted with the
  cutover, an in-memory Message-ID index that no longer exists and a test count
  from three hundred tests ago. It has been rewritten against the tree that
  exists: the store as a cache in front of the server and its drop-and-rebuild
  contract, the blob store, the ingest, read, mutate and send paths, both sync
  backends with their shared prune ordering, the selector grammar, and the TUI
  layering as it really is (`ui/` renders from state alone, `app/` opens the
  store synchronously, the protocol boundary is the part that is absolute).
  Two user-facing strings advertised the same retired model and are now true:
  `mp dump-mailbox` said it reads the local `.md` files, and `mp contacts
  rebuild` said it reads local mailbox files. The `config init` and
  `config add-account` wizards printed an Inbox, a Sent and an Archive
  directory per account that nothing has created since the cutover; all four
  completion blocks now print the account directory, which the wizard creates,
  plus the store, blob and drafts paths that go inside it and what makes each
  of them.
- **Store schema v4: the sync cursor stops storing a UID as a modification
  sequence (#0054).** `sync_cursors.highest_modseq` held the highest UID a
  fetch had seen, which nothing read as a modseq yet. It is now split in two:
  `last_uid` holds the highest UID a fetch saw and is what #0041 will resume
  from, and `highest_modseq` only ever holds a CONDSTORE modification sequence,
  staying NULL until #0041 issues `CHANGEDSINCE`. A UID-sized number passed as
  a modseq makes the server return nothing **and no error**, so the trap would
  have been silent. Three smaller corrections ride the same version bump:
  `sync_cursors` and `pending_ops` now carry the `account` column the rest of the schema carries
  (the cursor row is keyed `(account, mailbox)` like every other per-mailbox
  row), `pending_ops` gains the `updated` timestamp the #0039 backoff is a
  function of, and the two write-only columns (`messages.mtime`,
  `mailboxes.unread_count`) are gone. As always there is no migrator: an
  existing store is dropped and rebuilt empty on first open, and the next sync
  refills it from the server.
- **View switching moved to a `Space` leader; list toggle-select moved to `v`
  (#0033 follow-up).** The TUI view switcher is now **`Space m`** (Mail),
  **`Space c`** (Contacts), and **`Space a`** (Calendar) — replacing the earlier
  `g m/c/a`. Pressing **`Space`** arms the leader from every view and every Mail
  pane and shows the `m/c/a` continuations in the hint bar. To free `Space`,
  **toggle email selection** in the list moved from `Space` to **`v`** (`Esc`
  clear-selection and `Ctrl+a` select-all are unchanged). `g` stays a
  list-scoped leader for `gg`/`G` only.

### Added
- **The read path, calendar and reconcile run off the SQLite store; cold start
  stops walking files (#0038).** The TUI list, body pane, counts, calendar and
  iMIP reconcile all read `store.sqlite3` and the content-addressed blob store
  instead of a `.md` tree; sync ingests raw RFC822 keyed by UID in two passes
  (flags over the window, bodies only for new UIDs). `mp dump-mailbox --json`
  dumps store truth, verified live against the pre-nuke oracle captures with
  every difference classified in `docs/dump-allow-list.md`.
- **Every TUI mutation runs off the store and the selector (#0052).** Reply,
  Reply-all, Forward, Send, Approve, Mark-draft, their batch forms, Edit
  recipients, `$EDITOR` on a draft, attachment open and save, Open in browser
  and the calendar's Open event source all work again instead of declining with
  a status line, and each takes the same path its `mp` counterpart takes: the
  quote and the HTML companion come from the message's blobs, drafts are found
  through the drafts index, sends go through the durable outbox, and
  attachments are materialised out of `message_blobs` where `mp open` and
  `mp save` put them. The server-search overlay gets the same treatment on both
  halves of a hit: one that resolved to a local message reads the store, one
  that never synced is served from the fetch the overlay is already showing.
  Two flows decline permanently and say why: `$EDITOR` on a received message
  and Open on a search hit, both of which used to open a `.md` file that no
  longer exists. The temp directories those files are materialised into are
  created private to the user (0700) and refused if something else already
  holds the path, so a predictable name under a shared `/tmp` cannot be used to
  intercept message bytes; and `A` / `D` over a received-mail selection now say
  the selection holds no draft instead of asking to approve N drafts and then
  approving none.
- **`mp://` selectors and the drafts index (#0050).** Every command that names a
  message now takes a selector, `mp://<account>/<mailbox>/<key>`, and never a
  file path. The key is the Message-ID without angle brackets for received mail
  and the draft's `id:` frontmatter field for drafts, so renaming a draft file
  keeps its selector working. Leading segments can be elided (`mp send <id>`),
  a key that matches two mailboxes is reported with both full selectors instead
  of being resolved by guesswork, and `--mailbox` picks one. `mp path` and
  `mp edit` are the only edges back to the filesystem. `mp list` reads the new
  drafts index, `mp send-approved` takes `--all-accounts`, and `mp new`,
  `mp reply` and `mp forward` print the selector of the draft they created. In
  the TUI, the Drafts mailbox lists from the index (it was empty since #0038),
  a draft written by another process shows up within a second without a
  restart (closes TKT-0045), and `y` copies the selector instead of a file path.

### Fixed
- **Selector keys ending in `.md`, quoted HTML in replies, duplicate draft ids
  and the drafts count (#0050 review).** The filesystem-path heuristic now runs
  only on unqualified input, so a Message-ID on a `.md` ccTLD and a draft id
  ending `.md` survive their own canonical form. `mp reply` and `mp forward`
  quote the sender's HTML again, read from the message's html blob or its raw
  message. Two draft files carrying one `id:` still collapse to one index row,
  but the reindex now picks a deterministic winner and names both paths instead
  of losing one silently. The TUI sidebar counts drafts through the same read
  the Drafts list uses, so an account that has never synced no longer lists
  drafts and counts zero.

### Added
- **Durable outbox for sent mail (#0037).** Every outgoing message is committed
  to the per-account store (raw bytes plus an `outbox` row) *before* SMTP runs,
  and the transition to `sent_pending_append` is committed as soon as the server
  returns 250. SMTP runs exactly once per row: an ambiguous failure parks the
  row as `failed` for inspection and is never re-sent automatically, while a
  clean pre-submission failure stays sendable. Retry drives only the Sent
  `APPEND`, deduplicating through `UID SEARCH HEADER MESSAGE-ID` so a lost
  acknowledgement cannot produce a second copy, and resumes on startup and on
  every sync tick with backoff. A new per-account `save_to_sent` flag
  (`auto` by default, `always` / `never` to override) skips the `APPEND` for
  Gmail, Microsoft Graph and Proton accounts, whose servers file the copy
  themselves. Non-`done` rows show as an `OUTBOX n` badge in the TUI status bar,
  and `mp send` reports honestly: *sent + saved*, *sent + append pending*, or
  *failed*. A crash before the SMTP session opens no longer strands the
  message: the row records the moment submission starts, so the next startup or
  sync sends the ones that provably never reached the transport and parks the
  ones that died inside it. `mp outbox list` shows every queued, retrying and
  failed submission, `mp outbox retry <id>` sends a failed one again after you
  have checked it did not arrive, and `mp outbox discard <id>` drops it and
  releases its bytes.
- **UIDVALIDITY reset detection on sync (#0037).** A server that renumbers a
  mailbox hands the same low UIDs to different messages. The sync now compares
  the server's `UIDVALIDITY` against the stored cursor and refetches the whole
  window when they differ, instead of skipping bodies it has never seen;
  messages that only moved are rebound through their `Message-ID`, keeping
  their thread assignment and stored blobs.

### Removed
- **The local sent `.md` copy.** `update_status_to_sent` is now
  `mark_draft_sent`: it marks the draft in place and no longer writes or moves a
  file into `sent/`. The Sent copy lives on the server and in the store, put
  there by the outbox (#0037).

### Added
- **Search by Message-ID (TECHLEV-6).** `mp search` accepts a
  `message-id:` prefix that resolves an RFC 5322 Message-ID to its message:
  `mp search 'message-id:<abc@example.com>'`. Angle brackets are optional on
  input and always added on the wire, and the match is exact rather than a
  substring, so `<abc@x>` never returns `<prefix-abc@x>`. Works on both
  backends (IMAP `HEADER "Message-ID"`, Graph `internetMessageId eq`), across
  all configured mailboxes by default, and combines with the other prefixes
  (`in:Archive message-id:...`). The TUI server-search overlay (`f`) shares the
  same parser and gets it for free.
- **Local calendar view in the TUI (#0034).** Switch to Calendar with
  **`Space a`** for an **agenda over the invitations already on disk**: date,
  title, and your RSVP state per row, with the shared **event card** (time,
  location, organizer, your RSVP, per-attendee statuses, recurrence) in the
  detail pane. Navigate with **`j`/`k`** (and `gg`/`G`), **`Enter`/`e`** opens
  the invite email in `$EDITOR`, **`V`** RSVPs to a received invitation,
  **`t`** toggles between upcoming-only and all events, and **`r`** re-reads
  the account from disk. One row per event: the Sent/Inbox/Archive copies of an
  invitation collapse by iCal UID (highest `SEQUENCE` wins), RSVP replies are
  not listed as separate events, and an invitation with a matching `CANCEL`
  message is struck through and tagged `cancelled` (and refuses `V`, since the
  organizer already called it off). `.md` files that arrived as *email
  attachments* are never agenda rows, so a crafted attachment cannot spoof,
  displace or cancel a real invitation. The agenda is per-account and loads on
  first switch.
  **Caveat, stated in the pane itself:** this calendar is built *only* from
  invitation emails, so **events you created directly in Outlook (never emailed
  to you) are not shown** — they need the Graph sync backend (#0036). RSVPs
  are still emailed to the organizer and are not written to your Exchange
  calendar.
- **Contacts view in the TUI (#0033).** Switch to Contacts with **`Space c`** for
  a read-only, herdr-style **list + fuzzy search + detail pane** over your
  local contacts index (the same index that backs compose autocomplete). Press
  **`/`** to incrementally fuzzy-filter the list, **`j`/`k`** (and `gg`/`G`) to
  navigate, and the detail pane shows the selected contact's name, address, and
  interaction stats. From a contact you can **compose to it** (**`Enter`** or
  **`n`** opens the compose wizard seeded with the recipient — the overlay
  floats over Contacts, so you return there on submit/cancel), **send it as a
  vCard** (**`v`** exports the contact to a `.vcf` and starts a new draft with
  it attached), or **refresh the index** (**`r`** rebuilds it for the active
  account). The index loads lazily from cache on first switch; the off-Mail
  hint bar now advertises only keys that actually fire.
- **Multi-view TUI foundation: view switcher (#0033).** The TUI is now a
  multi-view client. A herdr-style bottom-left **view switcher** (`mail |
  contacts | calendar` chips, active one highlighted) sits under the mailbox
  sidebar, and the new `Space` leader combos **`Space m`** (Mail),
  **`Space c`** (Contacts), and **`Space a`** (Calendar) switch between them
  from any pane and any view. Mail is the full email client you already know; Contacts and
  Calendar render clean placeholder panes for now (Contacts content and the
  local calendar land in follow-ups). Mail-specific keys are gated to the Mail
  view — only view switching, quit, help (`?`), and the activity log stay live
  in the placeholder views — while **digits 1–9 still jump mailboxes** in Mail
  with no leader collision. Internally, the mail-specific `App` state is carved
  into a `MailView` sub-struct mirroring the existing account-state proxy, so
  the switch parks and restores per-view state cleanly. No existing key binding
  changed.
- **TUI mode/hint bar + `mp dump-keys` (keymap-as-data, #0032).** The TUI now
  shows a herdr-style hint bar above the status line: an accent-background mode
  badge (or `N SELECTED` when a selection is active) plus the next valid
  keystrokes for the focused pane, all derived from a single `KEYMAP` table. The
  previously-invisible `g` leader is now a first-class prefix chord — pressing
  `g` shows its continuations (`gg`, `G`) in the hint bar. `mp dump-keys` prints
  the key bindings as Markdown (or `--json` for tooling); the website key table
  is regenerated from it (`scripts/regen-website-keys.sh`), so the help overlay
  (`?`), the hint bar, and mailypoppins.dev all derive from one source and can
  no longer drift. Subsumes and closes #0019 (configurable keybindings
  groundwork). No existing key binding changed.
- **Organizer-side RSVP reconciliation (iMIP REPLY): `mp calendar rebuild`.**
  When an attendee accepts/declines a `mp send --invite` invitation, their
  mail client sends a `METHOD:REPLY` email that arrives via normal sync
  (parsed + saved with an `event:` block since #0027). Reconciliation
  matches each REPLY by event `UID` to your locally-stored sent invite and
  updates that invite's `event.attendees[].status` for the replying
  address (matched case-insensitively), so you can see who responded.
  `SEQUENCE` is respected — replies for a sequence older than the stored
  invite's are ignored — and when several replies exist for the same
  attendee+UID the one with the highest `(SEQUENCE, DTSTAMP)` wins. Runs
  automatically after each sync (IMAP and Graph), but only when the sync
  actually saved a REPLY, so the common no-calendar path stays free of a
  mailstore walk. The frontmatter update is a line-surgical rewrite of the
  matching attendee's `status:` line only (never a serde re-serialize of
  the whole file), so block scalars, interior blank lines, CRLF endings,
  and quoted/unicode attendee addresses round-trip byte-for-byte.
  Reconciliation is **idempotent and re-runnable over the whole
  mailstore**: `event.attendees[]` is local derived state reconstructible
  from IMAP-visible messages alone (the sent invite + the REPLY emails),
  so two machines syncing the same account converge on identical state
  with no machine-to-machine sync. `mp calendar rebuild [--account NAME]`
  recomputes every invite's attendee statuses from scratch (defaults to
  all accounts), mirroring `mp contacts rebuild`. A reply from an address
  that was never invited is ignored (the organizer's attendee list is the
  invite's). **Honest caveat:** this updates only the *local* mirror —
  without Graph the user's server-side Exchange calendar is never touched.
  `METHOD:CANCEL` and `SEQUENCE`-bump event updates remain out of scope
  (#0031). Ticket #0030.
- **RSVP to calendar invitations (iMIP REPLY): `mp invite accept|tentative|decline <email-path>` + TUI `V`.**
  Respond to a received invite (an email with an `event:` block and a
  sidecar `invite.ics`). Builds a `METHOD:REPLY` `VCALENDAR` whose `UID`
  and `SEQUENCE` are copied verbatim from the sidecar `.ics` (the source
  of truth, never the frontmatter cache), with a single `ATTENDEE` = your
  account address carrying the chosen `PARTSTAT`
  (`ACCEPTED`/`TENTATIVE`/`DECLINED`), a fresh `DTSTAMP`, and the echoed
  `ORGANIZER`. `RECURRENCE-ID` is intentionally absent — v1 answers the
  whole series only. The reply is emailed to the `ORGANIZER` as
  `multipart/alternative [ text/plain, text/calendar; method=REPLY ]`
  with an Outlook-convention subject (`Accepted: <summary>` /
  `Tentative: <summary>` / `Declined: <summary>`), and appended to the
  server Sent folder best-effort. On a successful send the local
  `event.rsvp` frontmatter is flipped in place (the sidecar is untouched)
  via the same safe in-place YAML rewrite machinery as draft edits. The
  TUI gains an invite badge (calendar glyph) in the email-list row, an
  event summary card at the top of the preview pane (title, time,
  location, organizer, your RSVP state, per-attendee statuses,
  recurrence, and the honest "not synced to Exchange" caveat), and a
  single `V` key that opens a small Accept / Tentative / Decline overlay
  (Esc cancels); the reply is sent on a background thread. RSVP is only
  offered for received `REQUEST` invites — your own sent invites make you
  the organizer and are guarded with a hint. Graph accounts error clearly
  (Graph RSVP is #0036). No RSVP note text and no per-occurrence
  responses in v1. Ticket #0029.
- **Send calendar invitations (iMIP): `mp send --invite`.** Send a
  `METHOD:REQUEST` invitation over SMTP that renders as an actionable
  Accept / Tentative / Decline event in Outlook, Gmail, and Apple Mail.
  New flags: `--invite --to <addr> [--cc <addr>] --subject <text>
  --start <when> (--end <when> | --duration <dur>) [--location <text>]
  [--description <text>]`. The subject is reused as the event `SUMMARY`
  and attendees come from `--to`/`--cc` (each an `ATTENDEE` with
  `RSVP=TRUE`). `--start`/`--end` accept local wall-clock time
  (`2026-07-20T14:00`, `2026-07-20 14:00`) or RFC3339 with an offset
  (`2026-07-20T14:00:00+02:00`, `...Z`); `--duration` accepts ISO8601
  (`PT1H30M`) or short form (`1h30m`). The message is built as
  `multipart/mixed [ multipart/alternative(text/plain, text/html,
  text/calendar; method=REQUEST), application/ics ]` — the inline
  `text/calendar` part is the contract and the `application/ics`
  attachment is optional hardening. `ORGANIZER` is set to (and validated
  against) the sending account's primary address, since Exchange drops
  mismatched invites. The event `UID` is a collision-resistant
  `sha256(now + randomness + organizer)` hex prefix scoped to the
  sender's domain (no new dependency). The sent invite is persisted
  locally as an email `.md` with an `event:` block plus a sidecar
  `invite.ics`, so it round-trips through the receive path (#0027) and
  anchors reply reconciliation (#0030). Graph-auth accounts error clearly
  (Graph calendar send is #0036). RSVP replies, cancellations, recurring
  creation, and TUI compose integration are out of scope. Ticket #0028.
- **Receive calendar invitations (iMIP): detect, save, and parse
  `text/calendar` parts.** Incoming iMIP invites (Outlook, Google, Apple)
  were previously silently dropped by the MIME part traversal. Fetching
  now detects any `text/calendar` part (inline or `.ics` attachment, on
  both the IMAP and Graph paths), saves the raw payload as a sidecar
  `invite.ics` in the email's `_attachments/` directory (source of truth
  for `UID`/`SEQUENCE`), and parses the first `VEVENT` into a nested
  `event:` frontmatter block (`uid`, `method`, `sequence`, `summary`,
  timezone-aware `start`/`end` as RFC3339, `location`, `organizer`,
  `attendees` with per-attendee `status`, own `rsvp` status initialized
  to `needs-action`, and a human-readable `recurrence` summary for
  `RRULE`). `REQUEST`/`REPLY`/`CANCEL` methods are all detected and
  stored (semantic handling of REPLY/CANCEL is deferred). Parsing is
  best-effort: a malformed `.ics` still saves the sidecar and the email,
  just without an `event:` block. Emails without a calendar part are
  stored exactly as before. Ticket #0027.
- **TUI: edit a draft's recipients/subject with the fuzzy compose wizard
  (`c`).** In the Drafts mailbox, press `c` on a draft to reopen the
  compose wizard pre-seeded from the draft's existing `to`/`cc`/`bcc`/
  `subject` frontmatter, with the same contact fuzzy-finder used for new
  drafts. Submitting rewrites *only* those four frontmatter fields in
  place, preserving the body and every other frontmatter field, and does
  not open `$EDITOR`. Previously, changing recipients on an existing
  draft meant hand-editing the YAML frontmatter. `c` is a no-op with a
  status hint outside the Drafts mailbox, and drafts with missing/
  malformed frontmatter fail with an error status and no data loss.

### Fixed
- **Only the row under the cursor is highlighted in the TUI email list.**
  Rows toggle-selected with `v` kept a full-row background even after the
  cursor moved on, so several rows looked equally focused and it was
  ambiguous which email the next keystroke would act on. Selected rows now
  show the checked checkbox in the marker column plus the selection
  foreground color, and the background fill belongs to the cursor row alone.
- **File permissions survive a draft rewrite.** Every write that goes through
  `write_atomic` (approve, demote, mark-as-sent, recipient edits) renames a
  fresh temp file over the target, which replaced the inode and reset a draft
  the user had chmod'ed to 0600 back to the umask default. The target's mode
  is now copied onto the temp file before its content is written; newly
  created files still follow the umask.
- **The TUI cursor no longer jumps to a different email when the list changes
  underneath it.** The selection is now anchored to the selected email's
  identity (its file path) across every list rebuild: approving or demoting a
  draft, new mail arriving via background sync, batch archive/delete/move, and
  switching accounts all keep the cursor on the same email (falling back to
  the nearest surviving row when that email left the list). Previously the
  cursor was a bare positional index that every re-sort silently re-pointed,
  so keystrokes already in flight could archive or delete the wrong email.
- **`mark-approved`, `mark-draft`, and marking a draft as sent no longer
  destroy frontmatter.** These operations previously round-tripped the
  frontmatter through the typed struct, silently deleting the `date:` field
  and any unknown user fields (and adding `cc: null` noise); losing `date:`
  also made an approved draft re-sort to the bottom of the Drafts list. They
  now rewrite only the affected lines (`status:`, and for sent also
  `sent_at`/`sent_via`/`message_id`), preserving everything else byte for
  byte.
- **iMIP RSVP replies now include `DTSTART`/`DTEND`, fixing Exchange/Outlook
  rejection.** A `METHOD:REPLY` built by `mp invite accept|tentative|decline`
  previously omitted the event's start/end times. RFC 5546 marks `DTSTART`
  optional in a REPLY, but Exchange/Outlook reject one that lacks it (the
  reply is delivered as an unusable `not supported calendar message.ics` with
  "Invalid ICAL element: DTSTART"). The REPLY now echoes the source invite's
  `DTSTART` and `DTEND` (or `DURATION`) verbatim — value and parameters such
  as `TZID` or `VALUE=DATE` preserved exactly, matching what Outlook itself
  sends. If the invite genuinely carried no `DTSTART`, the reply is still
  built without one (and a warning logged) rather than failing. Ticket #0029.

### Changed
- **CLI binary renamed `email` -> `mp`.** The installed binary is now
  `mp` (`cargo install --path .`); Homebrew installs it as `mp` too. All
  `--help` text, docs, README, and website command examples use `mp`
  (e.g. `mp fetch`, `mp config show`). The user-facing name/version
  string stays `mailypoppins X.Y.Z`. The Cargo package/library remain
  named `email` internally (invisible to users). The Homebrew tap moved
  to `brew tap sylvainHellin/mailypoppins` / `brew install mailypoppins`.
  Config paths (`~/.config/email/`), the notification app name, and log
  file names are unchanged. Ticket #0022 / #0013.

### Security
- **`accept_invalid_certs` is now restricted to loopback hosts.** The
  per-account cert-validation opt-out exists for Proton Mail Bridge,
  which always listens on `127.0.0.1` with a self-signed cert. It was
  previously honoured for *any* host, so a config pointing at a remote
  server with `accept_invalid_certs = true` would silently hand
  credentials to an active man-in-the-middle. All four TLS paths (IMAP
  connect, SMTP send, config-wizard connection tests, OAuth2 SMTP test)
  now call a shared guard (`ensure_invalid_certs_allowed` in
  `src/config.rs`) that refuses with a clear error when the flag is set
  for a non-loopback host (anything other than `localhost`, `127.0.0.0/8`
  or `::1`). Loopback behavior is unchanged. There is no override: no
  documented setup needs invalid certs on a remote host, and a user who
  genuinely does can tunnel through loopback.

- **Secret files are created with mode 0600 atomically.** The encrypted
  secrets store (`secrets.enc`) and OAuth2 token caches (`tokens/*.enc`)
  were written first and chmod'd 0600 afterwards, leaving a brief window
  where umask-default (often world-readable) permissions applied. A new
  shared helper (`write_secret_file_atomic` in `src/secrets.rs`) opens
  the temp file with `create_new(true)` and `mode(0o600)` so the
  restrictive mode holds from the very first byte, then renames over the
  destination -- overwrite semantics and crash-safe atomic replacement
  are preserved, and a stale temp file from a crashed run is cleaned up
  instead of blocking the write.

- **Saved HTML email bodies now carry a restrictive Content-Security-Policy.**
  Fetched HTML companions (`.html` next to the `.md`) are opened via
  `file://` in the default browser (`b` in the TUI), so a hostile email
  could previously run scripts and load remote tracking pixels. At save
  time we now inject
  `<meta http-equiv="Content-Security-Policy" content="script-src 'none';
  connect-src 'none'; img-src data: cid: file:">` into the HTML
  (`inject_csp_meta` in `src/parse.rs`): scripts and script-initiated
  network access are blocked, and remote (http/https) images -- i.e.
  tracking pixels -- are blocked by default. `file:` stays allowed for
  images because inline `cid:` references are rewritten to local
  `file://` attachment paths at save time; with scripts and connections
  blocked there is no exfiltration channel, so local images are safe.
  Sender-supplied CSP meta tags are stripped and replaced so our policy
  always wins; injection is idempotent on re-save. Applies to newly
  fetched emails (previously saved `.html` files are unchanged). No
  config opt-out for remote images yet: the save path does not currently
  receive the global config, so plumbing it through would touch four
  call sites -- deferred until someone actually wants remote images.

  *Hardened after security review:* the initial implementation searched
  for the first `<head>`/`<html>` in a lowercased copy of the HTML.
  Two blockers: (1) a fake head hidden in a comment
  (`<!--<head>-->`) or attribute value lured the tag to a spot the
  browser never parses as head content, fully neutralizing the CSP;
  (2) byte offsets computed on `to_lowercase()` output misalign in the
  original for characters like `İ` (U+0130, 2 bytes → 3 bytes), so a
  crafted email could panic the sync on a non-char-boundary slice. The
  tag is now *prepended* at the very start of the document (after a
  leading doctype) -- the HTML parser hoists an early `<meta>` into the
  implicitly created `<head>` before any attacker bytes are parsed, so
  no search and no offset math on transformed strings. The same
  Unicode-offset fix was applied to `ensure_utf8_charset` (worst case
  there was mojibake or the same panic). Regression tests cover
  comment-fake-head, attribute-fake-head, and the `İ` expansion case.

### Infrastructure
- **CI + release pipeline (#0011).** New GitHub Actions workflows:
  `ci.yml` runs `cargo test` on every push to `main` and every PR;
  `release.yml` fires on `v*` tag pushes, creates a GitHub release with
  notes extracted from the matching CHANGELOG section, and attaches
  `mailypoppins-<target>.tar.gz` + `.sha256` artifacts for
  `aarch64-apple-darwin`, `x86_64-apple-darwin`,
  `x86_64-unknown-linux-gnu`, and a fully static
  `x86_64-unknown-linux-musl` build (via a new optional
  `vendored-openssl` cargo feature that statically links OpenSSL; not
  compiled in default builds). Release procedure documented in
  [docs/release-process.md](docs/release-process.md).
- **Homebrew tap, repo side (#0013).** Formula template
  (`packaging/homebrew/mailypoppins.rb.tmpl`) installing prebuilt
  release binaries (native macOS arm64/x86_64, static musl on Linux),
  a renderer (`scripts/update-homebrew-formula.sh`) that fills version
  and SHA-256 placeholders from published release checksums, and a
  `homebrew-tap` release job that pushes the rendered formula to
  `sylvainHellin/homebrew-email` on every tag. The job skips itself
  with a notice until the tap repo and `HOMEBREW_TAP_TOKEN` secret
  exist (one-time manual setup, see
  [docs/release-process.md](docs/release-process.md#homebrew-tap)).

### Features
- **Desktop notifications for new mail (#0009).** Opt-in via a new
  top-level `notifications = true` key in config.toml (default: off).
  While the TUI runs, a completed background quick-sync that saved
  genuinely new *inbox* emails fires one desktop notification per sync:
  "sender: subject" when exactly one email arrived, "N new emails" when
  several (natural grouping -- one notification per IDLE-triggered
  fetch, never per email). Read-flag updates, dedup, reconciliation
  moves, and non-inbox mailboxes never notify; skipped duplicates are
  filtered out by matching against the message IDs the save actually
  wrote. Zero new dependencies: shells out to `osascript` on macOS and
  `notify-send` on Linux, degrading silently when the tool is missing.
  Injection-safe by construction: subjects/senders are
  attacker-controlled, so text is passed as separate argv entries (the
  macOS path hands it to AppleScript via `on run argv`, so it never
  touches script source), control characters are stripped, length is
  capped, and a leading `-` is neutralized so text can't be parsed as a
  CLI option (`src/notify.rs`, unit-tested). `email config show` prints
  the setting; `config init` templates include the key.
- **Quick-move emails between mailboxes (`M`, #0018).** Pressing `M` in
  the email list opens a small fuzzy picker of destination mailboxes
  (type-to-filter subsequence match, arrows/Tab to navigate, Enter to
  confirm, Esc to cancel). Works on the current selection if any,
  otherwise the cursor email. The move runs server-side (IMAP
  `UID COPY` + `\Deleted` + `EXPUNGE` -- the same machinery as archive,
  so servers without the MOVE extension work and read/unread flags are
  preserved; Graph accounts use the `/move` endpoint), then the local
  `.md`/`.html`/`_attachments` files follow with the frontmatter
  `status:` updated to match the destination. On IMAP failure the local
  move is rolled back, mirroring archive semantics, and both the source
  and destination mailbox caches are invalidated by index so the
  restored email reappears even if the user switched mailboxes while
  the move was in flight. The picker excludes
  the active mailbox (moving to the same mailbox is impossible by
  construction) and local-only mailboxes like Drafts; the in-memory
  message-ID index is updated for both source and destination.
  Internally `archive_email_locally` / `archive_email_graph` are now
  thin wrappers over the generalized `move_email_locally` /
  `move_email_graph`.
- **Configurable TUI color themes.** New top-level `theme = "..."` key
  in config.toml selects a named built-in theme, helix-style. Built-ins:
  `catppuccin-mocha` (the default -- reproduces the previous hardcoded
  appearance exactly), `catppuccin-latte` (light) and `tokyo-night`
  (plus case-insensitive aliases like `catppuccin`, `latte`,
  `tokyonight`). The old raw Catppuccin palette constants in
  `src/tui/theme.rs` were replaced by a semantic `Theme` struct
  (slots like `unread`, `selection`, `border_focused`, `error`, ...)
  so themes only map meanings to colors and the renderers in
  `src/tui/ui/` never hardcode a palette. The theme is resolved once at
  TUI startup into a process-wide `OnceLock`; an unknown name falls
  back to the default and logs a warning to the activity log instead of
  failing. `email config show` prints the active theme; `config init`
  templates include the key. Website config page documents the option.
  Closes #0023.

- **Terminal-adaptive `terminal` theme.** A new built-in theme (aliases
  `transparent` / `ansi`) that follows the terminal's own palette: the
  background/foreground slots use `Color::Reset` so the terminal's
  default colors show through, and the accent/status slots use the 16
  ANSI named colors (`error` → red, `warning`/`code` → yellow,
  `success` → green, `accent` → blue, ...) so the whole TUI tracks a
  light or dark terminal theme. One deliberate exception: `surface` is
  `DarkGray` (not `Reset`) because the cursor row, status bar and code
  blocks paint over `surface` and rely on it contrasting with `bg`;
  `selection` is `White` so the cursor-row text stays legible on that
  surface. Registered in `THEME_NAMES`, the unknown-name warning list,
  the `config init` template comment and the website config page.

- **Open the log file from the TUI.** New global hotkey `Ctrl+l`
  suspends the TUI and opens the newest daily log file
  (`<data_dir>/logs/mailypoppins-YYYY-MM-DD.log`) in `$EDITOR`, using
  the same suspend/restore mechanism as draft editing. Complements the
  in-app activity log overlay (`L`) which only shows recent status
  messages -- the log file carries full debug-level detail. If no log
  file exists yet, a warning status message is shown instead. Newest
  file is picked by filename (`latest_log_file` in `src/config.rs`;
  daily-dated names make lexicographic order equal date order). Help
  overlay and website `commands.astro` updated alongside.
  Closes #0025.

- **Open config.toml from the TUI.** New global hotkey `Ctrl+e` suspends
  the TUI and opens the global config file (`~/.config/email/config.toml`)
  in `$EDITOR`, reusing the same suspend/edit/resume mechanism as draft
  editing and the `Ctrl+l` log-open. Config is read once at startup (the
  theme is an `OnceLock` by design), so there is no hot-reload: on return
  the status line notes that changes apply on restart. A missing config
  file yields a warning pointing at `email config init` rather than
  launching the editor on a nonexistent path. Help overlay and website
  `commands.astro` updated alongside.

- **Mark approved drafts back as draft.** New TUI hotkey `D` in the
  email list demotes an approved draft back to `draft` status -- the
  exact reverse of `A`. Useful when `A` was pressed by mistake or
  the draft needs another round of edits before sending. Single-email
  path is direct (no confirm, since it is non-destructive and fully
  reversible by `A`); multi-select uses the same confirm dialog
  pattern as `BatchApprove`. Status guard rejects `sent` / `inbox` /
  `archived` so we never silently rewrite a synced server email.
  CLI parity via `email mark-draft <file>`. Help overlay and website
  pages (`commands.astro`, `faq.astro`) updated alongside.
  Closes #0021.

- **Auto-fetch on TUI startup.** Each account now runs an automatic
  per-account quick sync at launch, so mail that arrived between TUI
  sessions appears without pressing `s`. New `Action::FetchAccount(idx)`
  variant performs a quick sync against a specific account using that
  account's own `imap_config` / `graph_config` / `message_id_index` /
  `mailbox_states`; the trigger lives in the `BgResult::IndexReady`
  handler in `src/tui/bg.rs`, so each account fires as soon as its own
  index lands -- a slow reconcile on one account does not block a fast
  one. Local-only accounts (no IMAP, no Graph) are skipped. Combined
  with #0002, the cold-start fetch is now the warm-state ~1-2 s path
  instead of the previous 14 s reconcile, so the user sees fresh mail
  almost immediately. Closes #0001.

### Performance
- **Search narrows incrementally per keystroke.** Appending a
  character in `/` or `\` search now retain-filters the current
  visible set instead of rescanning the full mailbox: substring
  matching is monotone under query extension, so the new match set is
  a subset of the previous one and each keystroke only tests the
  emails that still matched the previous prefix (a big win for content
  search, which lowercases whole bodies per comparison). The needle is
  lowercased once per keystroke. Backspace and query resets recompute
  from the full list, as do appends where lowercasing rewrites earlier
  characters (Greek capital sigma is context-sensitive: "ΘΕΟΣ" lowers
  to "θεος" but "ΘΕΟΣΦ" to "θεοσφ", so the extended query can match
  entries the shorter one missed) — the narrow path is taken only when
  the old lowercased query is a prefix of the new one. Unit tests
  assert narrow-equals-full equivalence, stale-index safety, and the
  final-sigma fallback.
- **Mailbox switches, account switches and search no longer deep-clone
  the email list.** Cache slots and the active list are now
  `Arc<Vec<EmailEntry>>` (P2): switching mailboxes/accounts and
  delivering a background `MailboxLoaded` result share the allocation
  (`Arc::clone`) instead of cloning every entry (each `EmailEntry`
  carries the full parsed body -- on a multi-thousand-email mailbox
  every switch previously copied megabytes). The search filter is now a
  `visible: Vec<usize>` index view over the unfiltered list instead of
  a cloned filtered `Vec`; rendering, navigation, selection and all
  actions resolve the selected email through this indirection
  (`App::selected_email` / `visible_emails`), so actions under an
  active filter still target the right underlying entry. Mutations
  (optimistic archive/delete removal, read-flag updates) go through
  `App::with_emails_mut`, which drops the cache slot's strong reference
  first so `Arc::make_mut` mutates in place in the common case and
  re-shares the updated Arc with the slot afterwards -- a deep clone
  only happens when another owner (the per-account cache mirror from
  `save_to_account`) still shares the allocation. Behavior preserved:
  cursor clamping on switch/removal, ordering, read-status display,
  empty-search shows all, optimistic list updates, and the
  `MailboxLoaded` generation guard from the previous entry. One
  deliberate fix on top: switching back to an account with a saved
  search query now reapplies the filter instead of silently showing
  the unfiltered cache. Unit tests cover the visible-index mapping,
  removal-under-filter, and Arc sharing (`src/tui/app/keys.rs`).
- **Mailbox loads no longer block the UI thread.** `load_emails`
  (walkdir + frontmatter parse of every `.md` in a mailbox, seconds on
  large mailboxes) previously ran synchronously on every cache miss:
  post-fetch reloads, editor returns, and sidebar/hotkey mailbox
  switches would all freeze the TUI. The walk now runs on a background
  thread (following the `BgResult::IndexReady` pattern) via a new
  `Action::LoadMailbox` / `BgResult::MailboxLoaded` pair; the spinner
  shows while it runs. Same-mailbox reloads keep the stale list visible
  until the fresh entries arrive (no flicker, no empty state), then swap
  it in with the cursor clamped as before. Cache-miss switches to a
  *different* mailbox (or account) show an empty list with a
  "Loading <mailbox>..." status instead of the previous mailbox's
  content. Stale results are dropped via account/mailbox index checks
  plus a generation counter (`App::mailbox_load_generation`) that is
  bumped on every request and on optimistic archive/delete list
  mutations, so an out-of-order or pre-mutation walk can never clobber a
  newer list or resurrect a removed email (guard logic + tests in
  `src/tui/bg.rs::mailbox_loaded_is_current`).
- **No-op fetches no longer invalidate caches or reload the open mailbox.**
  `SyncResult` (IMAP and Graph) now carries `touched_dirs`: the local
  mailbox directories the sync actually modified on disk (new emails
  saved, read flags updated, duplicates removed, reconciliation
  moves/removals -- a move lists both source and destination). The TUI
  quick-sync paths thread this through `BgResult::Fetch`, and the
  handler in `src/tui/bg.rs` now: skips cache invalidation and the
  UI-thread mailbox reload entirely when nothing changed (the common
  case for IDLE-triggered fetches), and invalidates only the touched
  mailboxes' caches otherwise -- reloading the open mailbox only when it
  was among them. Full sync (`BgResult::Sync`) keeps the conservative
  invalidate-everything behavior, as does the error path
  (`touched_dirs: None`). Selection/scroll preservation in
  `reload_current_mailbox` is unchanged.
- **Saving fetched emails no longer triggers a full-directory re-scan per
  new email.** `save_fetched_emails_with_known_ids` now returns the
  `(message_id, path)` of every file it writes, and `sync_mailboxes`
  updates its in-memory index directly from those paths instead of
  re-walking the whole mailbox directory and substring-matching each
  Message-ID against full file contents (previously O(new_emails ×
  files), and a Message-ID quoted in another email's body could
  false-match). The TUI search-result save path uses the returned path
  too; its duplicate-hit fallback now looks up the Message-ID in
  frontmatter only (via `scan_mailbox_message_ids`) rather than
  substring-matching whole files. Both `find_file_by_message_id*`
  helpers are deleted. The Graph sync path never had this re-scan.
- **TUI cold start is now ~instant instead of ~1.4 s black screen.**
  `AccountState::new` no longer walks every mailbox directory to build
  the in-memory `message_id_index` synchronously. The scan is extracted
  into a free function `build_message_id_index` and dispatched on a
  background thread per account from `run_loop`; results arrive via the
  new `BgResult::IndexReady` variant, which sets `acct.message_id_index`
  and clears `acct.indexing`. The status bar shows "Indexing..." with
  the existing spinner; sync/fetch actions queue via the existing
  `bg_count > 0` gate and fire automatically when the last account
  finishes. Local benchmark: per-account `AccountState::new` dropped
  from 1183 ms / 234 ms (TUM / Proton) to 13 ms / 4 ms.
  Closes #0003.
- **First quick sync after launch is now <2 s instead of ~14 s.** Persist
  per-role IMAP `MailboxState` (`uid_validity`, `uid_next`, `exists`) to
  `<account_dir>/mailbox-states.json` after every successful Fetch /
  Sync, and reload it in `AccountState::new`. This lets the cold-start
  reconcile decision in `sync_mailboxes` take the state-based skip
  branch instead of falling through to a full Message-ID scan of INBOX +
  Archive. `uid_validity` mismatch on the next SELECT still falls back
  to a full reconcile, so other-client moves / mailbox renumbering
  remain safe. Closes #0002.

### Fixed
- **Read/unread status now survives fetches and syncs reliably in both
  directions.** Three bugs conspired to make `\Seen`/`isRead` sync flaky
  (ticket #0004):
  1. *Fetches clobbered in-flight local marks.* Sync captured the server
     read flags first and applied them to local frontmatter seconds
     later, so marking an email read while a sync was running (previewing
     mail during the startup auto-fetch, for instance) was silently
     reverted to the older server snapshot. The flag-apply helpers now
     take a snapshot cutoff captured before the server read and skip any
     file modified at-or-after it (with 1 s slack for coarse filesystem
     mtimes): the newer local state wins, and its own server propagation
     -- already in flight -- converges everything on the next sync.
  2. *Webmail read changes rarely propagated to local files (IMAP).* The
     quick-sync "adaptive probe" returned early when the newest 10 UIDs
     were all known -- the common no-new-mail case -- so read/unread
     changes made in another client on anything but the 10 newest
     messages never reached the local `read:` field. Pass 1
     (headers + FLAGS, ~50 bytes/msg) now always covers the full
     quick-sync window; pass 2 (body download) is still skipped when
     nothing is new, so the latency cost is one small FETCH.
  3. *Graph accounts could never mark some emails read.* The Graph read
     sync substring-matched `read: true` against the whole file, so an
     email whose body merely quoted that string was permanently stuck
     unread locally. Both backends now share the same frontmatter-aware,
     cutoff-guarded helper (`sync_local_read_flags`).
  Regression tests cover both backends through the shared helper in
  `tests/sync_integration.rs` and `src/imap_client/sync.rs`.
- **Graph attachment filenames are now sanitized before writing to disk.**
  The Graph fetch path used the server-provided attachment name verbatim, so a malicious sender could name an attachment `../../evil` and have it written outside the `_attachments/` directory.
  The name now goes through the same `sanitize_attachment_filename` helper the IMAP path already used, which replaces path separators and control characters and caps the length.
- **New-draft skeletons no longer hard-code `attachments: []`.**
  The CLI `email new`, TUI `n`, and compose wizard skeletons wrote flow-style `attachments: []`, which deserializes to `Some(vec![])` instead of `None` and diverges from every other empty frontmatter key.
  They now emit the bare `attachments:` key, matching `to:` / `cc:` / `reply_to:`, and the CLI/TUI skeletons are deduplicated into a shared `new_draft_skeleton` helper in `src/draft.rs`.
- **Forward drafts no longer break when the source email is archived.**
  `create_forward_draft` previously canonicalised the per-mailbox
  `<inbox>/<stem>_attachments/<file>` paths into the draft frontmatter.
  As soon as the source moved (manually, or via reconcile after an
  archive on the server), the draft pointed at a path that no longer
  existed and `email send` failed with `Failed to read attachment`.
  Each fetched attachment is now also hardlinked into a per-account
  stable mirror at `<account>/attachments/<sanitized-message-id>/`
  (with a copy fallback on filesystems that disallow hardlinks).
  Forward drafts reference the stable path, which survives any
  subsequent inbox -> archive move. Pre-existing emails lazy-hydrate
  the stable dir on first forward, so the fix applies to historical
  mail without a one-shot migration. The reconcile "no longer on
  server" branch in `src/sync.rs` cleans up the stable dir alongside
  the per-mailbox copy. New helpers in `src/parse.rs`:
  `sanitize_message_id_for_path`, `stable_attachments_dir`,
  `link_or_copy`, `account_dir_for_email`. Closes
  #0006.

### Changed
- **All app data moved to a single OS-conventional data directory.**
  Mail tree, drafts, contacts cache, OAuth2 tokens, and logs now live
  under `mailypoppins_data_dir()`:
  - macOS: `~/Library/Application Support/mailypoppins/`
  - Linux (incl. WSL): `$XDG_DATA_HOME/mailypoppins/` (default `~/.local/share/mailypoppins/`)

  Layout: `accounts/<name>/{inbox,archive,sent,drafts,<extra>}/`,
  `accounts/<name>/contacts-cache.json`, `tokens/<name>.enc`, `logs/`.
  `~/.mailypoppins/` is retired entirely. Override the root with the
  `MAILYPOPPINS_DATA_DIR` env var (test seam + portable-install escape
  hatch).
- New `src/config.rs` helpers: `mailypoppins_data_dir`, `account_dir`,
  `mailbox_dir`, `drafts_dir`, `contacts_cache_path`, `tokens_dir`,
  `logs_dir`. Replace the removed `resolve_root_dir`,
  `resolve_mailbox_local_path`, `resolve_drafts_dir_from_config`,
  `resolve_dir`, `expand_path`, `log_base_dir`.
- Wizard prints the derived data-dir paths instead of asking the user to
  pick one. The Obsidian-vault workflow is preserved via a symlink hint:
  `ln -s ~/Library/Application\ Support/mailypoppins/accounts/<name> ~/notes/email/<name>`.

### Removed
- Per-account `[accounts.directories]` block (`root`, `drafts` keys).
- Per-mailbox `local = "..."` field on `[accounts.mailboxes.{inbox,archive,sent}]`
  and `[[accounts.mailboxes.extra]]`. `MailboxMapping` now carries only `server`.
- `email config migrate` subcommand (legacy single-account -> multi-account
  migrator). Per the v1.0 "no migrations" policy, configs that still use the
  old keys are rejected at parse time with a clear message instructing the
  user to re-run `email config init`.

### Breaking
- Existing configs containing `[accounts.directories]` or per-mailbox
  `local = "..."` fail to load. Run `email config init` to regenerate.
- Existing local mail trees at user-chosen roots (e.g. `~/notes/email/`)
  are no longer read or written. Re-run `email config init`, then
  `email sync` to repopulate the new data dir from the server. (Or move
  the existing tree manually into
  `<data_dir>/accounts/<name>/{inbox,archive,sent,...}/`.)
- OAuth2 token caches at `~/.mailypoppins/tokens/<account>.enc` are
  ignored. Re-run `email config oauth2-login --account <name>`.

### Added
- `dirs = "5"` dependency for cross-platform data-dir resolution.

### Fixed
- **Inbox sort key now respects hours / minutes across timezones.**
  `resolve_date` previously formatted the RFC2822 / RFC3339 timestamp
  in the sender's local offset, so two emails on the same calendar day
  sent from different timezones sorted by sender-local wallclock instead
  of by actual UTC instant -- making same-day ordering look random.
  The sort key is now normalised to UTC (`with_timezone(&chrono::Utc)`)
  before formatting; display strings stay in sender-local time so dates
  still match other clients. Regression test
  `test_resolve_date_sort_normalises_timezone` covers both branches.
  Closes #0024.
- `email config init` and `email config add-account` no longer panic with
  "Cannot start a runtime from within a runtime" when the wizard reaches
  the IMAP test, OAuth2 device-code flow, or Graph folder discovery.
  `main` is `#[tokio::main]`, so the wizard's sync code paths now drive
  nested async work via a new `config_cmd::helpers::run_async_blocking`
  helper that detects the existing runtime and spawns a fresh one in a
  dedicated OS thread (mirrors `oauth2::load_or_refresh_token_blocking`).

### Changed (previous unreleased batch)
- **Default password store switched from OS keyring to a machine-bound
  encrypted file** at `~/.config/email/secrets.enc`. Built on
  ChaCha20-Poly1305 + HKDF-SHA256 with the key derived from
  `machine-uid + getuid + app salt`. Pure Rust, zero prompts at runtime,
  identical UX on macOS, Linux, and WSL. The file is undecryptable on any
  machine other than the one that wrote it (defends against Time Machine /
  iCloud / Dropbox / accidental git commit leakage).
- OAuth2 token caches now stored encrypted at
  `~/.mailypoppins/tokens/<account>.enc` using the same crypto.
- New `email config reset-secrets` command -- wipes the secrets file and
  token caches, then walks each account prompting for re-entry. Use after
  a Time Machine restore to a new machine.
- `keyring` retained as an **opt-in backend** via
  `secrets_backend = "keyring"` in `~/.config/email/config.toml`.
- New `src/secrets.rs` module exposing `SecretsBackend` trait,
  `EncryptedFileBackend`, `KeyringBackend`, and `encrypt_blob` /
  `decrypt_blob` helpers reused by `oauth2.rs`.
- See [docs/secrets.md](docs/secrets.md) for the threat model, key
  derivation, file layout, and recovery procedure.

### Removed
- `scripts/codesign-macos.sh` and the `scripts/install.sh` wrapper. No
  longer needed -- secrets do not depend on a stable code-signing
  identity, so `cargo install --path .` is the canonical install command
  again.
- `keyring`-to-encrypted-file migration command. Per project policy ("no
  migration paths until v1.0"), users on the old keyring path re-enter
  passwords once via `email config init` or `email config set-password`.
- `windows-native` feature on the `keyring` crate. Native Windows is not
  a supported target (WSL only).

### Breaking
- After upgrading, run `email config init` (fresh setup) or
  `email config set-password <smtp|imap> --account <name>` for each
  configured account to populate `~/.config/email/secrets.enc`. Existing
  Keychain entries are ignored unless you opt into
  `secrets_backend = "keyring"` in `config.toml`.
- OAuth2 token cache file extension changed from `.json` to `.enc`. Run
  `email config oauth2-login --account <name>` to re-acquire and cache
  tokens for each OAuth2 / Graph account.

### Fixed
- **Compose-wizard and search inputs now scroll horizontally to keep the
  cursor visible (TKT-0046).** In the compose/"Edit recipients" overlay, the
  To/Cc/Bcc/Subject lines used to render from the left with no scrolling, so
  once a field grew past the field width (typically after one or two
  recipients with display names) the caret and newly typed text walked off the
  right edge — input still worked but was invisible. The active field now
  scrolls so the end of the text (where the append-only caret sits) is always
  on screen, with a leading `…` when content is hidden to the left. The same
  width-aware `visible_window` helper fixes the email-list search line, the
  server-search input, the Contacts fuzzy-search input, and the directory /
  mailbox picker inputs. Slicing is Unicode display-width-aware (umlauts and
  CJK no longer misalign or risk a panic).

## [0.8.0] - 2026-04-08

### Added
- **Contact autocomplete**: mine `from:`/`to:`/`cc:` headers from each
  account's local mail archive, filter noreply/bulk-domain noise, rank
  contacts with a tiered comparator (`sent_to` > `sent_cc` > `received`)
  and a 180-day-half-life frecency tiebreaker. Cached per account at
  `<root>/.contacts-cache.json`.
- New `email contacts` CLI subcommand tree:
  - `rebuild` (re)builds the index from local mail for one or all
    accounts.
  - `stats` shows totals and the top 10 ranked contacts for an account.
  - `search <query>` returns ranked fuzzy matches. `--parsable` emits
    tab-delimited `email\tname` lines compatible with mutt
    `query_command`, aerc `address-book-cmd`, himalaya-vim, and
    vim `completefunc` completion sources.
- **TUI compose wizard overlay** triggered by `n` (new) and `w`
  (forward), with a four-field form (`To`/`Cc`/`Bcc`/`Subject`), live
  fuzzy-matched suggestions under the focused address field, Tab
  cycling, Ctrl+g force-submit, Ctrl+u clear-field, and Esc cancel.
  Reply keys `r`/`R` stay direct-to-editor as before. Aerc-style split
  on the last comma so multi-recipient fields work naturally; accepted
  suggestions render as `"Display Name" <addr>, ` so the user can keep
  typing. Once submitted, the draft file is written with a populated
  frontmatter block and then handed off to `$EDITOR`.
- Incremental contacts-index hooks: every successful send (CLI or TUI)
  bumps the recipients' `sent_to`/`sent_cc` counters, and every sync
  merges freshly-fetched email headers into the active account's index,
  preserving historical `first_seen` dates. Both hooks are best-effort
  and no-op when no `.contacts-cache.json` exists yet.
- `scripts/install.sh` and `scripts/codesign-macos.sh` for stable macOS
  code signing during local development. After one-time setup of a
  self-signed cert (see `CONTRIBUTING.md`), the Keychain no longer
  re-prompts on every `cargo install --path .` rebuild.
- `CONTRIBUTING.md` with build instructions, the macOS keychain setup
  walkthrough, and troubleshooting notes.
- `src/contacts/` module (`types`, `filter`, `rank`, `extractor`,
  `matcher`, `cache`, `hooks`) built on `nucleo-matcher` for fuzzy
  matching and `mailparse::addrparse` for robust multi-recipient
  header parsing.
- 47 new unit tests across filter, rank, extractor, matcher, hooks,
  and the wizard recipient-field normalizer (total now 236).

### Changed
- `AGENTS.md` and project `CLAUDE.md` both now point at
  `./scripts/install.sh` as the canonical install command.
- TUI `n` key now opens the compose wizard instead of writing a
  skeleton directly. `Action::NewDraft` is kept as a dead-code
  fallback path.
- TUI `w` key now opens the wizard with the `Fwd:` subject
  pre-populated and attachments preserved through
  `create_forward_draft` before the frontmatter is patched with the
  wizard's edits.
- `cargo clippy -- -D warnings` is clean again: collapsed a nested
  `if` in `src/imap_client/sync.rs` that was already failing the lint.

### Fixed
- Creating a new email via the TUI `n` key now writes a fully populated
  frontmatter block (`to`/`cc`/`bcc`/`subject`/`from`/`date`) instead
  of an empty skeleton. Closes the "data is not added to the
  frontmatter" bug noted in `roadmap.md`.
- Wizard now strips trailing commas and whitespace from the
  `to`/`cc`/`bcc` fields before writing the draft, so contacts with
  display names that contain a comma (for example
  `"Doe, Jane" <addr>`) no longer break
  `mailparse::addrparse` and fail the subsequent send.

### Dependencies
- New: `nucleo-matcher = "0.3"`, `regex = "1"`, `serde_json = "1"` (the
  last one was already a transitive dep).
- Avoided `once_cell` as a direct dep by using `std::sync::LazyLock`
  (Rust 1.80+).

## [0.7.4] - 2026-04-05

### Added
- Mark as read / unread: persistent local tracking via `read` field in frontmatter, synced with IMAP `\Seen` flag
- Auto-mark-as-read when previewing emails (cursor moves to a new email in Inbox/Archive/Extra mailboxes)
- Manual toggle with `m` key (single email or batch selection)
- Unread indicator in email list: blue `\u{f444}` dot for unread, bold text for unread, dimmed text for read
- Unread count shown in status bar (e.g. "3 unread")
- IMAP fetch now captures FLAGS alongside body (`BODY.PEEK[] FLAGS`), preserving server-side read status
- Bidirectional read status sync: server `\Seen` flag synced to local `read:` frontmatter on each fetch
- `mark_read_on_server()` / `mark_unread_on_server()` IMAP operations
- `update_read_status_locally()` for frontmatter file updates
- `sync_local_read_flags()` updates existing local emails' read status from server during fetch/sync
- 16 new tests for read/unread functionality (types, ops, sync, frontmatter)

### Changed
- Existing emails without `read:` field default to unread (backward compatible)
- Optimistic updates: local state updates immediately, server follows async with rollback on failure
- Pass 1 of two-pass fetch now also retrieves FLAGS, enabling read status sync for existing emails

## [0.7.3] - 2026-04-04

### Changed
- Deduplicated message-ID scanning: canonical `scan_mailbox_message_ids` in `parse.rs`, both `scan_existing_message_ids` and `scan_local_message_ids` delegate to it
- Replaced manual `format!()` YAML construction in `save_fetched_emails` with `SaveFrontmatter` struct + `serde_yaml` for correct special-character quoting
- Extracted shared `collapse_hyphens` helper to `types.rs`, used by all three slugify functions
- Email validation in `validate_draft` now uses `lettre::message::Mailbox` (RFC 5321) instead of naive `contains('@')` check
- Added `#[derive(Default)]` to `FetchCriteria` for cleaner construction

### Added
- 28 new tests for `imap_client` submodules (search.rs: 22, fetch.rs: 6), restoring coverage lost during module split
- `SaveFrontmatter` struct in `types.rs` for type-safe frontmatter serialization
- `collapse_hyphens` helper in `types.rs`

### Fixed
- Sync now uses cross-directory dedup: emails already stored in any local mailbox
  directory (e.g. Archive) are skipped when fetching from other mailboxes (e.g. INBOX).
  This prevents re-downloading archived emails if they still exist on the server's INBOX.
- Special characters in email subjects/senders no longer break frontmatter YAML
- Added diagnostic logging to server search: logs which IMAP mailbox each query targets,
  how many results each mailbox returns, and where search results are saved on disk.

## [0.7.2] - 2026-04-04

### Changed
- Refactored large TUI and IMAP modules into focused submodules:
  - `src/tui/app.rs` (1863 lines) -> `src/tui/app/` with `mod.rs` (506), `types.rs` (616), `keys.rs` (824)
  - `src/tui/ui.rs` (1634 lines) -> `src/tui/ui/` with 8 submodules (sidebar, list, headers, preview, status, overlays, search, util)
  - `src/tui/mod.rs` (1304 lines) -> split into `mod.rs` (118), `actions.rs` (678), `bg.rs` (165), `helpers.rs` (367)
  - `src/imap_client.rs` (1530 lines) -> `src/imap_client/` with 6 submodules (fetch, sync, search, watch, ops, batch)
- No file exceeds 824 lines. Zero behavior change.

## [0.7.1] - 2026-04-04

### Added
- Testing infrastructure: 139 tests (110 unit + 29 integration), all offline, <0.5s
- Unit tests for: `parse.rs`, `types.rs`, `send.rs`, `draft.rs`, `config.rs`, `imap_client.rs`, `sync.rs`, `tui/app/types.rs`
- Integration tests: `tests/draft_integration.rs`, `tests/sync_integration.rs`, `tests/save_emails_integration.rs`
- Snapshot tests for `markdown_to_html` via `insta`
- Dev-dependencies: `tempfile`, `insta`

## [0.7.0] - 2026-04-04

### Added
- Proton Mail Bridge support via IMAP STARTTLS and self-signed certificate acceptance
- `accept_invalid_certs` config option for SMTP and IMAP (for Proton Bridge and other self-signed setups)
- IMAP STARTTLS connection mode for non-993 ports (automatic, port-based heuristic)
- Proton Bridge preset in `email config init` wizard (pre-fills localhost:1143/1025 with cert bypass)
- Multi-account support: N email accounts with independent IMAP/SMTP/directories/signatures
- New config format using `[[accounts]]` array in `config.toml`
- Per-account keyring namespacing (`smtp-password-{name}`, `imap-password-{name}`)
- Account switching in TUI: backtick cycles, Ctrl+1-9 for direct jump
- Account selector in status bar with unseen-mail indicators
- Per-account IMAP watchers (all accounts watched simultaneously)
- `--account` / `-A` CLI flag to target a specific account
- `email config migrate` command to convert old single-account config
- `email config add-account` command to add accounts to existing config
- Per-account sidebar titles

### Changed
- Config model: `[smtp]`/`[imap]`/`[directories]`/`[mailboxes]`/`[signatures]` are now nested under `[[accounts]]`
- `default_from` moved from `[smtp]` to `[[accounts]]`
- Status bar simplified: account labels + `? help` replace verbose hotkey hints
- `config set-password` now takes `--account` flag

## [0.6.0] - 2026-03-30

### Added
- Server-side search across all mailboxes
- Background task status panel
- Open HTML version of email in browser
- Open attachments from the TUI (`o`)
- Help overlay with scrolling (`j`/`k`, `d`/`u`, `gg`/`G`) and filtering (`/`)
- Forward emails with attachments
- Batch operations via email selection (delete/archive)
- Paperclip icon for emails with attachments

### Changed
- Performance: shared IMAP connection, skip re-downloading existing emails
- Switched to async-imap
- Streamlined fetch/sync (removed reconcile step)
- Optimistic archive/delete (local state updates immediately)

### Fixed
- Fetching emails no longer marks them as read on the server
- HTML parser charset handling
- Date display in search mode
- UTF-8 character boundary parsing bug

## [0.5.0] - 2026-03-08

### Added
- Full TUI interface (major refactor from CLI-only)

## [0.4.0] - 2026-03-01

### Added
- Case-insensitive mailbox matching (consistent with IMAP)
- Fetching from different mailboxes saves to correct directory

## [0.3.1] - 2026-02-26

### Changed
- Complete refactor into modular components

## [0.3.0] - 2026-02-22

### Added
- Sync sent folder
- Save original `.html` alongside `.md` for received emails, reinject in replies
- Archive and delete commands
- `--yes` flag for non-interactive send
- Watch command (IMAP IDLE)

### Fixed
- UTF-8 string truncation bug

## [0.2.0] - 2026-01-31

### Added
- Copy path of selected file
- Color highlighting in browse view
- Logging and individual send status tracking

## [0.1.0] - 2026-01-16

### Added
- Initial release
- Markdown drafts with YAML frontmatter
- SMTP sending with HTML conversion
- IMAP email fetching
- Mailbox listing
- Signature support
