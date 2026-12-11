use mailypoppins::config::*;
use mailypoppins::config_cmd::*;
use mailypoppins::selector::Namespace;
use mailypoppins::types::*;

use anyhow::{anyhow, bail, Context, Result};
use clap::builder::TypedValueParser;
use clap::{Parser, Subcommand};
use colored::*;
use log::{error, info, warn};
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "mailypoppins")]
#[command(
    about = "A terminal email client: Markdown drafts on disk, received mail in a local store"
)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Commands>,

    /// Draft selector to preview (dry-run mode)
    #[arg(value_name = "SELECTOR")]
    selector: Option<String>,

    /// Account to use
    //
    // Global, because `mp -A proton contacts search` before the subcommand is
    // how it is written. The commands it means nothing for shadow it with a
    // hidden [`NoAccount`] and refuse it ([`refuse_account_where_meaningless`]).
    #[arg(short = 'A', long, global = true)]
    account: Option<String>,

    /// Profile to run on, with its own config, data and daemon (default: $MAILYPOPPINS_PROFILE, else the default profile)
    //
    // Read by `main` before anything resolves a path and turned into
    // `MAILYPOPPINS_PROFILE`, which every process this one spawns inherits
    // (PERSO-176, `mp_core::profile`).
    #[arg(long, global = true, value_name = "NAME")]
    profile: Option<String>,
}

/// The signature a draft writer splices into the new draft: `-s/--signature`
/// and `--no-signature`, on the three commands that write one (`mp draft new`,
/// `mp draft reply`, `mp draft forward`); `mp event create` takes its own pair
/// for an invitation by mail ([`ByMailFlags`]), which has no draft body to
/// carry one.
#[derive(clap::Args, Clone, Debug, Default)]
struct SignatureFlags {
    /// Signature to use (overrides config default)
    #[arg(short, long)]
    signature: Option<String>,

    /// Skip signature entirely
    #[arg(long)]
    no_signature: bool,
}

/// `--body-file` of the commands that create a draft: the text goes in at
/// creation, above the signature (and the quote of a reply or a forward),
/// where a person would type it.
#[derive(clap::Args, Clone, Debug, Default)]
struct BodyFileFlag {
    /// The draft's text, read from a file (- for stdin), above the signature
    #[arg(long, value_name = "PATH")]
    body_file: Option<std::path::PathBuf>,
}

impl BodyFileFlag {
    /// The `body` parameter of the `draft.*` writers, `{}` without the flag.
    /// Read once, before any call: stdin cannot be read a second time when a
    /// miss fetches the message and asks the daemon again.
    fn read(&self) -> Result<serde_json::Value> {
        Ok(match &self.body_file {
            Some(path) => serde_json::json!({"body": read_text_file(path, "the draft's body")?}),
            None => serde_json::json!({}),
        })
    }
}

/// The global `-A` shadowed on a command that names no account, hidden from
/// its help and refused by [`refuse_account_where_meaningless`], so
/// `mp daemon status -A work` is an error rather than an account nobody reads.
///
/// It shares the id `account` with the global flag, which is what makes clap
/// skip propagating the global one here, and what carries a value written
/// after the subcommand up into [`Cli::account`].
#[derive(clap::Args, Clone, Debug, Default)]
struct NoAccount {
    #[arg(
        short = 'A',
        long = "account",
        id = "account",
        value_name = "ACCOUNT",
        global = true,
        hide = true
    )]
    account: Option<String>,
}

/// The long help for `mp mail search`: one grammar, every backend, with examples.
const SEARCH_LONG_ABOUT: &str = "\
Search emails with one grammar that every backend speaks.

Fields (combine freely, implicit AND between them):
  from:  to:  cc:  subject:  body:  filename:   match a field
  has:attachment                                 only mail with an attachment
  before:YYYY-MM-DD  after:YYYY-MM-DD             a date range (since: aliases after:)
  in:MAILBOX                                      scope to one mailbox
  message-id:<id>                                 exact Message-ID lookup

Operators:
  \"a phrase\"        a quoted phrase is one term
  a OR b            either term
  (a OR b)          a parenthesised OR group, AND-ed with the rest

Examples:
  mp mail search 'from:boss@corp.com (invoice OR receipt) has:attachment'
  mp mail search --from boss@corp.com --has-attachment 'invoice OR receipt'
  mp mail search 'subject:\"quarterly report\" after:2026-01-01 before:2026-07-01'
  mp mail search --local 'from:ada ledger'

Backend honesty: on Gmail and Exchange every term runs server-side. On plain
IMAP has:attachment has no server key, so it is answered from the local store
(synced mail only): the run warns on stderr, the result header on stdout says
\"local store only: has:attachment\", and --json sets coverage to \"local\" with
the term in local_terms. filename: is Gmail/Exchange/--local only. A mailbox
whose server cannot search non-ASCII text (BADCHARSET) is searched in the local
store instead, named the same way with the reason, and in --json's
local_mailboxes.

The daemon runs a server search, the same one the TUI and the desktop app run:
each mailbox is asked for its newest --limit matches (its oldest under
--sort oldest), those are merged in that order and cut to --limit, and only the
survivors are downloaded. A mailbox the server refuses does not stop the
others; a \"Search in <mailbox> failed\" line on stderr follows the results.
When every mailbox refuses, the search fails naming them and why (exit 1).

Order: hits are listed newest first unless --sort says otherwise, in --local
and server searches alike. --sort relevance ranks --local hits best match
first (newest first among equals); a mail server gives no score, so a server
search lists them newest first.";

#[derive(Subcommand)]
enum Commands {
    /// Write, check, approve and send drafts
    Draft {
        #[command(subcommand)]
        action: DraftAction,
    },
    /// Inspect and unblock the durable send queue
    Outbox {
        #[command(subcommand)]
        action: OutboxAction,
    },
    /// Read, search, export, file and delete received mail
    Mail {
        #[command(subcommand)]
        action: MailAction,
    },
    /// Open or save a received email's attachments
    Attachment {
        #[command(subcommand)]
        action: AttachmentAction,
    },
    /// Leave notes on mail for a coding agent, and send them to it as one prompt
    #[command(after_help = "\
A note is a short instruction on a received email or a draft, or on nothing
for a new email. The daemon keeps every note, and its batch prompt tells an
agent to read each mail with mp, carry the note out, and close it with
`mp notes done`; the agent never sends or approves anything. A preset is a
letter from `mp notes presets` ([notes] presets in config.toml), and a note
has a preset, a text, or both. Setting a note on a mail that has one replaces
it and opens it again. A note whose mail is gone stays, marked orphaned, until
it is cleared.

Examples:
  mp notes add mp://tum/inbox/abc@tum.de --preset r --text \"Yes, Thursday works\"
  mp notes add inbox/abc@tum.de inbox/def@tum.de --preset s
  mp -A tum notes new --text \"Ask Ada whether the review moves to Friday\"
  mp notes export --handoff > /tmp/notes.md
  mp notes send
  mp notes done mp://tum/inbox/abc@tum.de --result \"Drafted the reply\"
  mp notes clear --done")]
    Notes {
        #[command(subcommand)]
        action: NotesAction,
    },
    /// The account's folders on the server
    Mailbox {
        #[command(subcommand)]
        action: MailboxAction,
    },
    /// Sync mailboxes from the server into the local store
    Sync {
        /// Max messages per mailbox, newest first
        #[arg(
            short = 'n',
            long,
            default_value_t = mailypoppins::daemon::runtime::account::QUICK_TICK_LIMIT,
            conflicts_with = "full"
        )]
        limit: usize,
        /// Sync every message of each mailbox instead of the newest --limit
        /// (the full sync of the TUI and the desktop app)
        #[arg(long)]
        full: bool,
        /// Mailboxes to sync, by role, label or server name; any folder the
        /// server lists is accepted (default: every folder the account syncs)
        #[arg(long)]
        mailbox: Option<Vec<String>>,
        /// Show what would be ingested without writing anything
        #[arg(long)]
        dry_run: bool,
        /// Sync every configured account (failures are named at the end;
        /// exit code 1 if any account failed)
        //
        // Conflicts with `-A/--account`: the two answer the same question, and
        // silently ignoring the selector is how a cron line ends up syncing
        // accounts it never named. A second doc-comment paragraph would turn
        // this into clap's long help and reformat the whole subcommand's
        // `--help`, so the rationale stays a plain comment.
        #[arg(long, conflicts_with = "account")]
        all_accounts: bool,
    },
    /// Watch a mailbox for changes using IMAP IDLE
    Watch {
        /// Mailbox to watch
        #[arg(long, default_value = "INBOX")]
        mailbox: String,
        /// Timeout in seconds (exits with code 2 on timeout)
        #[arg(long)]
        timeout: Option<u64>,
    },
    /// Block senders: move their mail from every Inbox to Junk, now and as it arrives
    Block {
        #[command(subcommand)]
        action: BlockAction,
    },
    /// The calendar: list, view, show and hide calendars, free/busy, reminders, rebuild
    Calendar {
        #[command(subcommand)]
        action: CalendarAction,
    },
    /// One calendar event: create, change, cancel, delete, show or answer it
    #[command(after_help = "\
Examples:
  mp event create -A evoqs --summary \"Project review\" --start 2026-11-18T14:00 --duration 1h --to ada@example.com --teams
  mp event create -A evoqs --summary Away --start 2026-12-24 --end 2026-12-31 --no-reminder
  mp event show AAMkADev2 -A evoqs
  mp event respond AAMkADev2 accept --comment \"See you there\" -A evoqs
  mp event respond imip:42 decline -A perso")]
    Event {
        #[command(subcommand)]
        action: EventAction,
    },
    /// Inspect the configured accounts
    Account {
        #[command(subcommand)]
        action: AccountAction,
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Manage configuration
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// Manage the signatures drafts carry, and each account's default
    #[command(after_help = "\
A signature is one Markdown file the daemon keeps under the configuration
directory; `mp draft new -s <name>` and the TUI's and the desktop app's compose
dialogs splice it into a draft. The default is per account: `-A` names the
account, the first configured one otherwise.

Examples:
  mp signature list
  mp signature new work && mp signature edit work
  mp -A tum signature default work")]
    Signature {
        #[command(subcommand)]
        action: SignatureAction,
    },
    /// Contact index operations
    #[command(after_help = "\
The index is a cache per account, `contacts-cache.json` in the account's data
directory, ranked from the From, To, Cc and Bcc headers of the stored mail.
Every sync and every send folds the mail it saw into it. The first search or
stats of an account builds it before answering, and rebuilds it first when
another mp version's extractor built it, so a reinstall never keeps an index
the current rules would not produce; the CLI, the TUI and the desktop app
read it the same way. `mp contacts rebuild` rebuilds it on demand.")]
    Contacts {
        #[command(subcommand)]
        action: ContactsAction,
    },
    /// Inspect, dry-run and replay the mail hooks of `[[accounts.hooks]]`
    #[command(after_help = "\
The daemon runs a hook's command once for every message that arrives after
the hook was first seen and passes its `match` table. See
docs/daemon-operations.md for the configuration and the JSON on stdin.

Examples:
  mp hooks list
  mp hooks test pi-remote 'mp://assistant/inbox/abc@example.com'
  mp hooks replay pi-remote 'mp://assistant/inbox/abc@example.com'")]
    Hooks {
        #[command(subcommand)]
        action: HooksAction,
    },
    /// Manage the local mailypoppins daemon (run, start, status, stop, restart)
    Daemon {
        #[command(subcommand)]
        action: mailypoppins::daemon::lifecycle::DaemonAction,
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Print a shell completion script (eval or save under the shell's completion dir)
    #[command(after_help = "\
Examples:
  mp completions zsh > \"${fpath[1]}/_mp\"
  eval \"$(mp completions bash)\"")]
    Completions {
        /// Shell to generate the script for
        #[arg(value_enum)]
        shell: clap_complete::Shell,
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Store garbage collection, the file-era cutover, and the mailbox and key dumps
    Util {
        #[command(subcommand)]
        action: UtilAction,
    },
}

/// `mp draft <action>`: the drafts on disk, from creation to sending, and the
/// drafts-mirror conflict a sync left (PERSO-395).
#[derive(Subcommand)]
enum DraftAction {
    /// Create a new email draft from template and print its selector
    New {
        /// Name for the new draft file
        name: String,
        /// A recipient (repeatable)
        #[arg(long = "to", value_name = "ADDR")]
        to: Vec<String>,
        /// A Cc recipient (repeatable)
        #[arg(long = "cc", value_name = "ADDR")]
        cc: Vec<String>,
        /// The subject
        #[arg(long, value_name = "TEXT")]
        subject: Option<String>,
        #[command(flatten)]
        body: BodyFileFlag,
        #[command(flatten)]
        signature: SignatureFlags,
    },
    /// Create a reply draft from a received email
    Reply {
        /// Received selector: mp://<account>/<mailbox>/<message-id>,
        /// <mailbox>/<message-id> or <message-id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// Reply to all recipients
        #[arg(long)]
        all: bool,
        /// Mailbox to resolve the selector in
        #[arg(long)]
        mailbox: Option<String>,
        #[command(flatten)]
        body: BodyFileFlag,
        #[command(flatten)]
        signature: SignatureFlags,
    },
    /// Forward an email to new recipients
    Forward {
        /// Received selector: mp://<account>/<mailbox>/<message-id>,
        /// <mailbox>/<message-id> or <message-id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// Mailbox to resolve the selector in
        #[arg(long)]
        mailbox: Option<String>,
        /// Attach the original as an .eml (message/rfc822) instead of its attachments
        #[arg(long)]
        as_attachment: bool,
        #[command(flatten)]
        body: BodyFileFlag,
        #[command(flatten)]
        signature: SignatureFlags,
    },
    /// Open a draft in your editor
    #[command(
        after_help = "The editor is the first of $VISUAL and $EDITOR naming a terminal editor, else the first one set."
    )]
    Edit {
        /// Draft selector: mp://<account>/drafts/<id>, drafts/<id> or <id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
    },
    /// List the account's drafts from the drafts index
    List {
        /// Only list drafts with this status
        #[arg(long, value_name = "STATUS")]
        status: Option<DraftStatusFilter>,
        /// Print the listing as JSON on stdout (warnings stay on stderr)
        #[arg(long)]
        json: bool,
    },
    /// Print the filesystem path of a draft
    //
    // The only selector-to-path edge, the handle external editors and agents use.
    Path {
        /// Draft selector: mp://<account>/drafts/<id>, drafts/<id> or <id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
    },
    /// Validate a draft's frontmatter (default: every draft of the account)
    Validate {
        /// Draft selector: mp://<account>/drafts/<id>, drafts/<id> or <id>
        #[arg(value_name = "SELECTOR")]
        selector: Option<String>,
    },
    /// Delete local drafts, or with --sent every sent draft of the account
    Delete {
        /// Draft selectors, one or more: mp://<account>/drafts/<id>, drafts/<id> or <id>; omit with --sent
        #[arg(value_name = "SELECTOR", required_unless_present = "sent")]
        selectors: Vec<String>,
        /// Delete an approved draft (a queued send) anyway
        #[arg(long)]
        force: bool,
        /// Clear every sent draft of the account (takes no selector)
        #[arg(long, conflicts_with_all = ["selectors", "force"])]
        sent: bool,
    },
    /// Mark a draft as approved
    Approve {
        /// Draft selector: mp://<account>/drafts/<id>, drafts/<id> or <id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
    },
    /// Demote an approved draft back to `draft` status (reverse of `mp draft approve`)
    Unapprove {
        /// Draft selector: mp://<account>/drafts/<id>, drafts/<id> or <id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
    },
    /// Send a single approved email (a calendar invitation is `mp event create`)
    Send {
        /// Draft selector: mp://<account>/drafts/<id>, drafts/<id> or <id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// Skip confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Send every approved draft of the account
    SendApproved {
        /// Send the approved drafts of every configured account
        #[arg(long, conflicts_with = "account")]
        all_accounts: bool,
        /// Skip confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Keep one text of a drafts-mirror conflict and retire the other
    Resolve {
        /// The conflict copy, or its draft when it has exactly one: mp://<account>/drafts/<id>, drafts/<id> or <id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// The text that stays: local (the conflict copy) or server (the draft)
        #[arg(long, value_enum)]
        keep: KeepSide,
    },
}

/// `mp mail <action>`: received mail, read from the local store and filed on
/// the server.
#[derive(Subcommand)]
enum MailAction {
    /// List received messages from the local store (offline)
    List {
        /// Mailbox to list (role, slug or sidebar label).
        /// Default: every mailbox of the account, grouped.
        #[arg(long)]
        mailbox: Option<String>,
        /// Max messages per mailbox listed
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// Emit one JSON object {account, mailboxes: [{mailbox, label, total,
        /// shown}], messages: [...]} on stdout; each message carries selector
        /// (ending in /<uid> for one of two copies its mailbox holds), mailbox,
        /// message_id, from, to, cc, subject, date (ISO 8601, UTC),
        /// date_header, flags, has_attachments, invite
        #[arg(long)]
        json: bool,
    },
    /// Print one received message from the local store, fetched first if missing
    Show {
        /// Received selector: mp://<account>/<mailbox>/<message-id>,
        /// <mailbox>/<message-id> or <message-id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// Mailbox to resolve the selector in
        #[arg(long)]
        mailbox: Option<String>,
        /// Emit one JSON object (headers, attachments and body) instead
        #[arg(long)]
        json: bool,
    },
    /// Search emails on the mail server (IMAP or Exchange), or locally with --local
    #[command(long_about = SEARCH_LONG_ABOUT)]
    Search {
        /// Search query. One grammar for every backend: fields from: to: cc:
        /// subject: body: filename:, the flag has:attachment, dates
        /// before:YYYY-MM-DD / after:YYYY-MM-DD (since: aliases after:),
        /// quoted "phrases", OR and (a OR b) groups, plus in: and message-id:.
        /// Combine with the flags below; they build the same query.
        #[arg(default_value = "")]
        query: String,
        /// Mailbox to search: by role, label or server name, any folder the
        /// server lists (default: every folder the account syncs, and on
        /// Exchange every folder; --local: every mailbox the store holds)
        #[arg(long)]
        mailbox: Option<String>,
        /// Match the sender (from:)
        #[arg(long)]
        from: Option<String>,
        /// Match a recipient (to:)
        #[arg(long)]
        to: Option<String>,
        /// Match a Cc recipient (cc:)
        #[arg(long)]
        cc: Option<String>,
        /// Match the subject (subject:)
        #[arg(long)]
        subject: Option<String>,
        /// Match the body (body:)
        #[arg(long)]
        body: Option<String>,
        /// Match an attachment filename (Gmail/Exchange/--local only)
        #[arg(long)]
        filename: Option<String>,
        /// Only mail carrying an attachment (has:attachment)
        #[arg(long)]
        has_attachment: bool,
        /// On or after this date, YYYY-MM-DD (after:)
        #[arg(long)]
        after: Option<String>,
        /// Strictly before this date, YYYY-MM-DD (before:)
        #[arg(long)]
        before: Option<String>,
        /// Max results across every searched mailbox, the first in --sort
        /// order winning wherever they sit; a server search cut by it ends
        /// with a "raise -n" line. Exchange stops a search at 1000 results
        /// per mailbox, which a line says instead
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
        /// Order of the hits: newest or oldest by date, or relevance (best
        /// match first under --local; a server search has no score and lists
        /// newest first)
        #[arg(
            long,
            value_name = "ORDER",
            default_value = "newest",
            value_parser = clap::builder::PossibleValuesParser::new(["newest", "oldest", "relevance"])
                .map(|order| order.parse::<mp_protocol::listing::SearchOrder>().expect("a listed order")),
        )]
        sort: mp_protocol::listing::SearchOrder,
        /// Show full body instead of preview
        #[arg(long)]
        full: bool,
        /// Search the local store's full-text index instead of the server
        /// (offline, covers every synced mailbox at once; a term of three
        /// characters or more matches any part of a word, whatever the case)
        #[arg(long)]
        local: bool,
        /// Emit one JSON object {account, query, source: local|server,
        /// coverage: server|local, local_terms: [...], local_mailboxes:
        /// [{mailbox, reason}], truncated: bool, messages: [...]} on stdout,
        /// messages as in `mp mail list --json` plus body (--full) or
        /// preview (server hit); coverage is local when the store answered
        /// any term, which local_terms names, or searched a mailbox the server
        /// could not, which local_mailboxes names with why (both empty under
        /// --local, where the store answered the whole query);
        /// truncated is true when more matched than --limit let through;
        /// warnings stay on stderr
        #[arg(long)]
        json: bool,
    },
    /// Write a received email's raw RFC 822 message to <date>_<subject>.eml
    Export {
        /// Received selector: mp://<account>/<mailbox>/<message-id>,
        /// <mailbox>/<message-id> or <message-id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// Output directory (default: current directory)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Mailbox to resolve the selector in
        #[arg(long)]
        mailbox: Option<String>,
    },
    /// Archive received emails (server + local)
    Archive {
        /// Received selectors, one or more: mp://<account>/<mailbox>/<message-id>[/<uid>]
        #[arg(value_name = "SELECTOR", required = true)]
        selectors: Vec<String>,
        /// Mailbox to resolve the selectors in
        #[arg(long)]
        mailbox: Option<String>,
    },
    /// Move received emails to another mailbox (server + local)
    Move {
        /// Received selectors, one or more: mp://<account>/<mailbox>/<message-id>[/<uid>]
        #[arg(value_name = "SELECTOR", required = true)]
        selectors: Vec<String>,
        /// Destination mailbox: role, slug or label (inbox, Junk, archive, ...)
        #[arg(value_name = "MAILBOX")]
        destination: String,
        /// Mailbox to resolve the selectors in
        #[arg(long)]
        mailbox: Option<String>,
    },
    /// Delete received emails (server + local)
    Delete {
        /// Received selectors, one or more: mp://<account>/<mailbox>/<message-id>[/<uid>]
        #[arg(value_name = "SELECTOR", required = true)]
        selectors: Vec<String>,
        /// Mailbox to resolve the selectors in
        #[arg(long)]
        mailbox: Option<String>,
    },
}

/// `mp attachment <action>`: a received email's attachments.
#[derive(Subcommand)]
enum AttachmentAction {
    /// Open a received email's attachment in the default application
    Open {
        /// Received selector: mp://<account>/<mailbox>/<message-id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// Mailbox to resolve the selector in
        #[arg(long)]
        mailbox: Option<String>,
    },
    /// Save a received email's attachment(s) to a directory
    Save {
        /// Received selector: mp://<account>/<mailbox>/<message-id>
        #[arg(value_name = "SELECTOR")]
        selector: String,
        /// Output directory (default: current directory)
        #[arg(short, long)]
        output: Option<PathBuf>,
        /// Mailbox to resolve the selector in
        #[arg(long)]
        mailbox: Option<String>,
    },
}

/// `mp mailbox <action>`: the account's folders on the server.
#[derive(Subcommand)]
enum MailboxAction {
    /// List every folder on the server with its sync policy and role
    ///
    /// The policy is how the daemon keeps the folder: sync, status-only or
    /// ignore; an ignored folder says why.
    List {
        /// Print the listing as JSON on stdout
        #[arg(long)]
        json: bool,
    },
}

/// `mp block add <action>`: the one block list the daemon keeps for every account
/// (PERSO-261).
#[derive(Subcommand)]
enum BlockAction {
    /// Block a sender: move its mail from every Inbox to Junk, now and as it arrives
    #[command(after_help = "\
The daemon keeps one block list for every account. A sender is a full address
or a domain written @example.com, which leaves its subdomains out, matched
against the From address in any case. Blocking moves the sender's mail in each
account's Inbox to that account's Junk folder, on the server too, and after
every sync the daemon moves what arrived from a blocked sender since. A message
moved back to the Inbox stays there. An account with no Junk folder keeps the
mail, and the command says so. Nothing is set on the server, so mail moves only
while the daemon runs. An account's own address (its default_from) and its
domain are refused, since blocking them would move your own mail to Junk.

Examples:
  mp block add offers@shop.example
  mp block add @spam.example
  mp block add @spam.example --keep-existing")]
    Add {
        /// A full address (spam@example.com) or a domain (@example.com)
        #[arg(value_name = "ADDRESS")]
        address: String,
        /// Leave the sender's mail already in the Inbox; only new mail moves
        #[arg(long)]
        keep_existing: bool,
        /// Emit the daemon's answer as one JSON object {entry, added, entries,
        /// moved: [{account, mailbox, count}], skipped: [{account, reason}]}
        #[arg(long)]
        json: bool,
    },
    /// Remove a sender from the block list; nothing moves back from Junk
    Remove {
        /// The address or @domain as it was blocked, in any case
        #[arg(value_name = "ADDRESS")]
        address: String,
        /// Emit the daemon's answer as one JSON object {entry, removed, entries}
        #[arg(long)]
        json: bool,
    },
    /// List the blocked senders
    List {
        /// Emit one JSON object {entries}
        #[arg(long)]
        json: bool,
    },
}

/// `mp util <action>`: maintenance and diagnostics. `gc` is the retention
/// garbage collector (#0060), the sweep that also runs automatically after
/// every sync.
#[derive(Subcommand)]
enum UtilAction {
    /// Run the retention sweep now: evict cached blobs over the disk cap.
    ///
    /// The first over-cap run only warns and records a marker; run it again to
    /// evict. `--dry-run` prints what would go without touching anything. A run
    /// that would reclaim more than half the store's blob bytes is refused
    /// without `--force`. An evicted body comes back when its message is
    /// opened.
    Gc {
        /// Print what would be evicted and stop; change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Evict even when the plan would reclaim more than half the store.
        #[arg(long)]
        force: bool,
        /// Sweep every configured account rather than just the default / `-A`.
        #[arg(long, conflicts_with = "account")]
        all_accounts: bool,
    },
    /// Report what is left of the file-era `.md` tree, and import its drafts.
    ///
    /// Assigns an `id:` frontmatter field to any draft that has none, so a
    /// file-era draft becomes addressable by selector, then names the
    /// file-era mailbox directories nothing reads any more and prints the
    /// command that removes them. It deletes nothing itself. `--dry-run`
    /// writes not even the `id:` field. Covers every configured account
    /// unless `-A` names one.
    Cutover {
        /// Report only; write nothing at all
        #[arg(long)]
        dry_run: bool,
    },
    /// Dump message envelopes from the local message store as NDJSON.
    ///
    /// Offline: reads the local store only, never the network. One compact
    /// JSON object per line, with the fields account, mailbox, message_id,
    /// from, to, cc, subject, date_sort, flags, attachments (name + size) and
    /// invite. No filesystem paths appear in the output.
    ///
    /// Records are sorted by account, mailbox, date_sort, message_id and
    /// subject (the message's uid breaks remaining ties without being
    /// emitted), so two runs over an unchanged store are byte-identical.
    ///
    /// Dumps every configured account by default; `-A/--account` restricts it
    /// to one, `--mailbox` to the named mailboxes.
    DumpMailbox {
        /// Emit newline-delimited JSON. Currently the only output format, and
        /// required, so a later default cannot silently change this one.
        #[arg(long, required = true)]
        json: bool,
        /// Mailbox to dump (role, slug or sidebar label; repeatable).
        /// Default: every mailbox of every selected account.
        #[arg(long)]
        mailbox: Option<Vec<String>>,
    },
    /// Dump the TUI key bindings, as Markdown or JSON
    ///
    /// Read from the single KEYMAP source of truth. Markdown by default; `--json` emits the section-grouped shape the
    /// website consumes. Regenerate the site data with:
    /// `mp util dump-keys --json > website/src/data/tui-keys.json`
    /// (see scripts/regen-website-keys.sh).
    DumpKeys {
        /// Emit JSON grouped by section instead of Markdown.
        #[arg(long)]
        json: bool,
        #[command(flatten)]
        no_account: NoAccount,
    },
}

/// `mp account <action>`: what a client may ask about the accounts themselves.
#[derive(Clone, Debug, Subcommand)]
enum AccountAction {
    /// List the configured accounts, their backend and their state
    List {
        /// Answer from the daemon's `account.list` instead of in process.
        ///
        /// The parity oracle of P2-U11: `mp account list` reads the
        /// configuration and probes each store read-only in this process, and
        /// the flag asks the daemon the same question, so the two outputs can
        /// be compared byte for byte. It never falls back: with no daemon to
        /// reach it exits 4. Hidden, and scoped to the one command that reads
        /// it, since every other command reaches the daemon regardless.
        #[arg(long, hide = true)]
        daemon: bool,
    },
}

/// Operator commands for the durable outbox (#0037).
///
/// The outbox drives itself: queued messages are submitted and their Sent copy
/// appended on the next startup or sync, and a send that never reached the
/// server is sent again by the drains for a day after it was queued
/// (PERSO-330). These are for the cases it cannot decide alone: a submission
/// that died without a verdict and may or may not have been delivered, one
/// that a recipient was refused (#0063), and one whose server stayed out of
/// reach for that day, which nothing but a human can close.
#[derive(Subcommand)]
enum OutboxAction {
    /// List every queued, retrying, failed or partly delivered submission
    List {
        /// Print the listing as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Send a failed submission again (only after checking it did not arrive)
    Retry {
        /// Outbox row id, as shown by `mp outbox list`
        id: i64,
    },
    /// Drop a submission and release the message bytes it holds
    ///
    /// An invitation update or cancellation some attendee may already hold is
    /// filed in Sent first, locally at once and on the server with the next
    /// sync, so the agenda keeps that version.
    Discard {
        /// Outbox row id, as shown by `mp outbox list`
        id: i64,
    },
}

/// The mail hooks of `[[accounts.hooks]]` (#0135).
#[derive(Subcommand)]
enum HooksAction {
    /// List the hooks with their cursor and last run (every configured
    /// account unless `-A` names one)
    List {
        /// Print the daemon's answer as JSON
        #[arg(long)]
        json: bool,
    },
    /// Check a hook against a stored message; runs nothing, moves no cursor
    Test {
        /// The hook's name
        hook: String,
        /// The message: an `mp://` selector or a Message-ID
        selector: String,
        /// Narrow the selector to one mailbox
        #[arg(long)]
        mailbox: Option<String>,
        /// Print the verdict and the payload the command would read, as JSON
        #[arg(long)]
        json: bool,
    },
    /// Run a hook for a stored message now, whatever its cursor says (the
    /// `match` table still has to pass)
    Replay {
        /// The hook's name
        hook: String,
        /// The message: an `mp://` selector or a Message-ID
        selector: String,
        /// Narrow the selector to one mailbox
        #[arg(long)]
        mailbox: Option<String>,
    },
}

/// The calendar: the server calendar of an account with a
/// `calendar_backend` and the invitation mails of every account (PERSO-200),
/// and the organizer-side reply fold (#0030).
#[derive(Subcommand)]
enum CalendarAction {
    /// List the calendars: account, name, id, backend, visibility, colour
    ///
    /// Every account unless -A names one. An account with a server calendar
    /// lists the calendars of its last sync; an account holding invitation
    /// mails lists its `imip` calendar too.
    List {
        /// Print the `calendar.list` answer as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Show the events of an agenda, a day or a week
    #[command(after_help = "\
Dates: YYYY-MM-DD, today, tomorrow, yesterday, or +N / -N for N days from
today. The agenda runs from --on (default today) through 14 days later, or
from --from through --to; a day is --on; a week is the ISO week holding --on.
Each event line carries your answer: \u{2713} accepted, ~ tentative, \u{2717} declined,
? not answered, \u{2605} organizer.

Examples:
  mp calendar view
  mp calendar view week --on +7
  mp calendar view day --on tomorrow -A evoqs
  mp calendar view --from 2026-08-01 --to 2026-08-31 --json")]
    View {
        /// The layout
        #[arg(value_enum, default_value_t = ViewLayout::Agenda)]
        layout: ViewLayout,
        /// The day shown, or the first day of the agenda (default today)
        #[arg(long, value_name = "DATE", allow_hyphen_values = true, conflicts_with_all = ["from", "to"])]
        on: Option<String>,
        /// The agenda's first day
        #[arg(long, value_name = "DATE", allow_hyphen_values = true, requires = "to")]
        from: Option<String>,
        /// The agenda's last day, included
        #[arg(
            long,
            value_name = "DATE",
            allow_hyphen_values = true,
            requires = "from"
        )]
        to: Option<String>,
        /// Only these accounts (repeatable; default every account)
        #[arg(
            short = 'A',
            long = "account",
            id = "account",
            value_name = "ACCOUNT",
            global = true,
            action = clap::ArgAction::Append
        )]
        accounts: Vec<String>,
        /// Only these calendar ids, as `mp calendar list` prints them (repeatable)
        #[arg(long = "calendar", value_name = "ID")]
        calendars: Vec<String>,
        /// Include the hidden calendars' events
        #[arg(long)]
        hidden: bool,
        /// The IANA zone to read the times in (default the local zone)
        #[arg(long, value_name = "ZONE")]
        zone: Option<String>,
        /// Print the `calendar.view` answer as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Show when people and rooms are busy: the server's free/busy, your own
    /// first
    #[command(after_help = "\
Dates: YYYY-MM-DD, today, tomorrow, yesterday, or +N / -N for N days from
today; --on (default today) is one day, --from through --to a range of up to
61 days. Each glyph is one slot of --interval minutes: \u{b7} free, \u{2592} tentative,
\u{2588} busy, \u{2593} away, \u{2591} working elsewhere, ? unknown. An address outside your
organisation reads \"no free/busy\". Needs a Microsoft 365 account.

Examples:
  mp calendar freebusy -A evoqs ada@example.com room-1@example.com
  mp calendar freebusy -A evoqs --on tomorrow --interval 15 ada@example.com
  mp calendar freebusy -A evoqs --from +1 --to +5 ada@example.com --json")]
    Freebusy {
        /// The people and room mailboxes to ask about (your own is always asked)
        #[arg(value_name = "ADDRESS")]
        addresses: Vec<String>,
        /// The day (default today)
        #[arg(long, value_name = "DATE", allow_hyphen_values = true, conflicts_with_all = ["from", "to"])]
        on: Option<String>,
        /// The range's first day
        #[arg(long, value_name = "DATE", allow_hyphen_values = true, requires = "to")]
        from: Option<String>,
        /// The range's last day, included
        #[arg(
            long,
            value_name = "DATE",
            allow_hyphen_values = true,
            requires = "from"
        )]
        to: Option<String>,
        /// Minutes per slot, 5 to 1440
        #[arg(long, value_name = "MIN", default_value_t = 30)]
        interval: u32,
        /// The IANA zone the days run in (default the local zone)
        #[arg(long, value_name = "ZONE")]
        zone: Option<String>,
        /// Print the settled `calendar.freebusy` result as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Make a calendar's events visible in the views again
    Show {
        /// The calendar id, as `mp calendar list` prints it
        #[arg(value_name = "CALENDAR")]
        calendar: String,
    },
    /// Hide a calendar's events from the views (a local preference)
    Hide {
        /// The calendar id, as `mp calendar list` prints it
        #[arg(value_name = "CALENDAR")]
        calendar: String,
    },
    /// List the reminders that fired and wait for you: summary, when, where,
    /// account and event id
    ///
    /// Every account unless -A names one. The daemon fires a reminder at its
    /// due minute (the event's start minus its reminder setting), and the
    /// desktop app or the TUI raises the notification; this lists what is
    /// still waiting.
    Reminders {
        /// Print the `calendar.reminders` answer as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Dismiss or snooze one event's reminder, in every client and in Outlook
    #[command(after_help = "\
A dismissal or a snooze reaches every open client, and on a Microsoft 365
account Outlook too. A reminder may be dismissed before it fires, which keeps
it from firing.

Examples:
  mp calendar reminder dismiss AAMkADev2 -A evoqs
  mp calendar reminder snooze AAMkADev2 --minutes 10 -A evoqs")]
    Reminder {
        #[command(subcommand)]
        action: ReminderAction,
    },
    /// Report what the stored attendee REPLY emails resolve on the stored
    /// invitations, and resync the server calendar of an account that has
    /// one. The fold writes nothing: attendee statuses are derived from the
    /// `invite.ics` payloads wherever they are displayed, so there is no
    /// cached copy to rebuild. Covers every configured account unless `-A`
    /// names one.
    Rebuild,
}

/// `mp calendar reminder <action>` (PERSO-255), on the event id
/// `mp calendar reminders` prints.
#[derive(Subcommand)]
enum ReminderAction {
    /// Dismiss the reminder: it does not fire again for this meeting
    Dismiss {
        /// The event id, as `mp calendar reminders` prints it
        #[arg(value_name = "EVENT")]
        event: String,
    },
    /// Snooze the reminder: it fires again in --minutes
    Snooze {
        /// The event id, as `mp calendar reminders` prints it
        #[arg(value_name = "EVENT")]
        event: String,
        /// How long until it fires again
        #[arg(long, value_name = "N", default_value_t = 5)]
        minutes: u32,
    },
}

/// The layouts of `mp calendar view`.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum ViewLayout {
    /// Day by day, the days with events
    Agenda,
    /// One day
    Day,
    /// The ISO week, Monday to Sunday
    Week,
}

impl From<ViewLayout> for mailypoppins::calendar_cmd::Layout {
    fn from(layout: ViewLayout) -> Self {
        match layout {
            ViewLayout::Agenda => Self::Agenda,
            ViewLayout::Day => Self::Day,
            ViewLayout::Week => Self::Week,
        }
    }
}

/// One event of the calendar (PERSO-200), addressed by the id
/// `mp calendar view --json` prints.
#[derive(Subcommand)]
enum EventAction {
    /// Create an event in the account's server calendar, whose server sends
    /// the invitations, or mail the invitation from an account without one
    #[command(after_help = "\
An account without a server calendar (calendar_backend = \"none\") has no event
to create: the command previews an iMIP invitation (METHOD:REQUEST) to the
--to and --cc attendees, asks unless --yes, and mails it, the summary as its
subject and the description as its body. The preview's UID with --uid and a
higher --sequence re-sends it as an update. --calendar, --optional, --room,
--teams, --reminder, --show-as, --repeat, --transaction-id and --json need a
server calendar; the invitation-by-mail flags need an account without one.

WHEN is a time read in --zone (2026-11-18T14:00), a time with an offset
(2026-11-18T14:00:00+01:00), or a bare date (2026-11-18) for an all-day event,
whose --end is its last day, included. --duration takes 1h30m or PT1H30M.

--repeat makes a series: --every N for every N days, weeks, months or years,
--on MO,WE for the days of a weekly series (default the start's), --monthly-by
weekday for a monthly series on the start's weekday in the same week of the
month (default its day of the month), and --until DATE or --count N for its
end (default none). A yearly series falls on the start's day and month.

The command prints the create's transaction id when it cannot confirm the
event; rerun it with --transaction-id and the server creates the event at
most once.

Examples:
  mp event create -A evoqs --summary Standup --start 2026-11-23T09:00 --duration 15m --repeat weekly --on MO,WE,FR --until 2026-12-18
  mp event create -A evoqs --summary Review --start 2026-11-26T14:00 --duration 1h --repeat monthly --monthly-by weekday --count 6
  mp event create -A gmail --summary Planning --start 2026-07-20T14:00 --duration 1h --to ada@example.com --cc bob@example.com")]
    Create {
        #[command(flatten)]
        event: Box<CreateFlags>,
        /// Print the settled `event.create` result as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Change an event: only the fields you name change, and the attendees
    /// get an update
    #[command(after_help = "\
WHEN takes the forms of mp event create. A new --start keeps the event's
length unless --end or --duration names a new one, and an --end or a
--duration alone keeps its start; the times are read in the event's own zone
unless --zone names another. --to, --optional and --room name the whole new
attendee list. An attendee may change only --reminder, --no-reminder and
--show-as on their own copy of a meeting; the rest is the organizer's.
--use-proposal moves the meeting to the time an attendee proposed, which
mp event show lists under the attendee: on an occurrence of a series it
moves that occurrence alone, since the attendee proposed for that one
meeting, and on a series master the whole series.

An occurrence of a series needs --scope: occurrence changes it alone, series
changes the whole series, its times read against the series' first
occurrence; a series' new time or --repeat resets the occurrences changed on
their own. --repeat takes the flags of mp event create, with --scope series.

An invitation you sent by mail (imip:<row_id>, organised by the account) is
updated by mail: mp re-sends it with the same UID at a higher SEQUENCE to the
attendees of the new list, and a cancellation to the ones --to drops. Mail
carries the summary, the time, the location, the description and the
attendees; a repeating invitation is cancelled rather than changed.

Examples:
  mp event update AAMkADev1 --start 2026-11-18T15:00 -A evoqs
  mp event update AAMkADev1 --summary 'Budget, final' --clear-location -A evoqs
  mp event update AAMkADocc --scope series --summary 'Standup, new room' -A evoqs
  mp event update AAMkADev1 --use-proposal ada@example.com -A evoqs")]
    Update {
        /// The event id, as `mp calendar view --json` prints it
        #[arg(value_name = "EVENT")]
        event: String,
        /// What a change to an occurrence of a series reaches: it alone, or
        /// the whole series
        #[arg(long, value_enum, value_name = "SCOPE")]
        scope: Option<EventScopeArg>,
        #[command(flatten)]
        fields: Box<UpdateFlags>,
        /// Print the settled `event.update` result as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Cancel a meeting you organize: every attendee gets the cancellation
    #[command(after_help = "\
A meeting that invites nobody is deleted with mp event delete, and a meeting
someone else organizes is declined with mp event respond EVENT decline. An
occurrence of a series needs --scope: occurrence cancels it alone, series
cancels the whole series.

An invitation you sent by mail (imip:<row_id>) is cancelled by mail: every
attendee gets a METHOD:CANCEL, and the event stays on the agenda, cancelled.
One occurrence of such a series is named by its start with --occurrence, read
in the series' own zone (2026-12-21T09:00), or by its day for an all-day
series (2026-12-21).

Examples:
  mp event cancel AAMkADev1 --comment 'Postponed to January' -A evoqs
  mp event cancel imip:42 -A perso
  mp event cancel imip:43 --occurrence 2026-12-21T09:00 -A perso")]
    Cancel {
        /// The event id, as `mp calendar view --json` prints it
        #[arg(value_name = "EVENT")]
        event: String,
        /// What a cancel of an occurrence of a series reaches
        #[arg(long, value_enum, value_name = "SCOPE")]
        scope: Option<EventScopeArg>,
        /// A message for the attendees, sent with the cancellation
        #[arg(long, value_name = "TEXT")]
        comment: Option<String>,
        /// The start of the one occurrence of an invitation mail's series to
        /// cancel (imip:<row_id>)
        #[arg(long, value_name = "WHEN")]
        occurrence: Option<String>,
        /// Print the settled `event.cancel` result as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Delete an event that tells nobody: one without attendees, or your
    /// copy of a meeting its organizer cancelled
    #[command(after_help = "\
A live meeting is not deleted: its organizer cancels it (mp event cancel), so
the attendees are told, and an attendee declines it (mp event respond EVENT
decline), so the organizer is. An occurrence of a series needs --scope:
occurrence deletes it alone, series deletes the whole series.")]
    Delete {
        /// The event id, as `mp calendar view --json` prints it
        #[arg(value_name = "EVENT")]
        event: String,
        /// What a delete of an occurrence of a series reaches
        #[arg(long, value_enum, value_name = "SCOPE")]
        scope: Option<EventScopeArg>,
        /// Print the settled `event.delete` result as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Show one event: when, where, organizer, attendees, your answer
    Show {
        /// The event id: a server id, or imip:<row_id> for an invitation mail's event
        #[arg(value_name = "EVENT")]
        event: String,
        /// Print the `event.get` answer as JSON on stdout
        #[arg(long)]
        json: bool,
    },
    /// Answer an invitation: through the server for a server event, by iMIP
    /// reply for an invitation mail's event
    #[command(after_help = "\
A tentative or a decline of a server event may propose a new time to the
organizer: --propose takes the forms of mp event create's WHEN, read in the
event's own zone (the local zone for an all-day event) unless --zone names
another, and the proposal keeps the event's length unless --propose-end or
--propose-duration names another; a bare date alone on a timed meeting
proposes that whole day. The organizer sees it on the event and takes it
with mp event update EVENT --use-proposal ADDR. A proposal must reach the
organizer, so it is refused with --no-send-response, as a --comment is, and
an invitation mail's event (imip:<row_id>) takes none: mp builds no
iCalendar COUNTER.

EVENT may also be the received invitation mail itself, by any received
selector: mp://<account>/<mailbox>/<message-id>, <mailbox>/<message-id>,
or the bare <message-id> (with --mailbox to name its mailbox). A word with
an @ that does not start with / is read as a message-id; one starting with
/ is a CalDAV event id, @ or not. The answer to a mail goes to the event it
carries, through the server when the account's server calendar holds it,
else by iMIP reply.

Examples:
  mp event respond AAMkADev1 tentative --propose 2026-11-18T15:00 -A evoqs
  mp event respond mp://perso/inbox/abc@example.com accept")]
    Respond {
        /// The event id (a server id, imip:<row_id> for an invitation mail's
        /// event), or the invitation mail's selector: mp://<account>/<mailbox>/<message-id>,
        /// <mailbox>/<message-id> or <message-id>
        #[arg(value_name = "EVENT")]
        event: String,
        /// Mailbox to resolve an invitation mail's selector in; EVENT is then
        /// read as the mail's selector
        #[arg(long)]
        mailbox: Option<String>,
        /// The answer
        #[arg(value_enum)]
        response: EventResponse,
        #[command(flatten)]
        answer: AnswerFlags,
        #[command(flatten)]
        propose: ProposeFlags,
        /// Print the settled `event.respond` result as JSON on stdout
        #[arg(long)]
        json: bool,
    },
}

/// The side of a drafts-mirror conflict `mp draft resolve` keeps.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum KeepSide {
    Local,
    Server,
}

impl KeepSide {
    /// The word the daemon takes.
    fn word(self) -> &'static str {
        match self {
            KeepSide::Local => "local",
            KeepSide::Server => "server",
        }
    }
}

/// What a change to an occurrence of a series reaches.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum EventScopeArg {
    Occurrence,
    Series,
}

impl EventScopeArg {
    /// The word the daemon takes.
    fn word(self) -> &'static str {
        match self {
            EventScopeArg::Occurrence => "occurrence",
            EventScopeArg::Series => "series",
        }
    }
}

/// How often a series repeats.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum RepeatFrequency {
    Daily,
    Weekly,
    Monthly,
    Yearly,
}

/// What a monthly series falls on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
enum MonthlyBy {
    Date,
    Weekday,
}

/// How `mp event create` and `mp event update --scope series` repeat an
/// event.
#[derive(clap::Args, Clone, Debug, Default)]
struct RepeatFlags {
    /// Repeat the event as a series
    #[arg(long, value_enum, value_name = "FREQ")]
    repeat: Option<RepeatFrequency>,
    /// Every N days, weeks, months or years (default 1)
    #[arg(long, value_name = "N", requires = "repeat")]
    every: Option<u32>,
    /// The days of a weekly series, or the weekday of a monthly one by
    /// weekday (MO,WE; default the start's)
    #[arg(long, value_name = "DAYS", value_delimiter = ',', requires = "repeat")]
    on: Vec<String>,
    /// What a monthly series falls on: the start's day of the month (date,
    /// the default) or its weekday in the same week of the month
    #[arg(long, value_enum, value_name = "BY", requires = "repeat")]
    monthly_by: Option<MonthlyBy>,
    /// The series' last day (YYYY-MM-DD)
    #[arg(
        long,
        value_name = "DATE",
        requires = "repeat",
        conflicts_with = "count"
    )]
    until: Option<String>,
    /// How many occurrences the series has
    #[arg(long, value_name = "N", requires = "repeat")]
    count: Option<u32>,
}

impl RepeatFlags {
    /// What the flags ask, when `--repeat` is given.
    fn request(&self) -> Option<mailypoppins::calendar_cmd::RepeatRequest> {
        let frequency = match self.repeat? {
            RepeatFrequency::Daily => "daily",
            RepeatFrequency::Weekly => "weekly",
            RepeatFrequency::Monthly => "monthly",
            RepeatFrequency::Yearly => "yearly",
        };
        Some(mailypoppins::calendar_cmd::RepeatRequest {
            frequency: frequency.to_string(),
            every: self.every,
            on: self.on.clone(),
            by_weekday: self.monthly_by == Some(MonthlyBy::Weekday),
            until: self.until.clone(),
            count: self.count,
        })
    }
}

/// The three answers to an invitation.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum EventResponse {
    Accept,
    Tentative,
    Decline,
}

impl EventResponse {
    /// The word `event.respond` takes.
    fn word(self) -> &'static str {
        match self {
            EventResponse::Accept => "accept",
            EventResponse::Tentative => "tentative",
            EventResponse::Decline => "decline",
        }
    }

    /// The verb of the reply's subject, `Accepted: <summary>`.
    fn verb(self) -> &'static str {
        match self {
            EventResponse::Accept => "Accepted",
            EventResponse::Tentative => "Tentative",
            EventResponse::Decline => "Declined",
        }
    }
}

/// What an answer carries besides its word, on `mp event respond`,
/// whether it names an event or an invitation mail.
#[derive(clap::Args, Clone, Debug, Default)]
struct AnswerFlags {
    /// A comment for the organizer
    #[arg(long, value_name = "TEXT")]
    comment: Option<String>,
    /// Record the answer without telling the organizer, and so without a
    /// comment (server events only: an iMIP reply is the answer itself)
    #[arg(long)]
    no_send_response: bool,
}

/// The new time `mp event respond` proposes with a tentative or a decline.
#[derive(clap::Args)]
struct ProposeFlags {
    /// Propose a new start to the organizer (tentative or decline)
    #[arg(long, value_name = "WHEN")]
    propose: Option<String>,
    /// The proposed end (default: the event's length)
    #[arg(
        long,
        value_name = "WHEN",
        requires = "propose",
        conflicts_with = "propose_duration"
    )]
    propose_end: Option<String>,
    /// The proposed length (1h30m, PT1H30M)
    #[arg(long, value_name = "D", requires = "propose")]
    propose_duration: Option<String>,
    /// The IANA zone the proposed times are read in (default the event's
    /// own, the local zone for an all-day event)
    #[arg(long, value_name = "ZONE", requires = "propose")]
    zone: Option<String>,
}

impl ProposeFlags {
    /// `event.respond`'s `proposed_time`, when `--propose` names one.
    fn proposed(&self) -> Option<mp_protocol::calendar::EventProposedTime> {
        self.propose
            .as_ref()
            .map(|start| mp_protocol::calendar::EventProposedTime {
                start: start.clone(),
                end: self.propose_end.clone(),
                duration: self.propose_duration.clone(),
                zone: self.zone.clone(),
            })
    }
}

/// What `mp event create` sends as `event.create`'s event.
#[derive(clap::Args)]
struct CreateFlags {
    /// The calendar id, as `mp calendar list` prints it (default the
    /// account's default calendar)
    #[arg(long, value_name = "ID")]
    calendar: Option<String>,
    /// The title
    #[arg(long, value_name = "TEXT")]
    summary: String,
    /// When the event starts
    #[arg(long, value_name = "WHEN")]
    start: String,
    /// When it ends; on an all-day event the last day, included
    #[arg(long, value_name = "WHEN", conflicts_with = "duration")]
    end: Option<String>,
    /// How long it lasts (1h30m, PT1H30M; whole days on an all-day event)
    #[arg(long, value_name = "D")]
    duration: Option<String>,
    /// An all-day event: --start and --end are bare dates
    #[arg(long)]
    all_day: bool,
    /// The IANA zone the event is held in (default the local zone)
    #[arg(long, value_name = "ZONE")]
    zone: Option<String>,
    /// Where it takes place
    #[arg(long, value_name = "TEXT")]
    location: Option<String>,
    /// The description
    #[arg(long, value_name = "TEXT", conflicts_with = "body_file")]
    body: Option<String>,
    /// The description, read from a file (- for stdin)
    #[arg(long, value_name = "PATH")]
    body_file: Option<std::path::PathBuf>,
    /// A required attendee (repeatable)
    #[arg(long = "to", value_name = "ADDR")]
    to: Vec<String>,
    /// An optional attendee (repeatable)
    #[arg(long = "optional", value_name = "ADDR")]
    optional: Vec<String>,
    /// A room mailbox (repeatable)
    #[arg(long = "room", value_name = "ADDR")]
    room: Vec<String>,
    /// Add a Teams meeting link (when the calendar offers Teams)
    #[arg(long)]
    teams: bool,
    /// Minutes before the start the reminder fires (default the mailbox's)
    #[arg(long, value_name = "MIN", conflicts_with = "no_reminder")]
    reminder: Option<u32>,
    /// No reminder
    #[arg(long)]
    no_reminder: bool,
    /// How the time shows to others: free, tentative, busy (the default),
    /// oof, working-elsewhere
    #[arg(long, value_name = "WORD")]
    show_as: Option<String>,
    /// The id of an earlier run of this create, which the server makes once
    #[arg(long, value_name = "ID")]
    transaction_id: Option<String>,
    #[command(flatten)]
    repeat: RepeatFlags,
    #[command(flatten)]
    by_mail: ByMailFlags,
}

/// The help heading of [`ByMailFlags`], set on each flag: a struct's
/// `next_help_heading` would carry over to `--json`, declared after it.
const BY_MAIL_HEADING: &str = "Invitation by mail (an account without a server calendar)";

/// What only an invitation sent by mail takes: `mp event create` on an
/// account without a server calendar (PERSO-437).
#[derive(clap::Args, Clone, Debug, Default)]
struct ByMailFlags {
    /// An attendee, also on the mail's Cc line (repeatable)
    #[arg(long = "cc", value_name = "ADDR", help_heading = BY_MAIL_HEADING)]
    cc: Vec<String>,
    /// Re-send an invitation already sent, as an update: its UID, as the
    /// UID line of its preview or its invite.ics gives it, with a higher
    /// --sequence (without --uid a new event gets a fresh UID)
    #[arg(long, value_name = "UID", help_heading = BY_MAIL_HEADING)]
    uid: Option<String>,
    /// The update's SEQUENCE, higher than the last one sent for this UID
    /// (a first invitation goes out as 0, so a first update is 1)
    #[arg(
        long,
        value_name = "N",
        requires = "uid",
        help_heading = BY_MAIL_HEADING
    )]
    sequence: Option<u32>,
    /// The signature under the description (default the account's)
    #[arg(short, long, value_name = "NAME", help_heading = BY_MAIL_HEADING)]
    signature: Option<String>,
    /// No signature under the description
    #[arg(long, help_heading = BY_MAIL_HEADING)]
    no_signature: bool,
    /// Send without the preview's question
    #[arg(short = 'y', long, help_heading = BY_MAIL_HEADING)]
    yes: bool,
}

impl ByMailFlags {
    /// The flags given, as typed, for the refusal on an account with a server
    /// calendar.
    fn given(&self) -> Vec<&'static str> {
        [
            (!self.cc.is_empty(), "--cc"),
            (self.uid.is_some(), "--uid"),
            (self.sequence.is_some(), "--sequence"),
            (self.signature.is_some(), "--signature"),
            (self.no_signature, "--no-signature"),
            (self.yes, "--yes"),
        ]
        .into_iter()
        .filter_map(|(given, flag)| given.then_some(flag))
        .collect()
    }
}

impl CreateFlags {
    /// The flags given that need a server calendar, as typed, for the
    /// refusal on an account without one.
    fn server_only(&self, json: bool) -> Vec<&'static str> {
        [
            (self.calendar.is_some(), "--calendar"),
            (!self.optional.is_empty(), "--optional"),
            (!self.room.is_empty(), "--room"),
            (self.teams, "--teams"),
            (self.reminder.is_some(), "--reminder"),
            (self.no_reminder, "--no-reminder"),
            (self.show_as.is_some(), "--show-as"),
            (self.transaction_id.is_some(), "--transaction-id"),
            (self.repeat.repeat.is_some(), "--repeat"),
            (json, "--json"),
        ]
        .into_iter()
        .filter_map(|(given, flag)| given.then_some(flag))
        .collect()
    }

    /// The refusal of the flags that do not fit where the event goes:
    /// `by_mail` when `account` has no server calendar.
    fn misplaced(&self, account: &str, by_mail: bool, json: bool) -> Option<String> {
        let list = |flags: &[&str]| flags.join(", ");
        if by_mail {
            let flags = self.server_only(json);
            if flags.is_empty() {
                return None;
            }
            let cc = if self.optional.is_empty() {
                ""
            } else {
                "; --cc puts an attendee on the invitation's Cc line"
            };
            Some(format!(
                "{account} has no server calendar, so mp event create mails the invitation \
                 (iMIP), which takes no {}: {} for an event in a server calendar{cc}",
                list(&flags),
                if flags.len() == 1 {
                    "it is"
                } else {
                    "they are"
                },
            ))
        } else {
            let flags = self.by_mail.given();
            if flags.is_empty() {
                return None;
            }
            let optional = if self.by_mail.cc.is_empty() {
                ""
            } else {
                "; --optional invites an optional attendee"
            };
            Some(format!(
                "{account} creates the event in its server calendar, whose server sends the \
                 invitations, so it takes no {}: {} for an invitation mailed from an account \
                 without a server calendar{optional}",
                list(&flags),
                if flags.len() == 1 {
                    "it is"
                } else {
                    "they are"
                },
            ))
        }
    }

    /// The description, `--body` or read from `--body-file`.
    fn description(&self) -> Result<Option<String>> {
        Ok(match &self.body_file {
            Some(path) => Some(read_text_file(path, "the description")?),
            None => self.body.clone(),
        })
    }

    /// `send.invite`'s request, for an account without a server calendar:
    /// the summary is the mail's subject, the description its body, and the
    /// attendees its To and Cc lines.
    fn invite_request(&self) -> Result<mailypoppins::invite::InviteRequest> {
        let field = |addresses: &[String]| (!addresses.is_empty()).then(|| addresses.join(", "));
        Ok(mailypoppins::invite::InviteRequest {
            to: field(&self.to),
            cc: field(&self.by_mail.cc),
            subject: Some(self.summary.clone()),
            start: Some(self.start.clone()),
            end: self.end.clone(),
            duration: self.duration.clone(),
            location: self.location.clone(),
            description: self.description()?,
            zone: self.zone.clone(),
            all_day: self.all_day.then_some(true),
            sequence: self.by_mail.sequence,
        })
    }

    /// `event.create`'s params for `account`.
    fn params(&self, account: &str) -> Result<mp_protocol::calendar::EventCreateParams> {
        use mp_protocol::calendar::{EventCreateParams, EventInputParams};
        let body = self.description()?;
        let attendees = attendee_inputs(&self.to, &self.optional, &self.room);
        let recurrence = match self.repeat.request() {
            Some(request) => {
                let first = if request.needs_first_day() {
                    let zone = viewer_zone(self.zone.as_deref())?;
                    Some(
                        mailypoppins::calendar_cmd::start_day(&self.start, zone)
                            .map_err(|e| anyhow!(e))?,
                    )
                } else {
                    None
                };
                Some(request.rule(first).map_err(|e| anyhow!(e))?)
            }
            None => None,
        };
        Ok(EventCreateParams {
            account: account.to_string(),
            calendar: self.calendar.clone(),
            transaction_id: self.transaction_id.clone(),
            event: EventInputParams {
                summary: self.summary.clone(),
                start: self.start.clone(),
                end: self.end.clone(),
                duration: self.duration.clone(),
                zone: self.zone.clone(),
                all_day: self.all_day.then_some(true),
                location: self.location.clone(),
                body,
                attendees,
                online_meeting: self.teams.then_some(true),
                reminder: match (self.reminder, self.no_reminder) {
                    (_, true) => Some(None),
                    (Some(minutes), false) => Some(Some(minutes)),
                    (None, false) => None,
                },
                show_as: self.show_as.clone(),
                recurrence,
                ..Default::default()
            },
        })
    }
}

/// What `mp event update` sends as `event.update`'s fields: each flag given
/// is a field changed, and nothing else is sent.
#[derive(clap::Args)]
struct UpdateFlags {
    /// The new title
    #[arg(long, value_name = "TEXT")]
    summary: Option<String>,
    /// The new start
    #[arg(long, value_name = "WHEN")]
    start: Option<String>,
    /// The new end; on an all-day event the last day, included
    #[arg(long, value_name = "WHEN", conflicts_with = "duration")]
    end: Option<String>,
    /// The new length (1h30m, PT1H30M; whole days on an all-day event)
    #[arg(long, value_name = "D")]
    duration: Option<String>,
    /// Make it an all-day event: --start and --end are bare dates
    #[arg(long)]
    all_day: bool,
    /// The IANA zone the new times are read in (default the event's own)
    #[arg(long, value_name = "ZONE")]
    zone: Option<String>,
    /// Where it takes place
    #[arg(long, value_name = "TEXT", conflicts_with = "clear_location")]
    location: Option<String>,
    /// Remove the location
    #[arg(long)]
    clear_location: bool,
    /// The new description
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["body_file", "clear_body"])]
    body: Option<String>,
    /// The new description, read from a file (- for stdin)
    #[arg(long, value_name = "PATH", conflicts_with = "clear_body")]
    body_file: Option<std::path::PathBuf>,
    /// Remove the description
    #[arg(long)]
    clear_body: bool,
    /// A required attendee of the new list (repeatable)
    #[arg(long = "to", value_name = "ADDR")]
    to: Vec<String>,
    /// An optional attendee of the new list (repeatable)
    #[arg(long = "optional", value_name = "ADDR")]
    optional: Vec<String>,
    /// A room mailbox of the new list (repeatable)
    #[arg(long = "room", value_name = "ADDR")]
    room: Vec<String>,
    /// Remove every attendee, who each get a cancellation
    #[arg(long, conflicts_with_all = ["to", "optional", "room"])]
    clear_attendees: bool,
    /// Add a Teams meeting link (when the calendar offers Teams); a link
    /// once added stays
    #[arg(long)]
    teams: bool,
    /// Minutes before the start the reminder fires
    #[arg(long, value_name = "MIN", conflicts_with = "no_reminder")]
    reminder: Option<u32>,
    /// No reminder
    #[arg(long)]
    no_reminder: bool,
    /// How the time shows to others: free, tentative, busy, oof,
    /// working-elsewhere
    #[arg(long, value_name = "WORD")]
    show_as: Option<String>,
    #[command(flatten)]
    repeat: RepeatFlags,
    /// Move the meeting to the time the attendee ADDR proposed, as
    /// `mp event show` lists it
    #[arg(
        long,
        value_name = "ADDR",
        conflicts_with_all = ["start", "end", "duration", "all_day", "zone", "scope"]
    )]
    use_proposal: Option<String>,
}

impl UpdateFlags {
    /// `event.update`'s params for `event` of `account` in `scope`; `first`
    /// is the series' first day, which a monthly `--repeat` by weekday
    /// needs when no `--start` names a new one.
    fn params(
        &self,
        account: &str,
        event: &str,
        scope: Option<EventScopeArg>,
        first: Option<chrono::NaiveDate>,
    ) -> Result<mp_protocol::calendar::EventUpdateParams> {
        use mp_protocol::calendar::{EventPatchParams, EventUpdateParams};
        let body = match (&self.body_file, self.clear_body) {
            (_, true) => Some(None),
            (Some(path), false) => Some(Some(read_text_file(path, "the description")?)),
            (None, false) => self.body.clone().map(Some),
        };
        let attendees = (self.clear_attendees
            || !self.to.is_empty()
            || !self.optional.is_empty()
            || !self.room.is_empty())
        .then(|| attendee_inputs(&self.to, &self.optional, &self.room));
        let recurrence = match self.repeat.request() {
            Some(request) => {
                let first = match (&self.start, request.needs_first_day()) {
                    (Some(start), true) => {
                        let zone = viewer_zone(self.zone.as_deref())?;
                        Some(
                            mailypoppins::calendar_cmd::start_day(start, zone)
                                .map_err(|e| anyhow!(e))?,
                        )
                    }
                    _ => first,
                };
                Some(request.rule(first).map_err(|e| anyhow!(e))?)
            }
            None => None,
        };
        Ok(EventUpdateParams {
            account: account.to_string(),
            event: event.to_string(),
            scope: scope.map(|scope| scope.word().to_string()),
            fields: EventPatchParams {
                summary: self.summary.clone(),
                start: self.start.clone(),
                end: self.end.clone(),
                duration: self.duration.clone(),
                zone: self.zone.clone(),
                all_day: self.all_day.then_some(true),
                location: if self.clear_location {
                    Some(None)
                } else {
                    self.location.clone().map(Some)
                },
                body,
                attendees,
                online_meeting: self.teams.then_some(true),
                reminder: match (self.reminder, self.no_reminder) {
                    (_, true) => Some(None),
                    (Some(minutes), false) => Some(Some(minutes)),
                    (None, false) => None,
                },
                show_as: self.show_as.clone(),
                recurrence,
                ..Default::default()
            },
        })
    }

    /// Whether the series' first day must be read from the daemon: a
    /// monthly `--repeat` by weekday without a new `--start`.
    fn needs_series_day(&self) -> bool {
        self.start.is_none()
            && self
                .repeat
                .request()
                .is_some_and(|request| request.needs_first_day())
    }
}

/// The text of `what` (an event's description, a draft's body) read from
/// `path`, `-` for stdin.
fn read_text_file(path: &std::path::Path, what: &str) -> Result<String> {
    if path.as_os_str() == "-" {
        let mut text = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut text)
            .with_context(|| format!("reading {what} from stdin"))?;
        return Ok(text);
    }
    std::fs::read_to_string(path).with_context(|| format!("reading {what} from {}", path.display()))
}

/// The attendees `--to`, `--optional` and `--room` name, in that order.
fn attendee_inputs(
    to: &[String],
    optional: &[String],
    room: &[String],
) -> Vec<mp_protocol::calendar::EventAttendeeInput> {
    [(to, "required"), (optional, "optional"), (room, "resource")]
        .into_iter()
        .flat_map(|(emails, role)| {
            emails
                .iter()
                .map(move |email| mp_protocol::calendar::EventAttendeeInput {
                    email: email.clone(),
                    name: None,
                    role: Some(role.to_string()),
                })
        })
        .collect()
}

#[derive(Subcommand)]
enum ContactsAction {
    /// Search the contact index
    Search {
        /// Query string (fuzzy-matched against name and email)
        query: Option<String>,
        /// Emit tab-delimited `email\tname` lines (for mutt/aerc/vim integration)
        #[arg(long)]
        parsable: bool,
        /// Emit one JSON object {account, query, contacts: [{address,
        /// display_name, sent_to, sent_cc, received}]}, best match first
        #[arg(long, conflicts_with = "parsable")]
        json: bool,
        /// Max number of results
        #[arg(short = 'n', long, default_value = "20")]
        limit: usize,
    },
    /// Rebuild the contact index from the local message store now (every
    /// configured account unless `-A` names one)
    Rebuild,
    /// Show index statistics
    Stats,
}

/// `mp notes <action>`, over the daemon's `note.*` methods (PERSO-315).
#[derive(Subcommand)]
enum NotesAction {
    /// Set a note on one or more received emails or drafts
    Add {
        /// The emails or drafts, as `mp mail show` and `mp draft path` take them
        #[arg(required = true, value_name = "SELECTOR")]
        selectors: Vec<String>,
        /// The letter of a preset (`mp notes presets`)
        #[arg(long, short = 'p')]
        preset: Option<String>,
        /// The instruction, or what the preset works from
        #[arg(long, short = 't')]
        text: Option<String>,
        /// Print the daemon's answer as JSON
        #[arg(long)]
        json: bool,
    },
    /// Set a note asking for a new email from the account
    New {
        /// The letter of a preset (`mp notes presets`)
        #[arg(long, short = 'p')]
        preset: Option<String>,
        /// What the email is to say
        #[arg(long, short = 't')]
        text: Option<String>,
        /// Print the daemon's answer as JSON
        #[arg(long)]
        json: bool,
    },
    /// Change the preset or the text of a note by its id, keeping the one left out, and open it again
    Edit {
        /// The note's id
        id: String,
        /// The letter of a preset (`mp notes presets`)
        #[arg(long, short = 'p')]
        preset: Option<String>,
        /// The new text
        #[arg(long, short = 't')]
        text: Option<String>,
        /// Print the daemon's answer as JSON
        #[arg(long)]
        json: bool,
    },
    /// List the notes, newest first
    List {
        /// Only the notes in this state: open, handed_off or done
        #[arg(long, value_parser = ["open", "handed_off", "done"])]
        state: Option<String>,
        /// Print the daemon's answer as JSON {notes}
        #[arg(long)]
        json: bool,
    },
    /// Print the batch prompt for the open notes, or for the notes named
    Export {
        /// Mark the open notes in the prompt handed off
        #[arg(long)]
        handoff: bool,
        /// A note to put in the prompt, in any state; repeatable
        #[arg(long = "id", value_name = "ID")]
        ids: Vec<String>,
        /// Print the daemon's answer as JSON {text, ids}
        #[arg(long)]
        json: bool,
    },
    /// Send the open notes to the mail agent, as the TUI's `x` does
    ///
    /// Writes the batch prompt for the open notes to a file and gives it to
    /// the pi running in the hc terminal `email`: queued after its turn while
    /// it works, sent while it is free, or a new pi started in the background
    /// when none runs. The notes are marked handed off once the agent has
    /// them. Refused, the notes left open, while the agent waits for an
    /// answer, when `hc` is not on PATH or when `[agent] harness` is not pi.
    Send {
        /// Print {outcome, ids, batch} as JSON
        #[arg(long)]
        json: bool,
    },
    /// Close a note with what was done
    Done {
        /// The email or draft the note is on
        #[arg(required_unless_present = "id", conflicts_with = "id")]
        selector: Option<String>,
        /// The note's id, for a note without a selector
        #[arg(long)]
        id: Option<String>,
        /// What was done, the line the clients show on the mail
        #[arg(long, short = 'r')]
        result: String,
        /// Print the daemon's answer as JSON
        #[arg(long)]
        json: bool,
    },
    /// Remove a note, or with --done every done note
    Clear {
        /// The email or draft the note is on
        #[arg(required_unless_present_any = ["id", "done"], conflicts_with_all = ["id", "done"])]
        selector: Option<String>,
        /// The note's id
        #[arg(long, conflicts_with = "done")]
        id: Option<String>,
        /// Remove every done note
        #[arg(long)]
        done: bool,
    },
    /// List the presets a note takes, in prompt order
    Presets {
        /// Print the daemon's answer as JSON {presets}
        #[arg(long)]
        json: bool,
    },
}

/// `mp signature <action>`, over the daemon's `signature.*` methods.
#[derive(Subcommand)]
enum SignatureAction {
    /// List the signatures, marking the account's default
    List {
        /// Print the daemon's answer as JSON {account, names, default}
        #[arg(long)]
        json: bool,
    },
    /// Print a signature's content
    Show {
        /// The signature's name
        name: String,
        /// Print the path of its file instead
        #[arg(long)]
        path: bool,
    },
    /// Create an empty signature and print the path of its file
    New {
        /// The signature's name
        name: String,
    },
    /// Open a signature in the first of $VISUAL and $EDITOR naming a terminal editor, else the first one set
    Edit {
        /// The signature's name
        name: String,
    },
    /// Rename a signature
    Rename {
        /// The signature's current name
        old: String,
        /// Its new name
        new: String,
    },
    /// Delete a signature
    Delete {
        /// The signature's name
        name: String,
    },
    /// Print the account's default signature, or set it, or clear it with --none
    Default {
        /// The signature to make the default
        name: Option<String>,
        /// Clear the default, so drafts carry no signature unless one is named
        #[arg(long, conflicts_with = "name")]
        none: bool,
    },
}

#[derive(Subcommand)]
enum ConfigAction {
    /// Interactive setup wizard
    Init {
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Show current configuration
    Show {
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Store a password in the active secrets backend, one for both IMAP and
    /// SMTP unless "imap" or "smtp" names one (for the first account unless
    /// `-A` names one)
    SetPassword {
        /// Which password to set when the two differ: "imap" or "smtp";
        /// leave it out to set one password for both
        which: Option<String>,
        /// Read the password from standard input instead of prompting: the
        /// first line, its newline removed and nothing else trimmed. Refused
        /// when standard input is a terminal or the line is empty
        #[arg(long)]
        stdin: bool,
    },
    /// Wipe the encrypted secrets file (and Graph token caches) and re-prompt
    /// for credentials. Use this after a Time Machine restore to a new
    /// machine, or whenever the secrets file can no longer be decrypted.
    ResetSecrets {
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Add a new account to the existing config
    AddAccount {
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Sign a Microsoft 365 (Graph) account in with the OAuth2 device code
    /// flow and cache its token (for the first Graph account unless `-A`
    /// names one)
    Oauth2Login,
    /// Print config file path
    Path {
        #[command(flatten)]
        no_account: NoAccount,
    },
    /// Open config.toml in the first of $VISUAL and $EDITOR naming a terminal editor, else the first one set, and reload it if it changed
    ///
    /// Once the editor exits with the file changed, the daemon reloads it and
    /// this prints the accounts the reload changed, or the line it refused
    /// while the configuration in use stays, and each key the load ignored.
    /// An unchanged file is not reloaded. A daemon is started for the reload
    /// if none runs, as for the other `mp config` commands.
    Open {
        #[command(flatten)]
        no_account: NoAccount,
    },
}

fn prompt_confirmation(message: &str) -> bool {
    print!("{} [y/N] ", message);
    let _ = io::stdout().flush();
    confirmed()
}

/// The answer to a `[y/N]` question already printed: yes only for `y` or
/// `yes`, so a closed stdin cancels.
fn confirmed() -> bool {
    let mut input = String::new();
    if io::stdin().read_line(&mut input).is_err() {
        return false;
    }

    matches!(input.trim().to_lowercase().as_str(), "y" | "yes")
}

/// `mp outbox <list|retry|discard>`: the operator surface of the durable send
/// queue (#0037 item 5).
///
/// Everything here is deliberately manual. A submission that died without a
/// verdict may or may not have been delivered, and no automatic rule can tell
/// the difference, so the row waits in `failed` until a human has looked in the
/// recipient's mailbox and decided between `retry` and `discard`. A send that
/// never reached the server is the drains' to retry until a day after it was
/// queued (PERSO-330), and then waits here too, with nothing to check first.
async fn cmd_outbox(
    account_config: &mailypoppins::config::AccountConfig,
    action: OutboxAction,
) -> Result<()> {
    let account = account_config.name.as_str();
    let mut connection = daemon_connection().await;

    // The listing first, whatever was asked: the pre-daemon command looked for
    // a store file before it read the action, so an account that has never
    // queued anything gets one sentence and exit 0 from all three subcommands.
    let listing: mp_protocol::send::OutboxListing = typed_call(
        &mut connection,
        account,
        "send.outbox_list",
        serde_json::json!({"account": account}),
    )
    .await?;
    if let OutboxAction::List { json: true } = action {
        println!("{}", serde_json::to_string_pretty(&listing)?);
        return Ok(());
    }
    if !listing.ever_used {
        print_lines(&mp_client::format::outbox_cli_lines(&listing));
        return Ok(());
    }

    match action {
        OutboxAction::List { .. } => print_lines(&mp_client::format::outbox_cli_lines(&listing)),
        OutboxAction::Discard { id } => {
            let result = daemon_try_call(
                &mut connection,
                "send.outbox_discard",
                serde_json::json!({"account": account, "row_id": id}),
            )
            .await
            .map_err(|e| refusal(account, e))?;
            print_lines(&[mp_client::format::outbox_discarded_line(
                id,
                wire_str(&result["message_id"]),
                listing.rows.iter().find(|row| row.id == id),
            )]);
        }
        OutboxAction::Retry { id } => {
            if let Some(warning) = listing
                .rows
                .iter()
                .find(|row| row.id == id)
                .and_then(mp_client::format::outbox_retry_warning)
            {
                print_lines(&[warning]);
            }
            // A client that follows its own operation has to be a subscriber
            // first: the finished event reaches bootstrapped connections only.
            daemon_call(&mut connection, "state.bootstrap", serde_json::json!({})).await;
            let started = daemon_try_call(
                &mut connection,
                "send.outbox_retry",
                serde_json::json!({"account": account, "row_id": id}),
            )
            .await
            .map_err(|e| refusal(account, e))?;
            let operation = wire_str(&started["operation_id"]).to_string();
            let outcome: mp_protocol::send::OutboxRetryOutcome =
                match await_operation(&mut connection, &operation, |_| {}).await {
                    Settled::Done(result) => serde_json::from_value(result)
                        .context("reading the daemon's send.outbox_retry answer")?,
                    Settled::Failed(message) => return Err(anyhow!("{message}")),
                };
            print_lines(&mp_client::format::outbox_retry_lines(&outcome));
        }
    }
    Ok(())
}

/// Print rendered lines, putting back the colour `mp_client::format` does not
/// carry: a glyph's colour is a terminal's business and a GUI has neither.
fn print_lines(lines: &[String]) {
    for line in lines {
        println!("{}", paint(line));
    }
}

/// What a command that hands back a selector or a path prints: `decorated`
/// (`✓ <selector>`, possibly over several lines) on a terminal, and only the
/// bare `value` when stdout is a pipe or a file (#0144).
///
/// The bare form is what makes `sel=$(mp draft new x) && mp draft path "$sel"` work: a
/// captured check mark is not part of any selector, and `mp draft path` refused the
/// whole string as one with an empty segment.
fn hand_back(decorated: &str, value: &str) {
    println!(
        "{}",
        handed_back(std::io::stdout().is_terminal(), decorated, value)
    );
}

/// The text [`hand_back`] prints, with the terminal check made by the caller.
fn handed_back<'a>(terminal: bool, decorated: &'a str, value: &'a str) -> &'a str {
    if terminal {
        decorated
    } else {
        value
    }
}

/// `mp event create` on an account without a server calendar (PERSO-437): an
/// iMIP calendar invitation (`METHOD:REQUEST`) mailed to the attendees.
///
/// The preview, the `UID` in it and the confirmation are the client's, because
/// a daemon has no stdin and a user who reads `UID: x` must be sent `UID: x`;
/// the `VEVENT`, the MIME tree and the durable submission are `send.invite`'s.
/// Both sides validate through one [`mailypoppins::invite::plan_invite`], so
/// the refusals arrive in the order the user has always met them in and the
/// Graph refusal (`ANO-4`) is made before anything is previewed.
async fn run_send_invite(
    account_config: &mailypoppins::config::AccountConfig,
    signature: serde_json::Value,
    request: mailypoppins::invite::InviteRequest,
    uid: Option<&str>,
    yes: bool,
) -> Result<()> {
    let plan = mailypoppins::invite::plan_invite(account_config, &request, uid)?;
    let spec = &plan.spec;
    // Connected before the preview: an invitation the user declines is still a
    // run that answered from the daemon, and `ANO-4` is refused above this line
    // so a Graph account costs no session.
    let mut connection = daemon_connection().await;

    println!("{}", "--- Invite Preview ---".bold());
    println!("  {} {}", "Summary:".yellow(), plan.subject);
    println!("  {} {}", "Organizer:".green(), spec.organizer);
    println!("  {} {}", "Attendees:".green(), spec.attendees.join(", "));
    println!("  {} {}", "When:".blue(), spec.span.describe());
    if let Some(loc) = spec.location.as_deref() {
        println!("  {} {}", "Location:".blue(), loc);
    }
    println!("  {} {}", "UID:".dimmed(), spec.uid);
    if uid.is_some() {
        println!(
            "  {} {} (update of the invitation with this UID)",
            "Sequence:".dimmed(),
            spec.sequence
        );
    }
    println!("{}", "---".dimmed());

    if !yes && !prompt_confirmation("Send this invitation?") {
        println!("{}", mp_client::format::CANCELLED_LINE);
        return Ok(());
    }
    println!("Sending invitation...");

    let mut params = serde_json::json!({
        "account": account_config.name,
        "to": request.to,
        "cc": request.cc,
        "subject": request.subject,
        "start": request.start,
        "end": request.end,
        "duration": request.duration,
        "location": request.location,
        "description": request.description,
        // The UID the preview above printed, so what the user read is what goes
        // out; the daemon mints one only when a client previewed nothing.
        "uid": spec.uid,
    });
    // Only an update names a sequence, and only `--zone` and `--all-day` a
    // zone and the all-day check, so a call without them is the one a daemon
    // from before they existed also takes.
    if let Some(sequence) = request.sequence {
        params["sequence"] = serde_json::json!(sequence);
    }
    if let Some(zone) = &request.zone {
        params["zone"] = serde_json::json!(zone);
    }
    if let Some(all_day) = request.all_day {
        params["all_day"] = serde_json::json!(all_day);
    }
    params = with_params(params, signature);

    daemon_call(&mut connection, "state.bootstrap", serde_json::json!({})).await;
    let started = daemon_try_call(&mut connection, "send.invite", params)
        .await
        .map_err(|e| refusal(&account_config.name, e))?;
    let operation = wire_str(&started["operation_id"]).to_string();
    let outcome: mp_protocol::send::SendOutcome =
        match await_operation(&mut connection, &operation, |_| {}).await {
            Settled::Done(result) => {
                serde_json::from_value(result).context("reading the daemon's send.invite answer")?
            }
            Settled::Failed(message) => return Err(anyhow!("{message}")),
        };

    for recipient in &outcome.recipients {
        if recipient.delivered {
            println!(
                "  {} {} ({})",
                "\u{2713}".green(),
                recipient.address,
                recipient.role
            );
        } else {
            println!(
                "  {} {} ({}): {}",
                "\u{2717}".red(),
                recipient.address,
                recipient.role,
                recipient.error.as_deref().unwrap_or("unknown error")
            );
        }
    }
    let delivered = outcome.recipients.iter().filter(|r| r.delivered).count();
    if delivered == 0 {
        return Err(anyhow!(
            "Failed to send invitation to all {} recipient(s)",
            outcome.recipients.len()
        ));
    }
    if delivered == outcome.recipients.len() {
        println!(
            "{} Invitation sent to all {} recipient(s) [{}]",
            "\u{2713}".green().bold(),
            outcome.recipients.len(),
            outcome.status_line
        );
    } else {
        println!(
            "{} Partial send: {} succeeded, {} failed",
            "\u{26a0}".yellow().bold(),
            delivered,
            outcome.recipients.len() - delivered
        );
    }
    Ok(())
}

/// `mp draft send <selector>`: the preview and the prompt here, the send there.
///
/// `draft.preview` is what resolves the selector, so the echoed line and the
/// refusal of a draft that does not validate are the daemon's answers rendered
/// locally, exactly as the bare-selector dry run is (P4-U6).
async fn routed_send(
    account_config: &mailypoppins::config::AccountConfig,
    selector: &str,
    yes: bool,
) -> Result<()> {
    let account = account_config.name.as_str();
    // Parsed here, because the sentence a selector with no account earns is the
    // parser's and predates the daemon: sending an empty account name across
    // the socket would answer it with `account_unknown` instead.
    let query = mailypoppins::selector::parse_in(selector, Namespace::Drafts, account, None)?;
    let mut connection = daemon_connection().await;
    let preview: mp_protocol::draft::DraftPreview = typed_call(
        &mut connection,
        account,
        "draft.preview",
        serde_json::json!({"account": account, "id": query.key}),
    )
    .await?;
    println!("{} {}", "\u{2192}".dimmed(), preview.selector);
    if let Some(error) = preview.error.as_deref() {
        return Err(anyhow!("{error}"));
    }

    // Which transport carries it is the account's business (#0058); what is
    // decided here is only how the message is shown before it goes.
    let is_graph = account_config.auth_method == AuthMethod::Graph;
    if is_graph {
        // Simplified: the Graph path needs no SMTP configuration to preview.
        println!("{}", "--- Email Preview ---".bold());
        println!(
            "  {} {}",
            "To:".green(),
            preview.to.as_deref().unwrap_or("(none)")
        );
        if let Some(cc) = preview.cc.as_deref() {
            println!("  {} {}", "Cc:".blue(), cc);
        }
        if let Some(bcc) = preview.bcc.as_deref() {
            println!("  {} {}", "Bcc:".blue(), bcc);
        }
        println!("  {} {}", "Subject:".yellow(), preview.subject);
        println!("{}", "---".dimmed());
    } else {
        print!("{}", mailypoppins::draft_cmd::render_send_preview(&preview));
    }

    if !yes && !prompt_confirmation("Send this email?") {
        println!("{}", mp_client::format::CANCELLED_LINE);
        return Ok(());
    }
    println!(
        "{}",
        if is_graph {
            "Sending via Graph API..."
        } else {
            "Sending email..."
        }
    );

    daemon_call(&mut connection, "state.bootstrap", serde_json::json!({})).await;
    let started = daemon_try_call(
        &mut connection,
        "send.draft",
        serde_json::json!({"account": account, "id": preview.id}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    let operation = wire_str(&started["operation_id"]).to_string();
    let outcome: mp_protocol::send::SendOutcome =
        match await_operation(&mut connection, &operation, |_| {}).await {
            Settled::Done(result) => {
                serde_json::from_value(result).context("reading the daemon's send.draft answer")?
            }
            Settled::Failed(message) => return Err(anyhow!("{message}")),
        };

    let delivered = outcome.recipients.iter().filter(|r| r.delivered).count();
    if is_graph {
        if delivered == 0 {
            return Err(anyhow!(
                "{}",
                outcome
                    .recipients
                    .iter()
                    .find_map(|r| r.error.clone())
                    .unwrap_or_else(|| "Graph send failed".to_string())
            ));
        }
        if let Some(error) = outcome.settle_error.as_deref() {
            println!(
                "{} (sent but failed to retire draft: {error})",
                "\u{26a0}".yellow()
            );
        }
        println!(
            "{} Email sent successfully via Graph API [{}]",
            "\u{2713}".green().bold(),
            outcome.status_line
        );
        return Ok(());
    }

    print_lines(&mp_client::format::send_cli_lines(&outcome));
    if delivered == 0 {
        // A send the outbox retries on its own is not sent yet rather than
        // failed (PERSO-330), and still no success for a script to go on
        // from.
        return Err(match outcome.retry_until {
            Some(_) => anyhow!(
                "Not sent yet to any of the {} recipient(s); it waits in the outbox",
                outcome.recipients.len()
            ),
            None => anyhow!(
                "Failed to send to all {} recipient(s)",
                outcome.recipients.len()
            ),
        });
    }
    Ok(())
}

/// `mp draft send-approved`: the batch listing and the prompt here, the sends there.
///
/// The listing comes from `draft.list`, which is the family whose subject is
/// the drafts directory, and the file name it prints is the one field of that
/// listing a send path has any business with.
async fn routed_send_approved(
    account_config: &mailypoppins::config::AccountConfig,
    yes: bool,
) -> Result<()> {
    let account = account_config.name.as_str();
    // The pre-daemon loop loaded a transport per account and said so when it
    // could not. The line is the user's; the load behind it goes with the rest
    // of the client's transport handling in P4-U15.
    // A Graph account has no SMTP transport by design, nor has an account
    // whose one server is its calendar's (PERSO-318), so there is nothing to
    // warn about.
    if account_config.auth_method != AuthMethod::Graph && !account_config.syncs_only_a_calendar() {
        if let Err(e) = SmtpConfig::load(account_config) {
            eprintln!("{} Could not load SMTP config: {}", "\u{26a0}".yellow(), e);
        }
    }
    let mut connection = daemon_connection().await;
    let listing: mp_protocol::draft::DraftListing = typed_call(
        &mut connection,
        account,
        "draft.list",
        serde_json::json!({"account": account, "status": "approved"}),
    )
    .await?;
    let approved: Vec<&mp_protocol::draft::DraftEntry> =
        listing.drafts.iter().filter(|entry| entry.valid).collect();
    if approved.is_empty() {
        println!("No approved drafts for {account}");
        return Ok(());
    }

    println!(
        "\n{} approved email(s) found:\n",
        approved.len().to_string().bold()
    );
    for entry in &approved {
        println!(
            "  {} -> {}",
            std::path::Path::new(&entry.path)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            entry.to.as_deref().unwrap_or("(bcc only)")
        );
    }
    if !yes
        && !prompt_confirmation(&format!(
            "\nSend all {} emails for {account}?",
            approved.len()
        ))
    {
        println!("{}", mp_client::format::CANCELLED_LINE);
        return Ok(());
    }

    daemon_call(&mut connection, "state.bootstrap", serde_json::json!({})).await;
    let started = daemon_try_call(
        &mut connection,
        "send.approved",
        serde_json::json!({"account": account}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    let operation = wire_str(&started["operation_id"]).to_string();
    let mut batch = BatchLines::new(&approved, io::stdout().is_terminal(), io::stdout());
    // Matched here rather than through `await_operation`: a daemon that dies
    // mid-batch ends the run through `daemon_unavailable`, which exits without
    // running a destructor, so the half line a terminal has open is closed
    // first and the diagnostic does not read as that draft's outcome.
    let settled = connection
        .await_operation(&operation, |payload| {
            let pieces = batch.progress(payload);
            batch.emit(&pieces);
        })
        .await;
    let outcome: mp_protocol::send::ApprovedOutcome = match settled {
        Ok(Settled::Done(result)) => {
            serde_json::from_value(result).context("reading the daemon's send.approved answer")?
        }
        Ok(Settled::Failed(message)) => return Err(anyhow!("{message}")),
        Err(_) => {
            drop(batch);
            daemon_went_away("the connection closed with an operation still running")
        }
    };

    let pieces = batch.settle(&outcome);
    batch.emit(&pieces);
    drop(batch);
    println!(
        "\n{}",
        paint(&mp_client::format::send_approved_summary(&outcome))
    );
    Ok(())
}

/// One thing [`BatchLines`] has `mp draft send-approved` print.
#[derive(Clone, Debug, PartialEq, Eq)]
enum BatchPiece {
    /// `Sending to <to>... `, left open while the draft is sent.
    Opened(String),
    /// The draft's line, closing the one left open.
    Closed(String),
    /// `Sending to <to>... <line>`, whole.
    Whole(String, String),
}

/// The per-draft lines of `mp draft send-approved`, printed as the batch goes
/// (PERSO-223) rather than once it has settled.
///
/// The daemon reports each draft twice: phase `draft` with its selector before
/// the send, and phase `draft_done` with its `SendOutcome` once it settled, a
/// failure included, which renders through the same
/// [`send_approved_line`](mp_client::format::send_approved_line) as the
/// settle. The line is the detail; the summary after the batch carries only
/// the counts, so nothing is said twice.
///
/// On a terminal the `Sending to …` half appears when the draft starts and the
/// line completes it when it settles, as the pre-daemon binary printed it. Off
/// a terminal each line is written whole when its draft settles, so a pipe or
/// a log never holds half a line; the bytes are the same either way.
///
/// A daemon that predates `draft_done` reports none, and then every line not
/// yet printed is printed at the settle, as before; the half line a terminal
/// opened for the first draft is completed there rather than left dangling,
/// and no other is opened until a `draft_done` has proved the daemon sends
/// them. The client cannot know before the first draft settles: the protocol
/// version did not move and the capability list names methods, so a terminal
/// opens the first half line either way.
///
/// Whichever way the batch ends, a half line it left open is closed: the
/// settle closes it with the draft's line, and dropping the printer (a failed
/// or cancelled operation, an error return, a panic) ends it with a newline,
/// so whatever is printed next does not read as that draft's outcome. The one
/// exit that runs no destructor, the daemon dying under the batch, drops it
/// explicitly first.
struct BatchLines<'a, W: Write> {
    approved: &'a [&'a mp_protocol::draft::DraftEntry],
    terminal: bool,
    /// Where the lines go: stdout, or a buffer in a test.
    out: W,
    /// The selector each `draft` report named, by its index in the batch.
    started: Vec<Option<String>>,
    /// The index whose half line is on screen.
    open: Option<usize>,
    /// The indices whose line is printed.
    printed: Vec<bool>,
    /// Whether the daemon has sent a `draft_done`.
    reports_done: bool,
}

impl<W: Write> Drop for BatchLines<'_, W> {
    fn drop(&mut self) {
        if self.open.take().is_some() {
            let _ = writeln!(self.out);
            let _ = self.out.flush();
        }
    }
}

impl<'a, W: Write> BatchLines<'a, W> {
    fn new(approved: &'a [&'a mp_protocol::draft::DraftEntry], terminal: bool, out: W) -> Self {
        BatchLines {
            approved,
            terminal,
            out,
            started: Vec::new(),
            open: None,
            printed: Vec::new(),
            reports_done: false,
        }
    }

    /// The recipient the listing named for `selector`, because it is the
    /// listing the user just read: the outcome names addresses, not the `to:`
    /// line.
    fn to_of(&self, selector: Option<&str>) -> String {
        selector
            .and_then(|selector| {
                self.approved
                    .iter()
                    .find(|entry| entry.selector == selector)
            })
            .and_then(|entry| entry.to.as_deref())
            .unwrap_or("(bcc only)")
            .to_string()
    }

    /// Print what [`BatchLines::progress`] or [`BatchLines::settle`]
    /// produced, flushing an open line so a terminal shows it while the draft
    /// is sent. A write error is not the batch's to report: the sends went out
    /// whether or not their lines could be printed.
    fn emit(&mut self, pieces: &[BatchPiece]) {
        for piece in pieces {
            let _ = match piece {
                BatchPiece::Opened(to) => write!(self.out, "Sending to {to}... "),
                BatchPiece::Closed(line) => writeln!(self.out, "{}", paint(line)),
                BatchPiece::Whole(to, line) => {
                    writeln!(self.out, "Sending to {to}... {}", paint(line))
                }
            };
        }
        let _ = self.out.flush();
    }

    fn mark(&mut self, index: usize) {
        if self.printed.len() <= index {
            self.printed.resize(index + 1, false);
        }
        self.printed[index] = true;
    }

    /// The line for draft `index`: closing its half line when it is the one
    /// open, whole otherwise.
    fn close(&mut self, index: usize, selector: Option<&str>, line: String) -> BatchPiece {
        self.mark(index);
        if self.open == Some(index) {
            self.open = None;
            BatchPiece::Closed(line)
        } else {
            BatchPiece::Whole(self.to_of(selector), line)
        }
    }

    /// What one `operation.progress` of the batch prints.
    fn progress(&mut self, payload: &serde_json::Value) -> Vec<BatchPiece> {
        let Some(done) = payload["done"].as_u64().map(|done| done as usize) else {
            return Vec::new();
        };
        match payload["phase"].as_str() {
            Some("draft") => {
                if self.started.len() <= done {
                    self.started.resize(done + 1, None);
                }
                let selector = payload["message"].as_str().map(str::to_string);
                self.started[done] = selector.clone();
                if self.terminal && self.open.is_none() && (done == 0 || self.reports_done) {
                    self.open = Some(done);
                    return vec![BatchPiece::Opened(self.to_of(selector.as_deref()))];
                }
                Vec::new()
            }
            Some("draft_done") if done > 0 => {
                // The draft's result, rendered with the formatter the settle
                // uses, so the line is the client's wording whatever daemon
                // sent it. A report without one (a build that sent only a
                // line) is left for the settle.
                let Some(result) = payload.get("outcome").and_then(|outcome| {
                    serde_json::from_value::<mp_protocol::send::SendOutcome>(outcome.clone()).ok()
                }) else {
                    return Vec::new();
                };
                self.reports_done = true;
                let index = done - 1;
                let line = mp_client::format::send_approved_line(&result);
                let selector = self
                    .started
                    .get(index)
                    .cloned()
                    .flatten()
                    .or(result.selector.clone());
                vec![self.close(index, selector.as_deref(), line)]
            }
            _ => Vec::new(),
        }
    }

    /// The lines the batch's progress did not print, from the settled outcome.
    fn settle(&mut self, outcome: &mp_protocol::send::ApprovedOutcome) -> Vec<BatchPiece> {
        let mut pieces = Vec::new();
        for (index, result) in outcome.results.iter().enumerate() {
            if self.printed.get(index).copied().unwrap_or(false) {
                continue;
            }
            let line = mp_client::format::send_approved_line(result);
            pieces.push(self.close(index, result.selector.as_deref(), line));
        }
        pieces
    }
}

// ---------------------------------------------------------------------------
// The selector edge (#0050)
// ---------------------------------------------------------------------------

/// `--status` values for `mp draft list`. A closed set rather than a free string, so
/// a typo is a clap error instead of an empty listing.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
enum DraftStatusFilter {
    Draft,
    Approved,
    Sent,
}

impl DraftStatusFilter {
    fn as_str(self) -> &'static str {
        match self {
            DraftStatusFilter::Draft => "draft",
            DraftStatusFilter::Approved => "approved",
            DraftStatusFilter::Sent => "sent",
        }
    }
}

/// The refusal of a read against an account with nothing to read, which a
/// routed command raises when the daemon answers `account_not_ready`.
fn no_received_store(account: &str) -> anyhow::Error {
    anyhow!(
        "{account} has no local store yet, so no received mail can be addressed; \
         run `mp sync` first"
    )
}

/// Whether a `mp mail delete` argument names a draft rather than received mail.
///
/// Dispatch is on the selector shape (#0073 scope item 1), not a second
/// command: a fully qualified drafts selector carries the reserved `drafts`
/// mailbox segment, and `--mailbox drafts` names it beside an elided selector.
/// Anything else is received mail, whose namespace `resolve_received_arg`
/// enforces.
fn is_drafts_selector(selector: &str, mailbox: Option<&str>) -> Result<bool> {
    if mailbox == Some(mailypoppins::selector::DRAFTS_MAILBOX) {
        return Ok(true);
    }
    let parts = mailypoppins::selector::parse(selector)?;
    Ok(parts.mailbox.as_deref() == Some(mailypoppins::selector::DRAFTS_MAILBOX))
}

/// The account's mailboxes as the daemon's `mailbox.list` answers them: the
/// sidebar hierarchy every client reads, with every folder the server lists
/// (#0141), so a `--mailbox` the config never names still resolves.
async fn daemon_mailboxes(
    connection: &mut mp_client::Connection,
    account: &str,
) -> Result<Vec<mp_protocol::state::MailboxRow>> {
    let answer = daemon_try_call(
        connection,
        "mailbox.list",
        mp_client::queries::mailbox_list_params(account),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    Ok(mp_client::queries::decode_mailbox_rows(&answer))
}

/// The mailboxes a listing covers: the one `--mailbox` names, or every mailbox
/// of the account but drafts.
///
/// A name matches a store key, then a sidebar label, then a server name,
/// case-insensitively ([`mp_protocol::state::pick_mailbox`], as the daemon
/// resolves it), and an unknown one is an error naming what it could have been
/// rather than an empty result.
fn select_mailboxes(
    account: &str,
    rows: Vec<mp_protocol::state::MailboxRow>,
    mailbox: Option<&str>,
) -> Result<Vec<mp_protocol::state::MailboxRow>> {
    let mailboxes: Vec<_> = rows
        .into_iter()
        .filter(|m| m.slug != mailypoppins::selector::DRAFTS_MAILBOX)
        .collect();
    let Some(want) = mailbox else {
        return Ok(mailboxes);
    };
    if let Some(hit) =
        mp_protocol::state::pick_mailbox(&mailboxes, want, mp_protocol::state::MailboxRow::names)
    {
        return Ok(vec![hit.clone()]);
    }
    let known = mailboxes
        .iter()
        .map(|m| m.slug.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    Err(anyhow!(
        "'{want}' is not a mailbox of {account} (known: {known})"
    ))
}

/// How long a routed command waits for the daemon, per call; the same budget as
/// one connect-and-handshake ([`mailypoppins::daemon::client::CONNECT_TIMEOUT`]),
/// which bounds the session setup rather than a call on it.
const DAEMON_TIMEOUT: std::time::Duration = mailypoppins::daemon::client::CONNECT_TIMEOUT;

/// How long a routed *mutation* waits for the daemon.
///
/// Ten seconds is right for a store read and wrong for `message.archive`: the
/// daemon commits the row change and drains the owed server op before it
/// answers (#0039), so the call spans a round trip to the mail server. A client
/// that gave up at ten seconds would exit 4 over work the daemon went on to
/// finish, which is the one answer a mutation may never give.
const DAEMON_MUTATION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// How long a routed *server query* waits for the daemon: `mp mailbox list`
/// and `mp mail search`, whose work is a session on the mail server rather than a
/// store read (P4-U10). The pre-daemon binary waited as long as the server
/// took; this is the same order of magnitude as a mutation's round trip.
const DAEMON_SERVER_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(300);

/// Connect to the local daemon and complete the handshake, or end the run.
///
/// One line, on purpose: the policy lives in
/// [`mailypoppins::daemon::client::client_session`], which is the single door
/// every command reaching the daemon goes through from P4-U4 on. It starts a
/// daemon on demand when none is listening, waits a bounded time for it, and
/// exits 4 naming the socket and `mp daemon run` when that fails. It never
/// falls back: a command that asked for the daemon and quietly answered from
/// this process would let the user believe the daemon did the work.
async fn daemon_connection() -> mp_client::Connection {
    mailypoppins::daemon::client::client_session().await
}

/// One call on a routed command's connection.
///
/// A refusal the daemon spelled out (an unknown account, a mailbox that is not
/// one) is an ordinary command failure and exits 1; a daemon that stops
/// answering is exit 4, the same code as one that was never there.
async fn daemon_call(
    connection: &mut mp_client::Connection,
    method: &str,
    params: serde_json::Value,
) -> serde_json::Value {
    match daemon_try_call(connection, method, params).await {
        Ok(result) => result,
        Err(error) => {
            eprintln!("{} {}", "\u{2717}".red(), error.message);
            std::process::exit(1);
        }
    }
}

/// One call whose refusal the caller answers for.
///
/// A daemon that stops answering is still exit 4 here, the same code as one that
/// was never there, because that is a fact about the daemon rather than about
/// the command. Everything the daemon spelled out comes back typed, so a
/// migrated command can raise the error its pre-daemon self raised instead of
/// printing a refusal in a shape no user has seen before.
async fn daemon_try_call(
    connection: &mut mp_client::Connection,
    method: &str,
    params: serde_json::Value,
) -> std::result::Result<serde_json::Value, mp_protocol::RpcError> {
    daemon_try_call_within(connection, method, params, DAEMON_TIMEOUT).await
}

/// [`daemon_try_call`] under a budget of the caller's choosing, for the calls
/// whose work is not a store read.
async fn daemon_try_call_within(
    connection: &mut mp_client::Connection,
    method: &str,
    params: serde_json::Value,
    budget: std::time::Duration,
) -> std::result::Result<serde_json::Value, mp_protocol::RpcError> {
    match connection
        .call_awaiting_open(method, params, budget, note_opening)
        .await
    {
        Ok(result) => Ok(result),
        Err(mp_client::ClientError::Rpc(error)) => Err(error),
        Err(e) => unanswered(method, e),
    }
}

/// Start one operation and follow it to its end, waiting out an account the
/// daemon is still opening as [`daemon_try_call_within`] does.
async fn run_operation_awaiting_open(
    connection: &mut mp_client::Connection,
    method: &str,
    params: serde_json::Value,
    budget: std::time::Duration,
) -> std::result::Result<Settled, mp_client::ClientError> {
    let started = connection
        .call_awaiting_open(method, params, budget, note_opening)
        .await?;
    connection.settle(&started).await
}

/// The line a routed command prints once on stderr while it waits for the
/// daemon to open `account`'s store (PERSO-109): right after a daemon start, a
/// large store's integrity check takes seconds, and a command that said
/// nothing would look hung. A store that opens within a second costs no line.
fn note_opening(account: &str) {
    eprintln!("{account} is still opening its store, waiting");
}

/// Wait until the daemon has opened the store of every configured account,
/// for a read over every account at once (PERSO-109).
///
/// `calendar.list`, `calendar.view` and `calendar.reminders` with no account
/// leave out an account still opening rather than refusing the whole read, so
/// the wait [`daemon_try_call_within`] does for one named account never
/// starts, and a command run right after a daemon start would print a
/// calendar without that account. `account.list` is asked every
/// [`mp_client::OPENING_POLL`] until no account is `opening`, saying which one
/// it waits for once after [`mp_client::OPENING_NOTICE_AFTER`]; past
/// [`mp_client::OPENING_WAIT`] the read goes ahead with the accounts that are
/// open.
async fn await_every_store_open(connection: &mut mp_client::Connection) {
    let began = std::time::Instant::now();
    let mut told = false;
    loop {
        let Ok(listed) = daemon_try_call(connection, "account.list", serde_json::json!({})).await
        else {
            return;
        };
        let opening = listed["accounts"]
            .as_array()
            .and_then(|accounts| accounts.iter().find(|a| a["state"] == "opening"))
            .and_then(|account| account["name"].as_str())
            .map(str::to_string);
        let Some(account) = opening else {
            return;
        };
        let waited = began.elapsed();
        if waited >= mp_client::OPENING_WAIT {
            return;
        }
        if !told && waited >= mp_client::OPENING_NOTICE_AFTER {
            note_opening(&account);
            told = true;
        }
        tokio::time::sleep(mp_client::OPENING_POLL).await;
    }
}

/// The exit-4 diagnostic for a call that got no answer at all, as opposed to a
/// refusal: `ClientError::Timeout` renders as "<method> went unanswered for
/// Ns", the sentence this path has always printed; a connection that closed
/// or failed under the call is a daemon that went away while the command ran
/// ([`daemon_went_away`]); anything else is the transport's own words after
/// the method.
fn unanswered(method: &str, error: mp_client::ClientError) -> ! {
    match error {
        e @ mp_client::ClientError::Timeout { .. } => daemon_unavailable(&e.to_string()),
        e @ (mp_client::ClientError::Closed | mp_client::ClientError::Io(_)) => {
            daemon_went_away(&format!("{method}: {e}"))
        }
        e => daemon_unavailable(&format!("{method}: {e}")),
    }
}

/// A refusal the daemon spelled out, as the error the command raises.
///
/// The bytes a user sees may not depend on which process did the looking, so
/// `account_not_ready` becomes the sentence a store-less read has always
/// produced and everything else travels as the daemon worded it. Both leave
/// through `main`'s own error path, which is where the pre-daemon binary
/// reported them.
fn refusal(account: &str, error: mp_protocol::RpcError) -> anyhow::Error {
    if error.code == mp_protocol::ErrorCode::AccountNotReady.code() {
        return no_received_store(account);
    }
    anyhow!("{}", error.message)
}

/// The exit-4 diagnostic of a routed command: why, where, and how to fix it.
fn daemon_unavailable(why: &str) -> ! {
    mailypoppins::daemon::client::unavailable(why, &mailypoppins::daemon::runtime::socket_path())
}

/// The exit-4 diagnostic of a routed command whose daemon went away while it
/// ran, which is safe to run again.
fn daemon_went_away(why: &str) -> ! {
    mailypoppins::daemon::client::went_away(why, mailypoppins::daemon::client::RUN_AGAIN)
}

/// `mp account list`, printed identically whether the entries were built here
/// or came off the wire.
fn render_accounts(entries: &[mailypoppins::daemon::methods::account::AccountEntry]) -> String {
    if entries.is_empty() {
        return "No accounts configured\n".to_string();
    }
    let width = entries.iter().map(|e| e.name.len()).max().unwrap_or(0);
    let mut out = String::new();
    for entry in entries {
        out.push_str(&format!(
            "{:width$}  {:5}  {}{}\n",
            entry.name,
            entry.backend,
            entry.state,
            if entry.default { "  (default)" } else { "" },
        ));
    }
    out
}

/// `mp account list --daemon`: the daemon's answer, rendered locally.
async fn routed_account_list() -> Vec<mailypoppins::daemon::methods::account::AccountEntry> {
    let mut connection = daemon_connection().await;
    let result = daemon_call(&mut connection, "account.list", serde_json::json!({})).await;
    result["accounts"]
        .as_array()
        .map(|accounts| {
            accounts
                .iter()
                .filter_map(mailypoppins::daemon::methods::account::from_json)
                .collect()
        })
        .unwrap_or_default()
}

/// `mp mail list`: which messages, in which order, and how many the mailbox
/// holds all come from the daemon.
///
/// One request after the handshake: `mailbox.list` with `messages` answers
/// every listed mailbox's rows under its label, the daemon resolving the
/// `--mailbox` name the way `message.list` does, so every folder the server
/// lists is reachable (#0141) and an unknown one is refused in the words it has
/// always been refused in.
///
/// A daemon older than the `messages` member answers the plain sidebar, which
/// is the first half of the older exchange: the name is then resolved here
/// through [`select_mailboxes`] and each mailbox read with its own
/// `message.list`, so a new `mp` costs such a daemon no request more than the
/// old one did.
///
/// The one answer must fit under the response cap where each `message.list`
/// had only its own mailbox to fit: a combined listing refused as
/// `frame_too_large` is asked again the older way, plain `mailbox.list` then
/// one `message.list` per mailbox, which prints what an older `mp` printed.
async fn routed_list_messages(
    account: &AccountConfig,
    mailbox: Option<&str>,
    limit: usize,
    json: bool,
) -> Result<()> {
    let mut connection = daemon_connection().await;
    let combined = daemon_try_call(
        &mut connection,
        "mailbox.list",
        serde_json::json!({
            "account": account.name,
            "mailbox": mailbox,
            "messages": {"limit": limit},
        }),
    )
    .await;
    let mut answer = match combined {
        Err(e) if e.code == mp_protocol::ErrorCode::FrameTooLarge.code() => daemon_try_call(
            &mut connection,
            "mailbox.list",
            mp_client::queries::mailbox_list_params(&account.name),
        )
        .await
        .map_err(|e| refusal(&account.name, e))?,
        answer => answer.map_err(|e| refusal(&account.name, e))?,
    };
    let listings = match answer.get_mut("listings").map(serde_json::Value::take) {
        Some(serde_json::Value::Array(listings)) => listings
            .into_iter()
            .map(|listing| {
                let slug = listing["mailbox"].as_str().unwrap_or_default().to_string();
                let label = listing["label"].as_str().unwrap_or_default().to_string();
                (slug, label, listing)
            })
            .collect::<Vec<_>>(),
        _ => {
            let rows = mp_client::queries::decode_mailbox_rows(&answer);
            let mut listings = Vec::new();
            for info in select_mailboxes(&account.name, rows, mailbox)? {
                let result = daemon_try_call(
                    &mut connection,
                    "message.list",
                    serde_json::json!({
                        "account": account.name,
                        "mailbox": info.slug,
                        "limit": limit,
                    }),
                )
                .await
                .map_err(|e| refusal(&account.name, e))?;
                listings.push((info.slug, info.label, result));
            }
            listings
        }
    };
    let mut groups = Vec::new();
    let mut listing = mailypoppins::read_cmd::MessageListingJson {
        account: account.name.clone(),
        mailboxes: Vec::new(),
        messages: Vec::new(),
    };
    for (slug, label, result) in listings {
        let total = result["total"].as_u64().unwrap_or_default() as usize;
        let messages = result["messages"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        if json {
            listing.messages.extend(messages.iter().map(|message| {
                mailypoppins::read_cmd::ListedMessage::from_wire(
                    &account.name,
                    &slug,
                    &mp_client::queries::row_from_wire(message),
                    None,
                )
            }));
            listing
                .mailboxes
                .push(mailypoppins::read_cmd::ListedMailbox {
                    mailbox: slug,
                    label,
                    total,
                    shown: messages.len(),
                });
            continue;
        }
        let rows = messages
            .iter()
            .map(|message| row_from_wire(&account.name, message, &slug))
            .collect();
        groups.push((label, total, rows));
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&listing)?);
        return Ok(());
    }
    print!(
        "{}",
        mailypoppins::read_cmd::render_list(&account.name, &groups)
    );
    Ok(())
}

/// One `message.list` entry as the row the renderer takes, with the selector
/// the daemon rendered for it (PERSO-244).
///
/// Decoded by `mp_client::queries::row_from_wire`, the one wire-row decoder
/// every client shares, and mapped onto the store row `render_list` takes.
/// Everything a listing prints comes off the wire, `date_display` included, so
/// the routed path opens no store of its own. The fields the mapping leaves
/// empty are the ones nothing in a listing reads: the store id, the other
/// recipients, the body blob, the thread. `flags` is rebuilt as the token
/// string the store holds, so `MessageRow::flags` parses it back into the same
/// three bits; the star is left off, as it always was on this path.
fn row_from_wire(
    account: &str,
    message: &serde_json::Value,
    mailbox: &str,
) -> mailypoppins::read_cmd::SelectedRow {
    selected_row(account, mp_client::queries::row_from_wire(message), mailbox)
}

/// [`store_row`], beside the selector the daemon rendered for the row: the
/// one that names its copy when its mailbox holds a twin (PERSO-244).
fn selected_row(
    account: &str,
    row: mp_protocol::listing::MessageListRow,
    mailbox: &str,
) -> mailypoppins::read_cmd::SelectedRow {
    let selector = mailypoppins::read_cmd::wire_selector(account, mailbox, &row);
    (selector, store_row(row, mailbox))
}

/// [`row_from_wire`]'s mapping, from a row already decoded.
fn store_row(
    row: mp_protocol::listing::MessageListRow,
    mailbox: &str,
) -> mailypoppins::store::read::MessageRow {
    let text = |value: String| Some(value).filter(|value| !value.is_empty());
    mailypoppins::store::read::MessageRow {
        id: 0,
        mailbox: mailbox.to_string(),
        uid: row.uid,
        message_id: row.message_id,
        from: text(row.from),
        to: None,
        cc: None,
        reply_to: None,
        bcc: None,
        subject: text(row.subject),
        date_display: text(row.date_display),
        flags: Some(
            MessageFlags {
                seen: row.flags.seen,
                answered: row.flags.answered,
                forwarded: row.flags.forwarded,
                flagged: false,
            }
            .to_flag_string(),
        ),
        has_attachments: row.has_attachments,
        body_blob: None,
        thread_id: None,
        is_invite: false,
    }
}

/// `mp mail show`: the record the daemon read, which is the record `--json` prints
/// and the record the text layout renders.
///
/// The selector crosses the socket unresolved, because resolving one needs the
/// store the client no longer has; which *account* it names stays a client-side
/// decision, since `Selector::parse` needs no store.
async fn routed_show(
    account: &AccountConfig,
    selector: &str,
    mailbox: Option<&str>,
) -> Result<mailypoppins::read_cmd::ShownMessage> {
    let mut connection = daemon_connection().await;
    let result = message_get_or_fetch(&mut connection, account, selector, mailbox, true).await?;
    serde_json::from_value(result).context("reading the daemon's message.get answer")
}

/// `message.get` for a selector, fetching the message first when the store
/// lacks it ([`fetch_on_miss`]).
async fn message_get_or_fetch(
    connection: &mut mp_client::Connection,
    account_config: &AccountConfig,
    selector: &str,
    mailbox: Option<&str>,
    body: bool,
) -> Result<serde_json::Value> {
    let account = account_config.name.as_str();
    fetch_on_miss(
        account_config,
        selector,
        mailbox,
        StandIn::Allowed,
        async |selector: &str, mailbox: Option<&str>| {
            let mut params = serde_json::json!({"account": account, "selector": selector});
            if let Some(mailbox) = mailbox {
                params["mailbox"] = serde_json::json!(mailbox);
            }
            // A one-shot command has nothing else to show while a body the
            // retention sweep evicted comes back from the server, so the
            // answer waits for it (PERSO-205), under a server query's budget.
            let budget = if body {
                params["wait_for_body"] = serde_json::json!(true);
                DAEMON_SERVER_TIMEOUT
            } else {
                params["body"] = serde_json::json!(false);
                DAEMON_TIMEOUT
            };
            daemon_try_call_within(connection, "message.get", params, budget)
                .await
                .map_err(|e| refusal(account, e))
        },
    )
    .await
}

/// Whether a command may act on the copy the store holds in another mailbox
/// than the one its selector names.
///
/// A read, a reply, a forward and an RSVP may: the copy is the same message
/// by `Message-ID`, so what they read or quote is the same. An archive, a move
/// and a delete may not, because the Inbox and Sent copies of a message sent to
/// oneself are two messages on the server, and moving or deleting the other
/// one is not what the selector asked for.
#[derive(Clone, Copy)]
enum StandIn {
    Allowed,
    Refused { verb: &'static str },
}

/// Run a command on a received selector, and when the store holds no row for
/// a selector that names its mailbox, `message.fetch` the message from the
/// server and run the command once more on the row the fetch settled on
/// (PERSO-155).
///
/// `mp mail search` without `--local` lists what the server holds, so the
/// selectors it prints include messages no sync stored (the reported case was
/// a sent message eleven months old), and every command that takes a received
/// selector refused exactly those with "no match". A miss is recognised by
/// the daemon's own sentence for it, minted by the same [`selector::not_found`]
/// the resolver raises, so any other refusal (an ambiguity, a malformed
/// selector, a message that is no invitation) is reported unchanged and
/// fetches nothing. A selector with no mailbox fetches nothing either: the
/// server has to be told which mailbox to search. One that names a mailbox is
/// handed to `message.fetch` whatever the mailbox, and a name the server does
/// not list is refused there, in the daemon's words (#0141).
///
/// The retry names the selector the fetch settled on, which is a copy the
/// store already held in another mailbox when there was one (`already_present`,
/// found by `Message-ID` with no server session); [`StandIn`] says whether the
/// command may act on that copy. The stderr notice says which of the two
/// happened, a download from the server or a copy the store holds elsewhere.
///
/// [`selector::not_found`]: mailypoppins::selector::not_found
async fn fetch_on_miss<T>(
    account_config: &AccountConfig,
    selector: &str,
    mailbox: Option<&str>,
    stand_in: StandIn,
    mut run: impl AsyncFnMut(&str, Option<&str>) -> Result<T>,
) -> Result<T> {
    let refused = match run(selector, mailbox).await {
        Ok(answer) => return Ok(answer),
        Err(refused) => refused,
    };
    let Some((mailbox_key, message_id)) =
        missing_from_store(account_config, selector, mailbox, &refused.to_string())
    else {
        return Err(refused);
    };

    // Which mailboxes a fetch may file a row under is the daemon's call, made
    // from the server's folder list (#0141): a hit from a folder the sidebar
    // leaves out (Proton's All Mail) is fetchable, as its `.eml` export and
    // its forward already are. A refusal carries the daemon's own reason,
    // whichever daemon answers: an older one that only knew the configured
    // mailboxes says so in its own words.
    let account = account_config.name.as_str();
    let mut session = operation_session().await;
    let fetched = match run_operation_awaiting_open(
        &mut session,
        "message.fetch",
        serde_json::json!({
            "account": account,
            "mailbox": mailbox_key,
            "message_id": message_id,
        }),
        DAEMON_TIMEOUT,
    )
    .await
    {
        Ok(Settled::Done(result)) => result,
        Ok(Settled::Failed(message)) => {
            bail!("{refused}, and fetching it from the server failed: {message}")
        }
        Err(mp_client::ClientError::Rpc(error))
            if error.code != mp_protocol::ErrorCode::AccountNotReady.code() =>
        {
            bail!(
                "{refused}, and the daemon will not fetch it: {}",
                error.message
            )
        }
        Err(mp_client::ClientError::Rpc(error)) => return Err(refusal(account, error)),
        Err(mp_client::ClientError::Closed) => {
            daemon_went_away("the connection closed with an operation still running")
        }
        Err(e) => unanswered("message.fetch", e),
    };
    let settled = wire_str(&fetched["selector"]).to_string();
    if fetched["already_present"].as_bool() == Some(true) {
        let held_in = wire_str(&fetched["mailbox"]);
        if let StandIn::Refused { verb } = stand_in {
            bail!(
                "{refused}; the store holds that message in {held_in} as {settled}, \
                 so {verb} that selector to act on that copy"
            );
        }
        eprintln!(
            "{} {} is not in the local store under that mailbox; the store holds it in {}",
            "\u{2139}".blue(),
            selector,
            held_in
        );
    } else {
        eprintln!(
            "{} {} was not in the local store; fetched it from the server",
            "\u{2139}".blue(),
            selector
        );
    }
    run(&settled, None).await
}

/// The mailbox and the `Message-ID` to fetch when `refused` is the store's
/// "no match" for a received `selector` that names its mailbox, else `None`.
///
/// The `Message-ID` goes back in angle brackets, the form a server and a sync
/// both carry: Graph keys the row's synthetic uid off that exact string, so the
/// bare selector key would land a row the next sync duplicates.
fn missing_from_store(
    account: &AccountConfig,
    selector: &str,
    mailbox: Option<&str>,
    refused: &str,
) -> Option<(String, String)> {
    let query =
        mailypoppins::selector::parse_in(selector, Namespace::Received, &account.name, mailbox)
            .ok()?;
    // A selector ending in a UID names one copy the store listed (PERSO-239):
    // a fetch by Message-ID cannot promise that copy, so its miss stands.
    if query.uid.is_some() || refused != mailypoppins::selector::not_found(&query).to_string() {
        return None;
    }
    // The selector's mailbox segment as typed: `message.fetch` resolves it on
    // the daemon, against the same catalogue a sync does (#0141).
    let mailbox = query.mailbox.clone()?;
    let key = mailypoppins::selector::message_key(&query.key);
    Some((mailbox, format!("<{key}>")))
}

/// `mp util dump-mailbox --json`: every selected account's envelope records, in the
/// dump's own order.
///
/// The accounts are called in ascending name order, which is the client's only
/// ordering duty: the dump's sort key opens with the account name, so
/// concatenating the answers reproduces the whole order. An account the daemon
/// cannot read contributes nothing rather than failing the run, exactly as
/// `dump::collect_records` skipped a store it could not open.
async fn routed_dump(
    accounts: &[AccountConfig],
    filter: &[String],
) -> Result<Vec<mailypoppins::dump::EnvelopeRecord>> {
    let mut names: Vec<&str> = accounts.iter().map(|a| a.name.as_str()).collect();
    names.sort_unstable();
    let mailbox = if filter.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::json!(filter)
    };

    let mut connection = daemon_connection().await;
    let mut records = Vec::new();
    for name in names {
        let params = serde_json::json!({
            "account": name,
            "projection": "envelope",
            "mailbox": mailbox,
        });
        match daemon_try_call(&mut connection, "message.list", params).await {
            Ok(result) => {
                let answered: Vec<mailypoppins::dump::EnvelopeRecord> =
                    serde_json::from_value(result["records"].clone())
                        .context("reading the daemon's envelope records")?;
                records.extend(answered);
            }
            Err(e) if e.code == mp_protocol::ErrorCode::AccountNotReady.code() => continue,
            Err(e) => return Err(refusal(name, e)),
        }
    }
    Ok(records)
}

/// `mp mail search --local`: the hits of the daemon's index read in `order`, which
/// the text listing maps onto store rows and `--json` prints as they came,
/// and the order the daemon answered in, which the listing names: a daemon
/// from before PERSO-273 ignores `order` and ranks by bm25.
///
/// The flags travel as the user typed them and the daemon builds the query with
/// `search::from_cli`, so one parser serves every backend. `body` is `--full`;
/// `body_query` is `--body`, because one key may not mean two things.
async fn routed_search(
    account: &str,
    query: &str,
    mailbox: Option<&str>,
    flags: &mailypoppins::search::Flags,
    limit: usize,
    order: mp_protocol::listing::SearchOrder,
    full: bool,
) -> Result<(
    Vec<mp_client::queries::SearchHit>,
    mp_protocol::listing::SearchOrder,
)> {
    let mut params = search_params(account, query, flags, limit, order);
    params["body"] = serde_json::json!(full);
    if let Some(mailbox) = mailbox {
        params["mailbox"] = serde_json::json!(mailbox);
    }

    let mut connection = daemon_connection().await;
    let result = daemon_try_call(&mut connection, "message.search", params)
        .await
        .map_err(|e| refusal(account, e))?;
    Ok((
        mp_client::queries::decode_search_hits(&result),
        mp_client::queries::decode_search_order(&result),
    ))
}

/// The parameters `message.search` and `message.search_server` share: the
/// query as typed, `mp mail search`'s flags under their wire names, the limit and
/// the order.
///
/// A flag the user did not give is left out rather than sent empty or
/// `false`: a daemon older than the field filters on `message.search_server`
/// refuses a key it does not know, so an `mp mail search` with no filter keeps
/// working against it until it restarts. The default order, newest, is the
/// daemon's own default and travels the same way.
fn search_params(
    account: &str,
    query: &str,
    flags: &mailypoppins::search::Flags,
    limit: usize,
    order: mp_protocol::listing::SearchOrder,
) -> serde_json::Value {
    let mut params = serde_json::json!({
        "account": account,
        "query": query,
        "limit": limit,
    });
    if order != mp_protocol::listing::SearchOrder::default() {
        params["order"] = serde_json::json!(order);
    }
    if flags.has_attachment {
        params["has_attachment"] = serde_json::json!(true);
    }
    for (key, value) in [
        ("from", &flags.from),
        ("to", &flags.to),
        ("cc", &flags.cc),
        ("subject", &flags.subject),
        ("body_query", &flags.body),
        ("filename", &flags.filename),
        ("after", &flags.after),
        ("before", &flags.before),
    ] {
        if let Some(value) = value {
            params[key] = serde_json::json!(value);
        }
    }
    params
}

/// `message.search_server`'s parameters: [`search_params`], and the one
/// mailbox `--mailbox` names. Without it no `mailboxes` key travels, so the
/// daemon runs its account-wide search (one query across every folder on
/// Graph), the request the TUI overlay and the desktop search bar send for
/// the same scope.
fn server_search_params(
    account: &str,
    query: &str,
    mailbox: Option<&str>,
    flags: &mailypoppins::search::Flags,
    limit: usize,
    order: mp_protocol::listing::SearchOrder,
) -> serde_json::Value {
    let mut params = search_params(account, query, flags, limit, order);
    if let Some(mailbox) = mailbox {
        params["mailboxes"] = serde_json::json!([mailbox]);
    }
    params
}

/// The event kind one hit of a `message.search_server` streams as.
const KIND_SERVER_SEARCH_HIT: &str = "message.server_hit";

/// `mp mail search` without `--local`: the daemon's `message.search_server`, which
/// the TUI overlay and the desktop search bar call too (`LST-06`, PERSO-175).
///
/// `params` is [`server_search_params`]' answer. `--limit` is the number of
/// hits the whole search answers with: the daemon asks every mailbox for its
/// first `limit` in `--sort` order (newest, or oldest), merges them in that
/// order, cuts them to `limit` and downloads only those.
/// The hits stream as events and are listed in the settle's `hit_order`, the
/// order every client lists them in (PERSO-273); what the settle says (the
/// store-coverage warning, the cut, the mailboxes the server refused) is
/// printed around them by [`mailypoppins::read_cmd::server_search_lines`].
///
/// `--mailbox` names any folder the server lists; without it the daemon
/// reads the query's own `in:`, and without that searches every folder the
/// account syncs on IMAP (#0141) and every folder at once on Graph, each hit
/// listed under its folder.
async fn routed_server_search(
    account_config: &AccountConfig,
    query: &str,
    params: serde_json::Value,
    full: bool,
    json: bool,
) -> Result<()> {
    let account = account_config.name.as_str();

    let mut connection = daemon_connection().await;
    // What a hit's mailbox label resolves to for its selector, which both
    // `--json` and the text listing carry; an account with no store yet has
    // no sidebar to resolve against, and its hits are listed without one.
    let rows = daemon_mailboxes(&mut connection, account)
        .await
        .unwrap_or_default();
    // A client that follows its own operation has to be a subscriber first:
    // the hits and the finish reach bootstrapped connections only.
    daemon_call(&mut connection, "state.bootstrap", serde_json::json!({})).await;
    // The daemon's words: a server search refuses an account with no server
    // as a sync of it does, which is not the store-less read `refusal` names.
    let started = daemon_try_call(&mut connection, "message.search_server", params)
        .await
        .map_err(|e| anyhow!("{}", e.message))?;

    let id = wire_str(&started["operation_id"]).to_string();
    let mut hits: Vec<(u64, mp_protocol::listing::ServerSearchHit)> = Vec::new();
    let settled = connection
        .await_operation_events(&id, |kind, payload| {
            if kind != KIND_SERVER_SEARCH_HIT {
                return;
            }
            match serde_json::from_value::<mp_protocol::listing::ServerSearchHitEvent>(
                payload.clone(),
            ) {
                Ok(event) => hits.push((event.seq, event.hit)),
                Err(e) => warn!("[search] a message.server_hit did not decode: {e}"),
            }
        })
        .await
        .unwrap_or_else(|_| daemon_went_away("the connection closed with a search still running"));
    let settled: mp_protocol::listing::ServerSearchSettled = match settled {
        Settled::Done(result) => serde_json::from_value(result)
            .context("reading the daemon's message.search_server settle")?,
        Settled::Failed(message) => bail!("{message}"),
    };

    let hits = settled.arrange(hits);
    // The hit names the mailbox by its sidebar label; the selector wants the
    // store's id, which every folder the sidebar lists has since #0141.
    let mailbox_key = |hit: &mp_protocol::listing::ServerSearchHit| {
        select_mailboxes(account, rows.clone(), Some(&hit.mailbox))
            .ok()
            .and_then(|hit| hit.into_iter().next())
            .map(|row| row.slug)
    };
    let lines = mailypoppins::read_cmd::server_search_lines(&settled, &hits, json);
    for line in &lines.before {
        eprintln!("{} {line}", "\u{26a0}".yellow());
    }
    if json {
        let results = mailypoppins::read_cmd::SearchResultsJson::server(
            account,
            query,
            &settled.local_terms,
            &settled.local_mailboxes,
            settled.truncated,
            hits.iter()
                .map(|hit| {
                    mailypoppins::read_cmd::ListedMessage::from_server_hit(
                        account,
                        mailbox_key(hit).as_deref(),
                        hit,
                        full,
                    )
                })
                .collect(),
        );
        println!("{}", serde_json::to_string_pretty(&results)?);
    } else if hits.is_empty() {
        println!(
            "{}",
            mailypoppins::read_cmd::no_server_results(&settled).yellow()
        );
    } else {
        let hits: Vec<_> = hits.iter().map(|hit| (hit, mailbox_key(hit))).collect();
        print!(
            "{}",
            mailypoppins::read_cmd::render_server_hits(
                account,
                &hits,
                full,
                settled.local_store_note().as_deref(),
            )
        );
    }
    if !json {
        if let Some(trailer) = &lines.trailer {
            println!("{trailer}");
        }
    }
    for line in &lines.after {
        eprintln!("{} {line}", "\u{26a0}".yellow());
    }
    Ok(())
}

/// One typed answer from the daemon, on an existing connection.
///
/// The refusal comes back as the error the command has always raised (see
/// [`refusal`]), so a routed failure reads exactly like the in-process one it
/// replaced.
async fn typed_call<T: serde::de::DeserializeOwned>(
    connection: &mut mp_client::Connection,
    account: &str,
    method: &str,
    params: serde_json::Value,
) -> Result<T> {
    let result = daemon_try_call(connection, method, params)
        .await
        .map_err(|e| refusal(account, e))?;
    serde_json::from_value(result).with_context(|| format!("reading the daemon's {method} answer"))
}

/// One typed answer from the daemon, on a connection of its own.
async fn draft_call<T: serde::de::DeserializeOwned>(
    account: &str,
    method: &str,
    params: serde_json::Value,
) -> Result<T> {
    let mut connection = daemon_connection().await;
    typed_call(&mut connection, account, method, params).await
}

/// The two signature flags, as the `draft.*` writers take them.
///
/// They travel rather than being resolved here: the daemon writes the file, so
/// the daemon splices the signature into the body, from the signatures
/// directory and the account's default.
fn signature_params(no_signature: bool, signature: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "no_signature": no_signature,
        "signature": signature,
    })
}

impl SignatureFlags {
    /// The flags as the `draft.*` writers take them.
    fn params(&self) -> serde_json::Value {
        signature_params(self.no_signature, self.signature.as_deref())
    }
}

/// Merge `extra`'s keys into `params`, which is how a call adds the signature
/// flags to its own parameters.
fn with_params(mut params: serde_json::Value, extra: serde_json::Value) -> serde_json::Value {
    if let (Some(target), Some(source)) = (params.as_object_mut(), extra.as_object()) {
        for (key, value) in source {
            target.insert(key.clone(), value.clone());
        }
    }
    params
}

/// `mp draft approve` and `mp draft unapprove`: resolve, then rewrite.
///
/// Two calls on one connection, because `draft.path` is what tells the client
/// the *previous* status and the rewrite's own four keys are frozen. A draft
/// already in the target status is left alone and reported, which is the `ℹ`
/// line; anything the daemon refuses (a sent draft) leaves through the error
/// path the command has always used.
async fn routed_mark(account: &str, selector: &str, approve: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    let location: mp_protocol::draft::DraftLocation = typed_call(
        &mut connection,
        account,
        "draft.path",
        serde_json::json!({"account": account, "selector": selector}),
    )
    .await?;

    let (method, target, already, done) = match approve {
        true => (
            "draft.approve",
            "approved",
            "is already approved",
            "approved",
        ),
        false => ("draft.demote", "draft", "is already a draft", "demoted"),
    };
    if location.status == target {
        hand_back(
            &format!("{} {} {already}", "\u{2139}".blue(), location.selector),
            &location.selector,
        );
        return Ok(());
    }
    daemon_try_call(
        &mut connection,
        method,
        serde_json::json!({"account": account, "id": location.id}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    hand_back(
        &format!("{} {done} {}", "\u{2713}".green(), location.selector),
        &location.selector,
    );
    Ok(())
}

/// `mp draft resolve`: settle a drafts-mirror conflict through `draft.resolve`
/// (PERSO-395) and hand back the selector of the draft that stays.
async fn routed_resolve(account: &str, selector: &str, keep: KeepSide) -> Result<()> {
    let mut connection = daemon_connection().await;
    let answer = daemon_try_call(
        &mut connection,
        "draft.resolve",
        serde_json::json!({"account": account, "selector": selector, "keep": keep.word()}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    let resolved: mp_protocol::draft::DraftResolved = serde_json::from_value(answer)
        .map_err(|e| anyhow!("the daemon's draft.resolve answer did not decode: {e}"))?;
    let went = match &resolved.dropped {
        Some(dropped) => {
            mailypoppins::selector::Selector::for_draft(&resolved.account, dropped).to_string()
        }
        None => "nothing".to_string(),
    };
    hand_back(
        &format!(
            "{} kept the {} text in {}; {went} went to drafts/.retired/",
            "\u{2713}".green(),
            resolved.kept,
            resolved.selector,
        ),
        &resolved.selector,
    );
    Ok(())
}

/// `mp draft reply` and `mp draft forward`: the draft the daemon built from a stored
/// message, and the message it names.
///
/// `as_attachment` is `mp draft forward --as-attachment` (PERSO-174): the daemon
/// attaches the source's `.eml`, which for a Graph row is a round trip to the
/// server, so that call waits as long as a server query does.
///
/// `extra` is the signature flags' and `--body-file`'s parameters.
async fn routed_from_source(
    account: &str,
    method: &str,
    selector: &str,
    mailbox: Option<&str>,
    all: bool,
    as_attachment: bool,
    extra: serde_json::Value,
) -> Result<mp_protocol::draft::DraftCreated> {
    let mut source = serde_json::json!({"selector": selector});
    if let Some(mailbox) = mailbox {
        source["mailbox"] = serde_json::json!(mailbox);
    }
    let mut params = with_params(
        serde_json::json!({"account": account, "source": source, "all": all}),
        extra,
    );
    if !as_attachment {
        return draft_call(account, method, params).await;
    }
    params["as_attachment"] = serde_json::json!(true);
    let mut connection = daemon_connection().await;
    let result = daemon_try_call_within(&mut connection, method, params, DAEMON_SERVER_TIMEOUT)
        .await
        .map_err(|e| refusal(account, e))?;
    serde_json::from_value(result).with_context(|| format!("reading the daemon's {method} answer"))
}

// ---------------------------------------------------------------------------
// The message-mutation slice, routed (P4-U8)
// ---------------------------------------------------------------------------

/// A string field of a daemon answer, which the shape says is there.
fn wire_str(value: &serde_json::Value) -> &str {
    value.as_str().unwrap_or_default()
}

/// `mp mail archive`, `mp mail move` and `mp mail delete` of received mail.
///
/// One call: the daemon resolves the selector, refuses in the command's own
/// words when it cannot, loads the account's credentials *before* it touches
/// the store, and then commits the row change and drains the op it owes the
/// server in one go (#0039). The synchronous UX is preserved because the
/// answer is the settled outcome rather than an acknowledgement.
///
/// `extra` carries the parameters one method needs beyond the address, which
/// is `destination` for `message.move`.
async fn routed_received_mutation(
    account: &str,
    method: &str,
    selector: &str,
    mailbox: Option<&str>,
    extra: &[(&str, &str)],
) -> Result<serde_json::Value> {
    let mut params = serde_json::json!({"account": account, "selector": selector});
    if let Some(mailbox) = mailbox {
        params["mailbox"] = serde_json::json!(mailbox);
    }
    for (key, value) in extra {
        params[*key] = serde_json::json!(value);
    }
    let mut connection = daemon_connection().await;
    daemon_try_call_within(&mut connection, method, params, DAEMON_MUTATION_TIMEOUT)
        .await
        .map_err(|e| refusal(account, e))
}

/// What `mp mail archive`, `mp mail move`, `mp mail delete` and
/// `mp draft delete` do to each of their selectors.
enum MessageAction<'a> {
    Archive,
    Move {
        destination: &'a str,
    },
    /// `mp mail delete`: received mail, server and store.
    Delete,
    /// `mp draft delete`: a local draft, file and index row.
    Discard {
        force: bool,
    },
}

impl MessageAction<'_> {
    /// The verb in a refusal, the stand-in's wording and the failure count.
    fn verb(&self) -> &'static str {
        match self {
            Self::Archive => "archive",
            Self::Move { .. } => "move",
            Self::Delete | Self::Discard { .. } => "delete",
        }
    }
}

/// Runs `action` on every selector, each resolved in its own account. One
/// selector keeps its error verbatim, as before several were accepted, since
/// the parity gates compare it byte for byte; with several, a refusal is
/// reported against its selector, the rest still run, as `rm` does, and the
/// exit is an error naming how many failed.
async fn act_on_selectors(
    action: &MessageAction<'_>,
    selectors: &[String],
    mailbox: Option<&str>,
    default: &AccountConfig,
    global: &GlobalConfig,
) -> Result<()> {
    if let [selector] = selectors {
        let done = act_on_one(action, selector, mailbox, default, global).await?;
        report_acted(action, &done);
        return Ok(());
    }
    let mut failed = 0;
    for selector in selectors {
        match act_on_one(action, selector, mailbox, default, global).await {
            Ok(done) => report_acted(action, &done),
            Err(error) => {
                failed += 1;
                eprintln!("{} {selector}: {error:#}", "\u{2717}".red());
            }
        }
    }
    if failed > 0 {
        anyhow::bail!("{failed} of {} {}s failed", selectors.len(), action.verb());
    }
    Ok(())
}

/// One selector of [`act_on_selectors`]: an archive or a move rewrites the
/// row and moves the message on its server, a delete of a drafts selector
/// discards the draft and of a received one deletes the message.
async fn act_on_one(
    action: &MessageAction<'_>,
    selector: &str,
    mailbox: Option<&str>,
    default: &AccountConfig,
    global: &GlobalConfig,
) -> Result<serde_json::Value> {
    // The server op and the row rewrite both belong to the selector's
    // account, so the store and the server credentials must be the
    // selector's, not `-A`'s (the #0073 follow-up bug).
    let account_config = account_for_selector(selector, default, global)?;
    let (method, extra): (&str, Vec<(&str, &str)>) = match action {
        MessageAction::Archive => ("message.archive", vec![]),
        // `mp mail archive` with a destination of the user's choosing (PERSO-235):
        // the same daemon call the TUI's `M` makes. The daemon resolves the
        // destination as a role, slug or label, so an unknown name is refused
        // there with the account's mailboxes listed.
        MessageAction::Move { destination } => {
            ("message.move", vec![("destination", *destination)])
        }
        MessageAction::Discard { force } => {
            // A received selector names its mailbox; a draft's is the
            // reserved one, or none at all for a bare draft id.
            let parts = mailypoppins::selector::parse(selector)?;
            if parts
                .mailbox
                .as_deref()
                .is_some_and(|mailbox| mailbox != mailypoppins::selector::DRAFTS_MAILBOX)
            {
                bail!(
                    "{selector} names received mail, not a draft; delete it with \
                     `mp mail delete {selector}`"
                );
            }
            // Drafts are local-only: no server op, just the file and the
            // index row the rescan drops (#0073).
            return routed_discard(&account_config.name, selector, *force).await;
        }
        MessageAction::Delete => {
            // A bare id is a draft's under `mp draft delete`, so the hint
            // needs no `drafts/` in front of one named by `--mailbox drafts`.
            if is_drafts_selector(selector, mailbox)? {
                bail!(
                    "{selector} names a draft, not received mail; delete it with \
                     `mp draft delete {selector}`"
                );
            }
            // The durable queue again (#0039): the daemon commits the row
            // delete and the owed server delete together, then drains it. A
            // delete has nothing to roll back (the row is gone and the server
            // still holds the message), so a refusal propagates verbatim and
            // the next sync refetches the UID; the not-found message stays
            // byte-identical.
            ("message.delete", vec![])
        }
    };
    fetch_on_miss(
        &account_config,
        selector,
        mailbox,
        StandIn::Refused {
            verb: action.verb(),
        },
        async |selector: &str, mailbox: Option<&str>| {
            routed_received_mutation(&account_config.name, method, selector, mailbox, &extra).await
        },
    )
    .await
}

/// The line [`act_on_selectors`] prints for a selector it acted on: an
/// archive or a move hands back the message's new selector, which is all a
/// pipe receives.
fn report_acted(action: &MessageAction<'_>, done: &serde_json::Value) {
    let (verb, moved) = match action {
        MessageAction::Archive => ("archived", true),
        MessageAction::Move { .. } => ("moved", true),
        MessageAction::Delete | MessageAction::Discard { .. } => ("deleted", false),
    };
    if moved {
        hand_back(
            &format!(
                "{} {verb} {}\n  {} {}",
                "\u{2713}".green(),
                wire_str(&done["selector"]),
                "now".dimmed(),
                wire_str(&done["moved_to"]["selector"])
            ),
            wire_str(&done["moved_to"]["selector"]),
        );
    } else {
        println!(
            "{} {verb} {}",
            "\u{2713}".green(),
            wire_str(&done["selector"])
        );
    }
}

/// `mp draft delete <selector>`: local-only, so one call and no backend.
async fn routed_discard(account: &str, selector: &str, force: bool) -> Result<serde_json::Value> {
    let mut connection = daemon_connection().await;
    daemon_try_call(
        &mut connection,
        "draft.discard",
        serde_json::json!({"account": account, "selector": selector, "force": force}),
    )
    .await
    .map_err(|e| refusal(account, e))
}

/// `mp draft delete --sent`: the sweep, and the two lines it prints.
///
/// The sweep keeps going past a draft it cannot remove, so the answer counts
/// what went and lists what stayed; one `⚠ keeping …` line per survivor, then
/// the summary. An account with nothing to sweep is a number rather than a
/// refusal, and prints the sentence it always printed.
async fn routed_sweep(account: &str) -> Result<()> {
    let mut connection = daemon_connection().await;
    let result = daemon_try_call(
        &mut connection,
        "draft.discard",
        serde_json::json!({"account": account, "sent": true}),
    )
    .await
    .map_err(|e| refusal(account, e))?;

    let cleared = result["cleared"].as_u64().unwrap_or_default();
    let kept = result["kept"].as_array().cloned().unwrap_or_default();
    if cleared == 0 && kept.is_empty() {
        println!("No sent drafts to clear on {account}");
        return Ok(());
    }
    for row in &kept {
        eprintln!(
            "{} keeping {}: {}",
            "\u{26a0}".yellow(),
            wire_str(&row["selector"]),
            wire_str(&row["error"])
        );
    }
    println!(
        "{} cleared {cleared} sent draft{} on {account}",
        "\u{2713}".green(),
        if cleared == 1 { "" } else { "s" }
    );
    Ok(())
}

/// The message `mp mail export` was pointed at.
///
/// One `message.get` with no body: it resolves the selector, so the client
/// learns the canonical selector its refusals and its export call are phrased
/// in.
async fn routed_message_target(
    connection: &mut mp_client::Connection,
    account: &AccountConfig,
    selector: &str,
    mailbox: Option<&str>,
) -> Result<mailypoppins::read_cmd::ShownMessage> {
    let result = message_get_or_fetch(connection, account, selector, mailbox, false).await?;
    serde_json::from_value(result).context("reading the daemon's message.get answer")
}

/// The parts of the message `mp attachment open` and `mp attachment save` were pointed at.
///
/// One `message.attachments` (PERSO-222), the call the TUI's and the desktop
/// app's attachment keys make: it resolves the selector, so the client learns
/// the canonical selector its refusals and its materialisation calls are
/// phrased in, and lists the parts in reading order, each with the `part` that
/// materialises it. A selector the store lacks is fetched first
/// ([`fetch_on_miss`]), as `mp mail show`'s is.
async fn routed_attachments(
    connection: &mut mp_client::Connection,
    account_config: &AccountConfig,
    selector: &str,
    mailbox: Option<&str>,
) -> Result<mp_protocol::attachment::MessageAttachments> {
    let account = account_config.name.as_str();
    let result = fetch_on_miss(
        account_config,
        selector,
        mailbox,
        StandIn::Allowed,
        async |selector: &str, mailbox: Option<&str>| {
            let mut params = serde_json::json!({"account": account, "selector": selector});
            if let Some(mailbox) = mailbox {
                params["mailbox"] = serde_json::json!(mailbox);
            }
            daemon_try_call(
                connection,
                mp_protocol::attachment::METHOD_MESSAGE_ATTACHMENTS,
                params,
            )
            .await
            .map_err(|e| refusal(account, e))
        },
    )
    .await?;
    serde_json::from_value(result).context("reading the daemon's message.attachments answer")
}

/// One materialised attachment: the file the daemon wrote, and the name it was
/// sent under.
///
/// The daemon never renames a part - two parts sent under one name come back as
/// two handles carrying that one name, in two directories - so the file lives
/// at `<data_dir>/runtime/handles/<handle>/<name>` and stays there until it is
/// released or its ten minutes are up.
async fn routed_materialise(
    connection: &mut mp_client::Connection,
    account: &str,
    selector: &str,
    part: u32,
) -> Result<(String, PathBuf, String)> {
    let result = daemon_try_call(
        connection,
        "message.materialise_attachment",
        serde_json::json!({"account": account, "selector": selector, "part": part}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    Ok((
        wire_str(&result["handle"]).to_string(),
        PathBuf::from(wire_str(&result["path"])),
        wire_str(&result["name"]).to_string(),
    ))
}

/// The message's raw RFC 822 bytes, materialised by the daemon as
/// `<date>_<subject>.eml` (PERSO-174): the handle, the file and its name.
///
/// The server timeout rather than the store one, because a row with no stored
/// raw message (every Graph row) is answered by a round trip to the server.
async fn routed_export(
    connection: &mut mp_client::Connection,
    account: &str,
    selector: &str,
) -> Result<(String, PathBuf, String)> {
    let result = daemon_try_call_within(
        connection,
        "message.materialise_eml",
        serde_json::json!({"account": account, "selector": selector}),
        DAEMON_SERVER_TIMEOUT,
    )
    .await
    .map_err(|e| refusal(account, e))?;
    Ok((
        wire_str(&result["handle"]).to_string(),
        PathBuf::from(wire_str(&result["path"])),
        wire_str(&result["name"]).to_string(),
    ))
}

/// Give a handle back, best-effort: the file has been copied where the user
/// wanted it, and a release the daemon refuses is a handle its own expiry will
/// collect.
async fn release_handle(connection: &mut mp_client::Connection, handle: &str) {
    if let Err(e) = daemon_try_call(
        connection,
        "message.release_handle",
        serde_json::json!({ "handle": handle }),
    )
    .await
    {
        warn!("releasing handle {handle}: {}", e.message);
    }
}

/// The account a selector operates on: its own `mp://<account>/…` segment when
/// present, otherwise the `-A`/default account already resolved. The selector's
/// account overrides the flag because naming it in the selector is the more
/// specific statement, exactly as `parse_in` lets it override `--mailbox`.
///
/// Every selector command must call this *before* opening a store or loading a
/// transport, so a cross-account selector opens the right account's store and
/// server credentials instead of resolving against the default and reporting a
/// wrong-store miss (the #0073 follow-up bug). A selector naming an
/// unconfigured account fails here, loudly, rather than as a phantom miss.
fn account_for_selector(
    selector: &str,
    default: &AccountConfig,
    global: &GlobalConfig,
) -> Result<AccountConfig> {
    let parts = mailypoppins::selector::parse(selector)?;
    match parts.account {
        Some(name) if name != default.name => global
            .accounts
            .iter()
            .find(|a| a.name == name)
            .cloned()
            .ok_or_else(|| {
                let known = global
                    .accounts
                    .iter()
                    .map(|a| a.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                anyhow!(
                    "selector names account '{name}', which is not configured (known: {})",
                    if known.is_empty() {
                        "none"
                    } else {
                        known.as_str()
                    }
                )
            }),
        _ => Ok(default.clone()),
    }
}

/// Guard for a command whose transport is loaded before the selector is parsed
/// (`mp draft send`, `mp event respond`): the SMTP/Graph credentials and the signature
/// already belong to `bound`, so a cross-account selector cannot be honoured
/// without reloading them. Rather than send from the wrong account silently, or
/// widen the send path to rebind mid-command, fail loudly and point at `-A`.
fn ensure_selector_account_matches(selector: &str, bound: &AccountConfig) -> Result<()> {
    let parts = mailypoppins::selector::parse(selector)?;
    if let Some(name) = parts.account {
        if name != bound.name {
            bail!(
                "selector names account '{name}', but this command is bound to '{}' \
                 (its transport is already configured); re-run with `-A {}`",
                bound.name,
                mp_core::mp_command::quote(&name)
            );
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// The sync/watch slice, routed (P4-U10)
// ---------------------------------------------------------------------------

/// The only mailbox the daemon's watcher watches (PERSO-184).
const WATCHED_MAILBOX: &str = mailypoppins::daemon::methods::sync::WATCHED_MAILBOX;

/// What one operation settled as.
use mp_client::operation::Settled;

/// How one account's sync ended, which is all the caller's summary needs.
enum Synced {
    /// The account had nothing to sync and is out of the denominator.
    Skipped,
    /// A pass ran, or was left to the engine that holds the lock.
    Ran,
    /// It failed, in the daemon's own words.
    Failed(String),
    /// A `^C` stopped the run while this account's pass was followed
    /// (PERSO-321): the pass was cancelled, or had already ended, and the
    /// command has said which.
    Interrupted,
    /// The pass was cancelled without this run's `^C`: from another client,
    /// or by the cancel of a pass that joined the same tick (PERSO-321).
    Cancelled,
    /// The daemon announced its stop before the pass ended, and the pass
    /// then ended cancelled, failed or with the connection: cut short, and a
    /// failure, since nobody asked for it to stop. The command has said so.
    CutByShutdown,
}

/// The exit code of a run a `^C` stopped, the shell's 128 + SIGINT.
const EXIT_INTERRUPTED: i32 = 130;

/// Follow one operation to its end, rendering the reports it publishes on the
/// way: `mp_client`'s [`Connection::await_operation`](mp_client::Connection::await_operation),
/// with a daemon that goes away first ending the run with exit 4.
///
/// There is no budget: a full sync takes as long as the mailbox does, exactly
/// as it did in process.
async fn await_operation(
    connection: &mut mp_client::Connection,
    id: &str,
    on_progress: impl FnMut(&serde_json::Value),
) -> Settled {
    match connection.await_operation(id, on_progress).await {
        Ok(settled) => settled,
        Err(_) => daemon_went_away("the connection closed with an operation still running"),
    }
}

/// One `operation.progress` report of a sync as the line `mp sync` prints for
/// it, and whether that line belongs on stderr.
///
/// The tail label is derived from the phase name and from nothing else, which is
/// why the five names are on the wire at all
/// ([`Phase::as_str`](mailypoppins::daemon::runtime::account::Phase::as_str)).
/// A phase with nothing to report carries a null `total` and prints no line, so
/// a clean account is as quiet as it always was.
fn drain_line(payload: &serde_json::Value) -> Option<(String, bool)> {
    let phase = payload["phase"].as_str()?;
    let tail = phase.starts_with("tail_");
    if let Some(error) = payload["message"].as_str() {
        return Some((mp_client::format::drain_failed_line(error), true));
    }
    let done = payload["done"].as_u64().unwrap_or_default();
    let total = payload["total"].as_u64()?;
    if phase.ends_with("_outbox") {
        Some((
            mp_client::format::outbox_drain_line(tail, done, total),
            false,
        ))
    } else if phase.ends_with("_mutations") {
        Some((
            mp_client::format::mutations_drain_line(tail, done, total),
            false,
        ))
    } else {
        None
    }
}

/// One rendered line with its glyph coloured the way this command has always
/// coloured it.
///
/// `mp_client::format` is deliberately colourless - a glyph's colour is a
/// terminal's business and a GUI has neither - so the CLI puts the colour back
/// on. The glyph is the only thing that decides it, so this needs to know
/// nothing about which line it is looking at.
fn paint(line: &str) -> String {
    let trimmed = line.trim_start();
    let indent = &line[..line.len() - trimmed.len()];
    let Some((glyph, rest)) = trimmed.split_once(' ') else {
        return line.to_string();
    };
    let painted = match glyph {
        "\u{2713}" => glyph.green(),
        "\u{2139}" => glyph.blue(),
        "\u{26a0}" => glyph.yellow(),
        "\u{2717}" => glyph.red(),
        "\u{21bb}" | "-" => glyph.dimmed(),
        _ => return line.to_string(),
    };
    format!("{indent}{painted} {rest}")
}

/// Whether a refusal is the daemon saying this account has no server at all.
fn is_local_only(error: &mp_protocol::RpcError) -> bool {
    refused_as(error, "local_only")
}

/// Whether a refusal is `-32006` with the account state `state`.
fn refused_as(error: &mp_protocol::RpcError, state: &str) -> bool {
    error.code == mp_protocol::ErrorCode::AccountNotReady.code()
        && error
            .data
            .as_ref()
            .map(|data| data["state"] == state)
            .unwrap_or(false)
}

/// `mp sync`: one operation per account, in configuration order.
///
/// `--all-accounts` stays a loop in the client (#0071): the per-account header,
/// the denominator that counts only what was attempted and the exit code are all
/// rendering of a per-account result, and a `^C` stops the account currently
/// running rather than every account at once: it cancels that account's pass
/// and ends the run with exit 130, leaving the accounts after it unsynced
/// (PERSO-321).
async fn routed_sync(
    accounts: &[AccountConfig],
    limit: Option<usize>,
    mailbox: Option<&[String]>,
    dry_run: bool,
) -> Result<()> {
    // Listening from before the first call: a `^C` that lands while a pass is
    // being started is held for the follow below, which cancels that pass,
    // instead of killing the client and leaving the pass to run (PERSO-321).
    let mut interrupt = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())
        .context("listening for ^C")?;
    let mut connection = daemon_connection().await;
    // A client that follows its own operation has to be a subscriber first: the
    // progress and finished events reach bootstrapped connections only.
    daemon_call(&mut connection, "state.bootstrap", serde_json::json!({})).await;

    let run = SyncRun {
        limit,
        mailbox,
        dry_run,
    };
    let end = sync_accounts(
        &mut connection,
        accounts,
        &run,
        &mut interrupt,
        &mut Terminal,
    )
    .await;

    // Skipped accounts are out of the denominator too: "1 of 2" when the second
    // was never synced would be a claim about an account this run said nothing
    // about.
    if let Some(summary) = mailypoppins::sync_health::failure_summary(end.attempted, &end.failed) {
        eprintln!("{} {}", "✗".red(), summary);
    }
    if end.interrupted {
        std::process::exit(EXIT_INTERRUPTED);
    }
    let code = mailypoppins::sync_health::exit_code(&end.failed);
    if code != 0 {
        std::process::exit(code);
    }
    Ok(())
}

/// What one `mp sync` asks of each account's pass.
struct SyncRun<'a> {
    /// The quick pass's bound per mailbox, or `None` for a full pass
    /// (`--full`).
    limit: Option<usize>,
    mailbox: Option<&'a [String]>,
    dry_run: bool,
}

/// How a run of `mp sync` over its accounts ended.
#[derive(Debug, Default, PartialEq)]
struct SyncRunEnd {
    /// The accounts a pass was attempted for, the failure summary's
    /// denominator.
    attempted: usize,
    /// The accounts whose pass failed.
    failed: Vec<String>,
    /// Whether a `^C` stopped the run.
    interrupted: bool,
}

/// The `^C`s of a run (PERSO-321): the terminal's SIGINT, or a test's script.
trait Interrupts {
    /// Whether a `^C` came since it was last asked, without waiting.
    fn taken(&mut self) -> bool;
    /// Resolve at the next `^C`.
    async fn next(&mut self);
}

impl Interrupts for tokio::signal::unix::Signal {
    fn taken(&mut self) -> bool {
        futures::FutureExt::now_or_never(self.recv()).is_some()
    }

    async fn next(&mut self) {
        self.recv().await;
    }
}

/// Where `mp sync`'s lines go: the terminal, painted, or a test's record.
trait SyncOutput {
    /// A line for stdout.
    fn out(&mut self, line: &str);
    /// A line for stderr.
    fn err(&mut self, line: &str);
}

/// The terminal, each line's glyph painted ([`paint`]).
struct Terminal;

impl SyncOutput for Terminal {
    fn out(&mut self, line: &str) {
        println!("{}", paint(line));
    }

    fn err(&mut self, line: &str) {
        eprintln!("{}", paint(line));
    }
}

/// The accounts' passes in order: one account's failure does not abort the
/// others, which are named at the end (#0071; the seven-week outage in #0068
/// was a failure nothing named), and a `^C` stops the run, between two
/// accounts before the next starts, or during a pass after cancelling it.
async fn sync_accounts(
    connection: &mut mp_client::Connection,
    accounts: &[AccountConfig],
    run: &SyncRun<'_>,
    interrupts: &mut impl Interrupts,
    say: &mut impl SyncOutput,
) -> SyncRunEnd {
    let mut end = SyncRunEnd::default();
    for account_config in accounts {
        if interrupts.taken() {
            end.interrupted = true;
            break;
        }
        if accounts.len() > 1 {
            say.out(&format!(
                "\n{}",
                format!("── {} ──", account_config.name).bold()
            ));
        }
        match sync_one_routed(connection, account_config, run, interrupts, say).await {
            Synced::Interrupted => {
                end.interrupted = true;
                break;
            }
            // A drafts-only account has nothing to sync and is not a failure;
            // counting it as one exits 1 on every run of a config that
            // legitimately holds one (#0071 review).
            Synced::Skipped => {}
            // Cancelled from another client, or by the cancel of a pass that
            // joined the same tick: attempted, not failed, and no moment to
            // start deleting cached blobs either.
            Synced::Cancelled => end.attempted += 1,
            // The daemon is gone for every account after this one too.
            Synced::CutByShutdown => {
                end.attempted += 1;
                end.failed.push(account_config.name.clone());
                break;
            }
            Synced::Ran => {
                end.attempted += 1;
                // The retention sweep rides on every real sync (#0060): a
                // dry-run touches nothing, and a failed sync is not a moment to
                // start deleting cached blobs. The sweep is the daemon's since
                // P4-U15; only the report below it is this process's.
                if !run.dry_run {
                    retention_sweep_after_sync(connection, account_config).await;
                }
            }
            Synced::Failed(message) => {
                end.attempted += 1;
                error!("[sync] account '{}' failed: {message}", account_config.name);
                say.err(&format!("✗ {}: {}", account_config.name, message));
                end.failed.push(account_config.name.clone());
            }
        }
    }
    end
}

/// One account's pass: the operation, its reports, and the lines they render to.
///
/// `sync.quick` with `-n` as its bound, which has a default, or `sync.full`
/// for `--full`, the pass the TUI's `sS` and the desktop app's full sync start.
///
/// A `^C` while the pass is followed cancels it ([`cancel_pass`]). A pass the
/// daemon's stop cut short ends on a line that says so, without asking the
/// stopping daemon anything more ([`Synced::CutByShutdown`]).
async fn sync_one_routed(
    connection: &mut mp_client::Connection,
    account: &AccountConfig,
    run: &SyncRun<'_>,
    interrupts: &mut impl Interrupts,
    say: &mut impl SyncOutput,
) -> Synced {
    let mut params = serde_json::json!({
        "account": account.name,
        "dry_run": run.dry_run,
    });
    let method = match run.limit {
        Some(limit) => {
            params["limit"] = serde_json::json!(limit);
            "sync.quick"
        }
        None => "sync.full",
    };
    if let Some(mailbox) = run.mailbox {
        params["mailbox"] = serde_json::json!(mailbox);
    }
    let started = match daemon_try_call(connection, method, params).await {
        Ok(started) => started,
        Err(error) if is_local_only(&error) => {
            say.out(&format!("- {}: local-only, skipped", account.name));
            return Synced::Skipped;
        }
        // A calendar-only account (PERSO-318) asked for a dry run or a
        // mailbox, neither of which reaches its calendar.
        Err(error) if refused_as(&error, "calendar_only") => {
            say.out(&format!(
                "- {}: syncs only its calendar, which a dry run or a mailbox does not reach; \
                 skipped",
                account.name
            ));
            return Synced::Skipped;
        }
        Err(error) => return Synced::Failed(error.message),
    };

    let id = wire_str(&started["operation_id"]).to_string();
    let mut stopping = false;
    let followed = tokio::select! {
        followed = connection.await_operation_events(&id, |kind, payload| match kind {
            mp_client::operation::KIND_DAEMON_SHUTTING_DOWN => stopping = true,
            mp_client::operation::KIND_OPERATION_PROGRESS => say_drain_line(say, payload),
            _ => {}
        }) => followed,
        () = interrupts.next() => {
            return cancel_pass(connection, account, &id, run.dry_run, interrupts, say).await
        }
    };
    let settled = match followed {
        Ok(Settled::Done(result)) => Settled::Done(result),
        Ok(_) | Err(_) if stopping => {
            say.err(&format!(
                "\u{26a0} {}",
                mp_client::format::sync_cut_by_shutdown_line(&account.name)
            ));
            return Synced::CutByShutdown;
        }
        Ok(settled) => settled,
        Err(_) => daemon_went_away("the connection closed with an operation still running"),
    };
    let ended = pass_end(connection, &id, settled).await;
    say_settled_pass(say, account, run.dry_run, ended)
}

/// How a followed pass ended: [`Settled`], with a cancelled end told apart
/// from a failed one.
enum PassEnd {
    Done(serde_json::Value),
    Failed(String),
    /// Cancelled by another client, or by the cancel of a pass that joined
    /// the same tick (PERSO-321).
    Cancelled,
}

/// `settled` as a [`PassEnd`]: a failed end is asked about once more, since
/// `operation.status` names the state the finish collapsed into a message.
async fn pass_end(connection: &mut mp_client::Connection, id: &str, settled: Settled) -> PassEnd {
    match settled {
        Settled::Done(result) => PassEnd::Done(result),
        Settled::Failed(message) => {
            let status = daemon_try_call(
                connection,
                "operation.status",
                serde_json::json!({"operation_id": id}),
            )
            .await;
            match status {
                Ok(status) if status["state"] == "cancelled" => PassEnd::Cancelled,
                _ => PassEnd::Failed(message),
            }
        }
    }
}

/// A drain's report as `mp sync` prints it, on stdout or on stderr.
fn say_drain_line(say: &mut impl SyncOutput, payload: &serde_json::Value) {
    if let Some((line, stderr)) = drain_line(payload) {
        if stderr {
            say.err(&line);
        } else {
            say.out(&line);
        }
    }
}

/// `^C` while `id`, `account`'s pass, is followed: `operation.cancel`, and
/// one line that says what it did (PERSO-321).
///
/// The daemon settles the pass `cancelled` before it answers, and the pass
/// stops at its next boundary keeping what it ingested, which it announces
/// to every client itself (PERSO-133); the line says that much. A
/// calendar-only account's pass is its calendar sync, which finishes in the
/// daemon, and its line says that instead ([`cancelled_line`]). A pass that
/// had already ended is printed as it ended, then, unless it ended cancelled,
/// the line that says nothing was cancelled. A second `^C` while the cancel
/// is out ends the client at once. The run stops after this account either
/// way.
async fn cancel_pass(
    connection: &mut mp_client::Connection,
    account: &AccountConfig,
    id: &str,
    dry_run: bool,
    interrupts: &mut impl Interrupts,
    say: &mut impl SyncOutput,
) -> Synced {
    let answer = tokio::select! {
        answer = daemon_try_call(
            connection,
            "operation.cancel",
            serde_json::json!({"operation_id": id}),
        ) => answer,
        () = interrupts.next() => std::process::exit(EXIT_INTERRUPTED),
    };
    match answer {
        Ok(_) => say.out(&format!("\u{26a0} {}", cancelled_line(account))),
        Err(error) if mp_client::operation::cancel_came_too_late(&error) => {
            // Its finish is in the stream already, or on its way.
            let settled =
                await_operation(connection, id, |payload| say_drain_line(say, payload)).await;
            let ended = pass_end(connection, id, settled).await;
            let cancelled = matches!(ended, PassEnd::Cancelled);
            if let Synced::Failed(message) = say_settled_pass(say, account, dry_run, ended) {
                say.err(&format!("✗ {}: {}", account.name, message));
            }
            if !cancelled {
                say.out(&format!(
                    "\u{2139} {}",
                    mp_client::format::sync_cancel_too_late_line(&account.name)
                ));
            }
        }
        Err(error) => say.err(&format!(
            "✗ the cancel failed: {}; the sync of {} goes on in the daemon",
            error.message, account.name
        )),
    }
    Synced::Interrupted
}

/// What a cancelled pass of `account` ends with: what stays of a mail pass,
/// or, for an account whose one server is its calendar's, that the calendar
/// sync it waited for finishes in the daemon, since a calendar sync has no
/// point to stop at (PERSO-318, PERSO-321).
fn cancelled_line(account: &AccountConfig) -> String {
    if account.syncs_only_a_calendar() {
        mp_client::format::calendar_sync_cancelled_line(&account.name)
    } else {
        mp_client::format::sync_cancelled_line(&account.name)
    }
}

/// The lines of `account`'s pass once it ended, and how it ended.
fn say_settled_pass(
    say: &mut impl SyncOutput,
    account: &AccountConfig,
    dry_run: bool,
    ended: PassEnd,
) -> Synced {
    let result = match ended {
        PassEnd::Done(result) => result,
        PassEnd::Failed(message) => return Synced::Failed(message),
        PassEnd::Cancelled => {
            say.out(&format!("\u{26a0} {}", cancelled_line(account)));
            return Synced::Cancelled;
        }
    };

    // Another process is this account's engine, so this run ingested nothing and
    // opened no session (#0122). That is a success, not a failure: the holder is
    // doing the work. Say so instead of printing a summary of a pass that never
    // ran.
    if result["blocked"].as_bool().unwrap_or(false) {
        say.out(&format!(
            "ℹ Sync skipped: another engine is syncing '{}'; leaving the ingest to it",
            account.name
        ));
        return Synced::Ran;
    }
    // A calendar-only account's pass is its calendar sync (PERSO-318).
    if let Ok(synced) =
        serde_json::from_value::<mp_protocol::calendar::CalendarSynced>(result["calendar"].clone())
    {
        for line in mp_client::format::calendar_synced_cli_lines(&synced) {
            say.out(&line);
        }
        return Synced::Ran;
    }
    // A pass that joined a sync already running with a smaller bound, which
    // the daemon's rule no longer lets happen (PERSO-258), carries that
    // sync's outcome: the line says it took fewer messages than asked, and
    // the summary below is the sync it joined.
    if let Some(limit) = result["joined"]["limit"].as_u64() {
        say.out(&format!(
            "\u{2139} {}",
            mp_client::format::sync_joined_line(&account.name, limit)
        ));
    }
    if let Ok(outcome) =
        serde_json::from_value::<mp_protocol::events::SyncCompleted>(result["outcome"].clone())
    {
        let lines = if dry_run {
            mp_client::format::sync_cli_lines_dry_run(&outcome)
        } else {
            mp_client::format::sync_cli_lines(&outcome)
        };
        for line in lines {
            say.out(&line);
        }
    }
    Synced::Ran
}

/// `mp watch`: the daemon holds the IDLE, the client holds the patience.
///
/// The narrowing to INBOX is announced before the call rather than discovered
/// afterwards, so a user who typed `--mailbox Archive` and got INBOX is told the
/// mailbox that was dropped and the reason. The
/// daemon refuses anything but INBOX as well, so a client that skipped the
/// narrowing is told rather than quietly watched the wrong mailbox.
async fn routed_watch(account: &AccountConfig, mailbox: &str, timeout: Option<u64>) -> Result<()> {
    let mut connection = daemon_connection().await;
    daemon_call(&mut connection, "state.bootstrap", serde_json::json!({})).await;

    let watched = if mailbox.eq_ignore_ascii_case(WATCHED_MAILBOX) {
        mailbox.to_string()
    } else {
        eprintln!(
            "{} watching {WATCHED_MAILBOX} instead of '{mailbox}': the daemon's watcher is \
             {WATCHED_MAILBOX}-only, watching another mailbox is not supported yet",
            "⚠".yellow()
        );
        WATCHED_MAILBOX.to_string()
    };

    let started = daemon_try_call(
        &mut connection,
        "sync.watch",
        serde_json::json!({"account": account.name, "mailbox": watched}),
    )
    .await
    .map_err(|e| refusal(&account.name, e))?;
    let id = wire_str(&started["operation_id"]).to_string();
    println!("Watching {} for changes...", mailbox);

    let waited = match timeout {
        None => Some(await_operation(&mut connection, &id, |_| {}).await),
        Some(seconds) => tokio::time::timeout(
            std::time::Duration::from_secs(seconds),
            await_operation(&mut connection, &id, |_| {}),
        )
        .await
        .ok(),
    };
    match waited {
        Some(Settled::Done(_)) => {
            println!("{} Mailbox changed.", "✓".green());
            Ok(())
        }
        Some(Settled::Failed(message)) => Err(anyhow!("{message}")),
        // The timeout stays client-side: a daemon-side timer would be a second
        // place that knows about one client's patience. The watch is stopped
        // rather than abandoned, so the daemon drops the IDLE with us.
        None => {
            let _ = daemon_try_call(
                &mut connection,
                "operation.cancel",
                serde_json::json!({"operation_id": id}),
            )
            .await;
            println!("{} Timed out.", "ℹ".blue());
            std::process::exit(2);
        }
    }
}

/// `mp mailbox list`: what the server says it holds.
///
/// The two transports report different things about a mailbox, so `source` says
/// which answered: Graph carries the item counts this listing prints and IMAP's
/// `LIST` carries none.
async fn routed_list_mailboxes(account: &AccountConfig, json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    let result = daemon_try_call_within(
        &mut connection,
        "mailbox.list_server",
        serde_json::json!({"account": account.name}),
        DAEMON_SERVER_TIMEOUT,
    )
    .await
    .map_err(|e| refusal(&account.name, e))?;
    if json {
        // The daemon's own result shape: `account`, `source` and the
        // `mailboxes` rows (`name`, `label`, `delimiter`, `attributes`,
        // `total`, `unread`, `role`, `policy`, `key`, `reason`, `null` where
        // the transport or the catalogue says nothing).
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }

    let graph = wire_str(&result["source"]) == "graph";
    println!(
        "{} Available {}:",
        "ℹ".blue(),
        if graph { "folders" } else { "mailboxes" }
    );
    for line in mailypoppins::read_cmd::server_mailbox_lines(&result) {
        println!("{line}");
    }
    Ok(())
}

/// Run the automatic post-sync retention sweep for one account, best-effort.
///
/// The sweep is `diagnostic.store_gc`'s from P4-U15, on the connection the sync
/// is already following, with the options the post-sync sweep has always used
/// (`SweepOptions::default()`, which is neither a dry run nor forced). Only the
/// report is this process's, and `manual = false` keeps it as quiet as it was.
///
/// A sweep failure never fails the sync it rides on: the store is a cache and
/// an unswept cache is merely too big, not broken, so the error is logged and
/// the sync still reports success. An account the daemon calls storeless is the
/// silent case the file check used to be.
async fn retention_sweep_after_sync(
    connection: &mut mp_client::Connection,
    account: &AccountConfig,
) {
    let params = serde_json::json!({"account": account.name, "dry_run": false, "force": false});
    let started = match daemon_try_call(connection, "diagnostic.store_gc", params).await {
        Ok(started) => started,
        Err(error) if is_storeless(&error) => return,
        Err(error) => {
            warn!(
                "[retention] skipping sweep for '{}': {}",
                account.name, error.message
            );
            return;
        }
    };
    match settle(connection, &started).await {
        Ok(result) => report_sweep_outcome(&account.name, &sweep_outcome(&result, false), false),
        Err(e) => warn!("[retention] sweep of '{}' failed: {e:#}", account.name),
    }
}

/// Print a retention sweep outcome. `manual` distinguishes `mp util gc` (which
/// speaks even when there is nothing to do) from the post-sync sweep (which
/// stays quiet unless it warned, evicted, or cleared a stale marker).
fn report_sweep_outcome(
    account: &str,
    outcome: &mailypoppins::store::sweep::SweepOutcome,
    manual: bool,
) {
    use mailypoppins::store::sweep::{human_bytes, SweepDecision};
    let at = human_bytes(outcome.before_bytes);
    let cap = human_bytes(outcome.cap_bytes);
    match &outcome.decision {
        SweepDecision::UnderCap { cleared_marker } => {
            if *cleared_marker {
                println!(
                    "{} {}: store back under budget ({at} / {cap}); over-cap marker cleared",
                    "\u{2713}".green(),
                    account
                );
            } else if manual {
                println!(
                    "{} {}: store at {at} / cap {cap}, under budget (nothing to evict)",
                    "\u{2713}".green(),
                    account
                );
            }
        }
        SweepDecision::WarnedFirstBreach => {
            println!(
                "{} {}: store at {at} / cap {cap}, will prune on next run",
                "\u{26a0}".yellow(),
                account
            );
        }
        SweepDecision::RefusedTooMuch { would_evict_bytes } => {
            println!(
                "{} {}: pruning would reclaim {} ({} > half of {at}); refusing. \
                 Re-run `mp util gc --force` to proceed.",
                "\u{26a0}".yellow(),
                account,
                human_bytes(*would_evict_bytes),
                human_bytes(*would_evict_bytes),
            );
        }
        SweepDecision::Evicted => {
            let prefix = if outcome.dry_run { "[dry-run] " } else { "" };
            let now = human_bytes(outcome.after_bytes);
            println!(
                "{} {}{}: {} {} blob(s) ({}), store {} at {now} / cap {cap}",
                "\u{2713}".green(),
                prefix,
                account,
                if outcome.dry_run {
                    "would evict"
                } else {
                    "evicted"
                },
                outcome.evicted.len(),
                human_bytes(outcome.reclaimed_bytes()),
                if outcome.dry_run { "would be" } else { "now" },
            );
            if outcome.dry_run {
                for e in &outcome.evicted {
                    let horizon = if e.past_horizon {
                        " [past horizon]"
                    } else {
                        ""
                    };
                    println!(
                        "    {} {} {} ({}){}",
                        "\u{2192}".dimmed(),
                        &e.hash[..12],
                        e.kind.as_str(),
                        human_bytes(e.size),
                        horizon,
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// The admin slice, routed (P4-U14)
// ---------------------------------------------------------------------------

/// The account a `--account` flag names, or the first configured one.
///
/// The default and the lookup are the client's, because every all-accounts loop
/// of this slice is too: a method that quietly served "the first configured
/// account" would make the CLI's default and the GUI's default two rules that
/// can drift. The two sentences are the ones these commands have always
/// refused with.
fn pick_account_named<'a>(
    global: &'a GlobalConfig,
    name: Option<&str>,
) -> Result<&'a AccountConfig> {
    match name {
        Some(wanted) => global
            .accounts
            .iter()
            .find(|a| a.name.eq_ignore_ascii_case(wanted))
            .ok_or_else(|| anyhow!("no account named '{}'", wanted)),
        None => global
            .accounts
            .first()
            .ok_or_else(|| anyhow!("no accounts configured")),
    }
}

/// The accounts one pass walks: the named one, or every configured one in
/// configuration order.
fn accounts_for(global: &GlobalConfig, name: Option<&str>) -> Result<Vec<String>> {
    match name {
        Some(_) => Ok(vec![pick_account_named(global, name)?.name.clone()]),
        None => {
            if global.accounts.is_empty() {
                return Err(anyhow!("no accounts configured"));
            }
            Ok(global.accounts.iter().map(|a| a.name.clone()).collect())
        }
    }
}

/// One contact row off the wire.
fn contact_row(value: &serde_json::Value) -> mailypoppins::contacts_cmd::ContactRow {
    let count = |key: &str| value[key].as_u64().unwrap_or_default() as u32;
    mailypoppins::contacts_cmd::ContactRow {
        address: wire_str(&value["address"]).to_string(),
        display_name: wire_str(&value["display_name"]).to_string(),
        sent_to: count("sent_to"),
        sent_cc: count("sent_cc"),
        received: count("received"),
    }
}

/// Every contact row of one answer.
fn contact_rows(value: &serde_json::Value) -> Vec<mailypoppins::contacts_cmd::ContactRow> {
    value
        .as_array()
        .map(|rows| rows.iter().map(contact_row).collect())
        .unwrap_or_default()
}

/// `mp contacts search`: the ranking is the daemon's, the glyphs are this
/// process's.
async fn routed_contacts_search(
    account: &str,
    query: Option<&str>,
    parsable: bool,
    json: bool,
    limit: usize,
) -> Result<()> {
    let mut connection = daemon_connection().await;
    let query = query.unwrap_or_default();
    let result = daemon_try_call(
        &mut connection,
        "contact.search",
        serde_json::json!({"account": account, "query": query, "limit": limit}),
    )
    .await
    .map_err(|error| refusal(account, error))?;
    // The build this search ran because the account had no index, refused by
    // the cache guard: the answer is the kept index, and stderr says so, which
    // leaves `--parsable` and `--json` on stdout as they are.
    if let Ok(refused) =
        serde_json::from_value::<mp_protocol::contact::RefusedRebuild>(result["rebuild"].clone())
    {
        if let Some(line) =
            mp_client::format::refused_rebuild_line(&refused.saved, refused.contacts, refused.kept)
        {
            eprintln!("{} {line}", "\u{26a0}".yellow());
        }
    }
    let rows = contact_rows(&result["contacts"]);
    if json {
        println!(
            "{}",
            mailypoppins::contacts_cmd::search_json(account, query, &rows)?
        );
    } else {
        mailypoppins::contacts_cmd::print_search(&rows, query, parsable);
    }
    Ok(())
}

/// `mp contacts stats`.
async fn routed_contacts_stats(account: &str) -> Result<()> {
    let mut connection = daemon_connection().await;
    let result = daemon_try_call(
        &mut connection,
        "contact.stats",
        serde_json::json!({"account": account}),
    )
    .await
    .map_err(|error| refusal(account, error))?;
    let number = |key: &str| result[key].as_u64().unwrap_or_default();
    mailypoppins::contacts_cmd::print_stats(
        account,
        number("total") as usize,
        number("sent_to"),
        number("sent_cc"),
        number("received"),
        wire_str(&result["cache_path"]),
        wire_str(&result["built_at"]),
        &contact_rows(&result["top"]),
    );
    Ok(())
}

/// `mp contacts rebuild`: one operation per account, in configuration order,
/// with the header printed before each so a batch is legible while it runs.
async fn routed_contacts_rebuild(accounts: &[String]) -> Result<()> {
    use mailypoppins::contacts::CacheSave;

    let mut connection = operation_session().await;
    for account in accounts {
        mailypoppins::contacts_cmd::print_rebuild_header(account);
        let result = run_admin_operation(
            &mut connection,
            "contact.rebuild",
            serde_json::json!({"account": account}),
            account,
            // A rebuild writes the index afresh from the store.
            mailypoppins::daemon::client::RUN_AGAIN,
        )
        .await?;
        let contacts = result["contacts"].as_u64().unwrap_or_default() as usize;
        let kept = result["kept"].as_u64().unwrap_or_default() as usize;
        let saved = match wire_str(&result["saved"]) {
            "refused_empty" => CacheSave::RefusedEmpty { kept },
            "refused_shrunk" => CacheSave::RefusedShrunk {
                kept,
                rebuilt: contacts,
            },
            _ => CacheSave::Written,
        };
        mailypoppins::contacts_cmd::print_rebuild_outcome(
            &saved,
            contacts,
            std::path::Path::new(wire_str(&result["cache_path"])),
        );
    }
    Ok(())
}

/// `mp calendar rebuild`: the organiser-side fold, one account at a time, and
/// an account with no store is a note rather than the end of the pass.
async fn routed_calendar_rebuild(accounts: &[String]) -> Result<()> {
    let mut connection = operation_session().await;
    for account in accounts {
        mailypoppins::calendar_cmd::print_header(account);
        let started = daemon_try_call(
            &mut connection,
            "calendar.rebuild",
            serde_json::json!({"account": account}),
        )
        .await;
        let started = match started {
            Ok(started) => started,
            Err(error) if is_storeless(&error) => {
                mailypoppins::calendar_cmd::print_no_store(account);
                continue;
            }
            Err(error) => return Err(anyhow!("{}", error.message)),
        };
        let result = settle(&mut connection, &started).await?;
        let count = |key: &str| result[key].as_u64().unwrap_or_default() as usize;
        mailypoppins::calendar_cmd::print_report(
            count("resolved"),
            count("invites_seen"),
            count("replies_seen"),
            count("cancelled"),
        );
        if let Some(server) = result.get("server") {
            mailypoppins::calendar_cmd::print_server_report(server);
        }
    }
    Ok(())
}

/// The account a hook command means: the one `-A` names, or else the one
/// account that configures a hook of that name.
fn account_for_hook(global: &GlobalConfig, named: Option<&str>, hook: &str) -> Result<String> {
    if named.is_some() {
        return Ok(pick_account_named(global, named)?.name.clone());
    }
    let owners: Vec<&str> = global
        .accounts
        .iter()
        .filter(|account| account.hooks.iter().any(|h| h.name == hook))
        .map(|account| account.name.as_str())
        .collect();
    match owners.as_slice() {
        [one] => Ok(one.to_string()),
        [] => Err(anyhow!("no account configures a hook named {hook:?}")),
        many => Err(anyhow!(
            "{} accounts configure a hook named {hook:?} ({}); name one with -A",
            many.len(),
            many.join(", ")
        )),
    }
}

/// `mp hooks list`: one block per account, in configuration order.
async fn routed_hooks_list(accounts: &[String], json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    let mut answers = Vec::new();
    for account in accounts {
        let result = daemon_try_call(
            &mut connection,
            "hook.list",
            serde_json::json!({"account": account}),
        )
        .await
        .map_err(|error| refusal(account, error))?;
        answers.push(result);
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&answers)?);
        return Ok(());
    }
    let mut any = false;
    for answer in &answers {
        let hooks = answer["hooks"].as_array().cloned().unwrap_or_default();
        if hooks.is_empty() {
            continue;
        }
        any = true;
        println!("{}", wire_str(&answer["account"]).bold());
        for hook in &hooks {
            print!("{}", render_hook(hook));
        }
    }
    if !any {
        println!("No hooks configured");
    }
    Ok(())
}

/// One `hook.list` entry as `mp hooks list` prints it.
fn render_hook(hook: &serde_json::Value) -> String {
    let strings = |value: &serde_json::Value| -> Vec<String> {
        value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|item| wire_str(item).to_string())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out = format!(
        "  {}  {}  {}  (timeout {}s)\n",
        wire_str(&hook["name"]),
        wire_str(&hook["mailbox"]),
        strings(&hook["exec"]).join(" "),
        hook["timeout_secs"].as_u64().unwrap_or_default(),
    );
    let criteria = &hook["match"];
    let senders = strings(&criteria["authenticated_from"]);
    if !senders.is_empty() {
        out.push_str(&format!(
            "    from     {} ({} checked by {})\n",
            senders.join(", "),
            if criteria["accept_spf"].as_bool().unwrap_or(false) {
                "DKIM or SPF"
            } else {
                "DKIM"
            },
            wire_str(&criteria["authserv_id"])
        ));
    }
    let to = strings(&criteria["to"]);
    if !to.is_empty() {
        out.push_str(&format!("    to       {}\n", to.join(", ")));
    }
    if let Some(subject) = criteria["subject"].as_str() {
        out.push_str(&format!("    subject  {subject}\n"));
    }
    if let Some(headers) = criteria["headers"].as_object() {
        for (name, pattern) in headers {
            out.push_str(&format!("    header   {name}: {}\n", wire_str(pattern)));
        }
    }
    if hook["mailbox_key"].is_null() {
        out.push_str(&format!(
            "    {} mailbox {:?} is not configured for this account\n",
            "\u{2717}".red(),
            wire_str(&hook["mailbox"])
        ));
    }
    match hook["cursor"].as_object() {
        Some(cursor) => out.push_str(&format!(
            "    cursor   armed {}, last uid {}, fired {}\n",
            wire_str(&cursor["armed_at"]),
            cursor["last_uid"].as_i64().unwrap_or_default(),
            cursor["fired"].as_u64().unwrap_or_default(),
        )),
        None => out.push_str("    cursor   not armed yet (arms at the next sync)\n"),
    }
    if let Some(run) = hook["last_run"].as_object() {
        let mark = if run["ok"].as_bool().unwrap_or(false) {
            "\u{2713}".green()
        } else {
            "\u{2717}".red()
        };
        out.push_str(&format!(
            "    last run {mark} {} {} {} in {}ms\n",
            wire_str(&run["at"]),
            wire_str(&run["message_id"]),
            wire_str(&run["outcome"]),
            run["duration_ms"].as_u64().unwrap_or_default(),
        ));
    }
    out
}

/// The parameters `hook.test` and `hook.replay` share.
fn hook_params(
    account: &str,
    hook: &str,
    selector: &str,
    mailbox: Option<&str>,
) -> serde_json::Value {
    let mut params = serde_json::json!({"account": account, "hook": hook, "selector": selector});
    if let Some(mailbox) = mailbox {
        params["mailbox"] = serde_json::json!(mailbox);
    }
    params
}

/// `mp hooks test`: every criterion with its verdict, and whether it would run.
async fn routed_hooks_test(
    account: &str,
    hook: &str,
    selector: &str,
    mailbox: Option<&str>,
    json: bool,
) -> Result<()> {
    let mut connection = daemon_connection().await;
    let result = daemon_try_call(
        &mut connection,
        "hook.test",
        hook_params(account, hook, selector, mailbox),
    )
    .await
    .map_err(|error| refusal(account, error))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    for check in result["checks"].as_array().cloned().unwrap_or_default() {
        let mark = if check["passed"].as_bool().unwrap_or(false) {
            "\u{2713}".green()
        } else {
            "\u{2717}".red()
        };
        println!(
            "  {mark} {}  {}",
            wire_str(&check["criterion"]),
            wire_str(&check["detail"])
        );
    }
    let matched = result["matched"].as_bool().unwrap_or(false);
    let fired_before = result["fired_before"].as_bool().unwrap_or(false);
    println!(
        "{}",
        match (matched, fired_before) {
            (true, false) => format!("{hook} matches this message"),
            (true, true) => format!("{hook} matches this message and has already fired for it"),
            (false, _) => format!("{hook} does not match this message"),
        }
    );
    Ok(())
}

/// `mp hooks replay`: run it in the daemon and print what the command did.
async fn routed_hooks_replay(
    account: &str,
    hook: &str,
    selector: &str,
    mailbox: Option<&str>,
) -> Result<()> {
    let mut connection = operation_session().await;
    let started = daemon_try_call(
        &mut connection,
        "hook.replay",
        hook_params(account, hook, selector, mailbox),
    )
    .await
    .map_err(|error| refusal(account, error))?;
    // A replay runs the hook whatever its cursor says, so a second run would
    // run it a second time.
    let list = mp_core::mp_command::here(&["hooks", "list", "-A", account]);
    let next = format!(
        "the hook may already have run: check its last run with `{list}` before replaying it again"
    );
    let result = settle_or(&mut connection, &started, &next).await?;
    let ok = result["ok"].as_bool().unwrap_or(false);
    let mark = if ok {
        "\u{2713}".green()
    } else {
        "\u{2717}".red()
    };
    println!(
        "{mark} {hook} for {}: {} in {}ms",
        wire_str(&result["message_id"]),
        wire_str(&result["outcome"]),
        result["duration_ms"].as_u64().unwrap_or_default()
    );
    for stream in ["stdout", "stderr"] {
        let text = wire_str(&result[stream]);
        if !text.is_empty() {
            println!("{stream}:\n{text}");
        }
    }
    if !ok {
        std::process::exit(1);
    }
    Ok(())
}

/// Whether `mp event respond`'s EVENT names the received invitation mail
/// rather than an event: a key with `--mailbox`, a full
/// `mp://<account>/<mailbox>/<message-id>`, or a shorter received selector
/// form `mp invite` took (`<mailbox>/<message-id>`, the bare `<message-id>`),
/// told apart by the `@` every Message-ID carries. A CalDAV event id is the
/// resource href, which starts with `/` and may hold an `@` too
/// (`/dav/calendars/user/me@x.com/work/<uid>@host.ics`), so a word starting
/// with `/` is an event id whatever else it holds; `imip:<row_id>` and the
/// Graph and Google ids have no `@`, a Graph id's `/` notwithstanding.
fn respond_names_mail(event: &str, mailbox: Option<&str>) -> bool {
    mailbox.is_some()
        || event.starts_with(mailypoppins::selector::SCHEME)
        || (!event.starts_with('/') && event.contains('@'))
}

/// The invitation mail `mp event respond` answers when its EVENT is a
/// received selector rather than an event id.
struct InvitationMail<'a> {
    selector: &'a str,
    mailbox: Option<&'a str>,
}

/// `mp event respond <invitation mail> accept|tentative|decline`: the mail
/// resolves to its event (`message.invite`'s `event_id`, PERSO-200, else the
/// invitation row's `imip:` id), and the answer is `event.respond`'s, through
/// the server when the account's calendar holds the event, else the iMIP
/// reply the daemon builds, submits and files; the one line it prints is this
/// process's.
///
/// The selector resolves first: a Graph account answers through its server
/// calendar, so `ANO-4` is now the refusal of a Graph account's invitation
/// with no server event to answer, which `event.respond` raises.
async fn routed_rsvp(
    account_config: &AccountConfig,
    invite: InvitationMail<'_>,
    response: EventResponse,
    answer: &AnswerFlags,
    propose: &ProposeFlags,
    json: bool,
) -> Result<()> {
    let account = account_config.name.as_str();
    let mut connection = operation_session().await;
    let (selector, card) = fetch_on_miss(
        account_config,
        invite.selector,
        invite.mailbox,
        StandIn::Allowed,
        async |selector: &str, mailbox: Option<&str>| {
            let mut params = serde_json::json!({"account": account, "selector": selector});
            if let Some(mailbox) = mailbox {
                params["mailbox"] = serde_json::json!(mailbox);
            }
            let card = daemon_try_call(&mut connection, "message.invite", params)
                .await
                .map_err(|e| refusal(account, e))?;
            Ok((selector.to_string(), card))
        },
    )
    .await?;
    let row_id = card["row_id"].as_i64();
    let event = match (card["event"].is_null(), card["event_id"].as_str(), row_id) {
        (true, _, _) | (false, None, None) => {
            bail!("{selector} carries no invitation to reply to")
        }
        (false, Some(server), _) => server.to_string(),
        (false, None, Some(row_id)) => mailypoppins::calendar_view::imip_event_id(row_id),
    };
    let shown = event_get(&mut connection, account, &event).await?;
    let proposed = propose.proposed();
    let settled = respond(
        &mut connection,
        account,
        &event,
        response,
        answer,
        proposed.as_ref(),
    )
    .await?;
    let organizer = shown
        .organizer
        .as_ref()
        .map(|organizer| organizer.email.clone())
        .unwrap_or_else(|| "the organizer".to_string());
    // `--json` prints the settled answer as `mp event respond` does for an
    // event id, a failed one included, so a script reads `"delivered": false`
    // beside exit status 1.
    if json {
        println!("{}", serde_json::to_string_pretty(&settled)?);
        if settled.failed() {
            return Err(anyhow!("Failed to send the RSVP to {organizer}"));
        }
        return Ok(());
    }
    // Whom the reply did not reach yet, as `mp event update` names them.
    let unreached = mp_client::format::change_recipient_lines(
        account,
        &settled.refused,
        &settled.queued,
        &settled.parked,
    );
    if settled.failed() {
        for line in &unreached {
            eprintln!("{line}");
        }
        return Err(anyhow!("Failed to send the RSVP to {organizer}"));
    }
    let summary = if shown.summary.is_empty() {
        "(no subject)"
    } else {
        &shown.summary
    };
    // A reply the organizer's server refused for good will not reach them
    // later, as the line under it says.
    let yet = if settled.refused.is_empty() {
        " yet"
    } else {
        ""
    };
    let how = match (settled.delivered, settled.via.as_str()) {
        (true, _) => format!(" \u{2014} replied to {organizer}"),
        // The answer stands: its reply waits in the outbox, or a server
        // holds the answer whatever became of the reply.
        (false, "imip") => format!(" \u{2014} the reply to {organizer} did not reach them{yet}"),
        (false, _) => format!(", without telling {organizer}"),
    };
    println!("{} {}: {summary}{how}", "\u{2713}".green(), response.verb());
    for line in unreached {
        println!("{line}");
    }
    Ok(())
}

/// `event.get`, decoded.
async fn event_get(
    connection: &mut mp_client::Connection,
    account: &str,
    event: &str,
) -> Result<mp_protocol::calendar::CalendarEvent> {
    let answer = daemon_try_call(
        connection,
        "event.get",
        serde_json::json!({"account": account, "event": event}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    let answer: mp_protocol::calendar::EventGetResult =
        serde_json::from_value(answer).context("reading the daemon's event.get answer")?;
    Ok(answer.event)
}

/// `event.respond`, run to its settled result.
async fn respond(
    connection: &mut mp_client::Connection,
    account: &str,
    event: &str,
    response: EventResponse,
    answer: &AnswerFlags,
    proposed: Option<&mp_protocol::calendar::EventProposedTime>,
) -> Result<mp_protocol::calendar::EventRespondResult> {
    let params = mp_client::queries::event_respond_params(
        account,
        event,
        response.word(),
        answer.comment.as_deref(),
        !answer.no_send_response,
        proposed,
    );
    let next = event_write_next("event.respond", account, event);
    let result = run_admin_operation(connection, "event.respond", params, account, &next).await?;
    serde_json::from_value(result).context("reading the settled event.respond result")
}

/// `calendar.list` for one account or every one, decoded.
async fn calendar_list(
    connection: &mut mp_client::Connection,
    account: Option<&str>,
) -> Result<serde_json::Value> {
    let params = match account {
        Some(account) => serde_json::json!({"account": account}),
        None => serde_json::json!({}),
    };
    daemon_try_call(connection, "calendar.list", params)
        .await
        .map_err(|e| refusal(account.unwrap_or_default(), e))
}

fn calendar_infos(answer: &serde_json::Value) -> Result<Vec<mp_protocol::calendar::CalendarInfo>> {
    let list: mp_protocol::calendar::CalendarListResult = serde_json::from_value(answer.clone())
        .context("reading the daemon's calendar.list answer")?;
    Ok(list.calendars)
}

/// `mp calendar list`.
async fn routed_calendar_list(account: Option<&str>, json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    if account.is_none() {
        await_every_store_open(&mut connection).await;
    }
    let answer = calendar_list(&mut connection, account).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    print!(
        "{}",
        mailypoppins::calendar_cmd::render_calendars(&calendar_infos(&answer)?)
    );
    Ok(())
}

/// What `mp calendar view` was asked, before the dates are read.
struct ViewRequest {
    layout: mailypoppins::calendar_cmd::Layout,
    on: Option<String>,
    range: Option<(String, String)>,
    accounts: Vec<String>,
    calendars: Vec<String>,
    hidden: bool,
    zone: Option<String>,
}

/// The zone `--zone` names, else the local one.
fn viewer_zone(zone: Option<&str>) -> Result<chrono_tz::Tz> {
    match zone {
        Some(name) => mailypoppins::calendar_view::parse_zone(name).ok_or_else(|| {
            anyhow!("unknown time zone {name:?}; use an IANA name like Europe/Berlin")
        }),
        None => Ok(mailypoppins::calendar_view::local_zone()),
    }
}

/// `mp calendar view`: the days are read here, in the viewer's zone, and the
/// events are `calendar.view`'s.
async fn routed_calendar_view(request: ViewRequest, json: bool) -> Result<()> {
    use mailypoppins::calendar_cmd as cal;
    let zone = viewer_zone(request.zone.as_deref())?;
    let today = chrono::Utc::now().with_timezone(&zone).date_naive();
    let date = |raw: &str| cal::parse_date(raw, today).map_err(|e| anyhow!(e));
    let on = request.on.as_deref().map(date).transpose()?;
    let range = match &request.range {
        Some((from, to)) => Some((date(from)?, date(to)?)),
        None => None,
    };
    let days = cal::view_days(request.layout, on, range, today).map_err(|e| anyhow!(e))?;
    let params = cal::view_params(
        days,
        zone,
        (!request.accounts.is_empty()).then_some(request.accounts.clone()),
        (!request.calendars.is_empty()).then_some(request.calendars),
        request.hidden,
    );
    let mut connection = daemon_connection().await;
    if request.accounts.is_empty() {
        await_every_store_open(&mut connection).await;
    }
    let answer = daemon_try_call(
        &mut connection,
        "calendar.view",
        serde_json::to_value(&params)?,
    )
    .await
    .map_err(|e| refusal(request.accounts.first().map_or("", String::as_str), e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let view: mp_protocol::calendar::CalendarViewResult =
        serde_json::from_value(answer).context("reading the daemon's calendar.view answer")?;
    let names = match request.accounts.as_slice() {
        [one] => calendar_list(&mut connection, Some(one)).await?,
        _ => calendar_list(&mut connection, None).await?,
    };
    let names = cal::calendar_names(&calendar_infos(&names)?);
    print!(
        "{}",
        cal::render_view(request.layout, days, today, zone, &view.events, &names)
    );
    Ok(())
}

/// What `mp calendar freebusy` was asked, before the dates are read.
struct FreeBusyRequest {
    addresses: Vec<String>,
    on: Option<String>,
    range: Option<(String, String)>,
    interval: u32,
    zone: Option<String>,
}

/// `mp calendar freebusy`: the days are read here, in the viewer's zone,
/// and the schedules are `calendar.freebusy`'s, the account's own first.
async fn routed_calendar_freebusy(
    account: &str,
    request: FreeBusyRequest,
    json: bool,
) -> Result<()> {
    use mailypoppins::calendar_cmd as cal;
    let zone = viewer_zone(request.zone.as_deref())?;
    let today = chrono::Utc::now().with_timezone(&zone).date_naive();
    let date = |raw: &str| cal::parse_date(raw, today).map_err(|e| anyhow!(e));
    let days = match &request.range {
        Some((from, to)) => {
            let (from, to) = (date(from)?, date(to)?);
            if to < from {
                return Err(anyhow!("--to {to} is before --from {from}"));
            }
            (from, to)
        }
        None => {
            let day = request
                .on
                .as_deref()
                .map(date)
                .transpose()?
                .unwrap_or(today);
            (day, day)
        }
    };
    let params = cal::freebusy_params(account, &request.addresses, days, zone, request.interval);
    let mut connection = operation_session().await;
    let started = daemon_try_call(
        &mut connection,
        "calendar.freebusy",
        serde_json::to_value(&params)?,
    )
    .await
    .map_err(|e| refusal(account, e))?;
    let result = match connection.settle(&started).await {
        Ok(Settled::Done(result)) => result,
        Ok(Settled::Failed(message)) => return Err(anyhow!("{message}")),
        Err(_) => daemon_went_away("the connection closed before the free/busy query answered"),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let answer: mp_protocol::calendar::CalendarFreeBusyResult =
        serde_json::from_value(result).context("reading the settled calendar.freebusy result")?;
    print!("{}", cal::render_freebusy(&answer, zone));
    Ok(())
}

/// `mp calendar reminders`: the waiting reminders, one per line with the
/// account and the event id a dismissal names under it.
async fn routed_calendar_reminders(account: Option<&str>, json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    let params = match account {
        Some(account) => serde_json::json!({"accounts": [account]}),
        None => {
            await_every_store_open(&mut connection).await;
            serde_json::json!({})
        }
    };
    let answer = daemon_try_call(&mut connection, "calendar.reminders", params)
        .await
        .map_err(|e| refusal(account.unwrap_or_default(), e))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let listed: mp_protocol::reminder::CalendarRemindersResult =
        serde_json::from_value(answer).context("reading the daemon's calendar.reminders answer")?;
    if listed.reminders.is_empty() {
        println!("No reminders waiting");
        return Ok(());
    }
    let zone = mailypoppins::calendar_view::local_zone();
    let now = chrono::Utc::now();
    for reminder in &listed.reminders {
        println!(
            "{} {}",
            "\u{25f7}".yellow(),
            mp_client::format::reminder_line(reminder, now, &zone)
        );
        println!(
            "  {}",
            format!("{}  {}", reminder.account, reminder.event).dimmed()
        );
    }
    Ok(())
}

/// `mp calendar reminder dismiss|snooze`.
async fn routed_calendar_reminder(account: &str, action: ReminderAction) -> Result<()> {
    let mut connection = daemon_connection().await;
    match action {
        ReminderAction::Dismiss { event } => {
            daemon_try_call(
                &mut connection,
                "calendar.dismiss_reminder",
                serde_json::json!({"account": account, "event": event}),
            )
            .await
            .map_err(|e| refusal(account, e))?;
            println!("{} Dismissed the reminder of {event}", "\u{2713}".green());
        }
        ReminderAction::Snooze { event, minutes } => {
            daemon_try_call(
                &mut connection,
                "calendar.snooze_reminder",
                serde_json::json!({"account": account, "event": event, "minutes": minutes}),
            )
            .await
            .map_err(|e| refusal(account, e))?;
            println!(
                "{} Snoozed the reminder of {event} for {minutes} min",
                "\u{2713}".green()
            );
        }
    }
    Ok(())
}

/// `mp calendar show|hide`.
async fn routed_calendar_visibility(account: &str, calendar: &str, visible: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    daemon_try_call(
        &mut connection,
        "calendar.set_visibility",
        serde_json::json!({"account": account, "calendar": calendar, "visible": visible}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    println!(
        "{} {account}/{calendar} is {}",
        "\u{2713}".green(),
        if visible { "visible" } else { "hidden" }
    );
    Ok(())
}

/// `mp event show`.
async fn routed_event_show(account: &str, event: &str, json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    if json {
        let answer = daemon_try_call(
            &mut connection,
            "event.get",
            serde_json::json!({"account": account, "event": event}),
        )
        .await
        .map_err(|e| refusal(account, e))?;
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let shown = event_get(&mut connection, account, event).await?;
    let names = calendar_list(&mut connection, Some(account)).await?;
    let names = mailypoppins::calendar_cmd::calendar_names(&calendar_infos(&names)?);
    print!(
        "{}",
        mailypoppins::calendar_cmd::render_event(
            &shown,
            mailypoppins::calendar_view::local_zone(),
            &names
        )
    );
    Ok(())
}

/// `mp event create`: the settled event, printed as `mp event show` prints
/// it, and the people the server invited. A create the daemon could not
/// confirm names its transaction id, which a rerun passes back so the server
/// makes the event once.
async fn routed_event_create(account: &str, flags: &CreateFlags, json: bool) -> Result<()> {
    let params = serde_json::to_value(flags.params(account)?)?;
    let mut connection = operation_session().await;
    let started = daemon_try_call(&mut connection, "event.create", params)
        .await
        .map_err(|e| refusal(account, e))?;
    let transaction_id = started["transaction_id"]
        .as_str()
        .unwrap_or_default()
        .to_string();
    let rerun = format!("rerun with --transaction-id {transaction_id} to create it at most once");
    let result = match connection.settle(&started).await {
        Ok(Settled::Done(result)) => result,
        Ok(Settled::Failed(message)) => return Err(anyhow!("{message}; {rerun}")),
        Err(_) => mailypoppins::daemon::client::went_away(
            "the connection closed before the new event was confirmed",
            &rerun,
        ),
    };
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let created: mp_protocol::calendar::EventWriteResult =
        serde_json::from_value(result).context("reading the settled event.create result")?;
    println!(
        "{} Created {} ({})",
        "\u{2713}".green(),
        created.event.summary,
        created.event.id
    );
    if !created.invited.is_empty() {
        println!("  invited: {}", created.invited.join(", "));
    }
    // Whom the invitation mp mailed for a CalDAV server that does not
    // schedule did not reach yet (PERSO-348).
    for line in mp_client::format::change_recipient_lines(
        account,
        &created.refused,
        &created.queued,
        &created.parked,
    ) {
        println!("{line}");
    }
    let names = calendar_list(&mut connection, Some(account)).await?;
    let names = mailypoppins::calendar_cmd::calendar_names(&calendar_infos(&names)?);
    print!(
        "{}",
        mailypoppins::calendar_cmd::render_event(
            &created.event,
            mailypoppins::calendar_view::local_zone(),
            &names
        )
    );
    Ok(())
}

/// `mp event update`: the settled event, printed as `mp event show` prints
/// it.
async fn routed_event_update(
    account: &str,
    event: &str,
    scope: Option<EventScopeArg>,
    flags: &UpdateFlags,
    json: bool,
) -> Result<()> {
    let mut connection = operation_session().await;
    let first = if flags.needs_series_day() {
        series_first_day(&mut connection, account, event).await?
    } else {
        None
    };
    let mut params = flags.params(account, event, scope, first)?;
    if let Some(address) = &flags.use_proposal {
        let shown = event_get(&mut connection, account, event).await?;
        let slot =
            mailypoppins::calendar_cmd::proposal_of(&shown, address).map_err(|e| anyhow!(e))?;
        params.fields.start = Some(slot.start);
        params.fields.end = Some(slot.end);
        if shown.is_occurrence() {
            params.scope = Some(EventScopeArg::Occurrence.word().to_string());
        }
    }
    let params = serde_json::to_value(params)?;
    let next = event_write_next("event.update", account, event);
    let result =
        run_admin_operation(&mut connection, "event.update", params, account, &next).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let updated: mp_protocol::calendar::EventUpdateResult =
        serde_json::from_value(result).context("reading the settled event.update result")?;
    println!(
        "{} Updated {} ({})",
        "\u{2713}".green(),
        updated.event.summary,
        updated.event.id
    );
    for line in mp_client::format::change_recipient_lines(
        account,
        &updated.refused,
        &updated.queued,
        &updated.parked,
    ) {
        println!("{line}");
    }
    let names = calendar_list(&mut connection, Some(account)).await?;
    let names = mailypoppins::calendar_cmd::calendar_names(&calendar_infos(&names)?);
    print!(
        "{}",
        mailypoppins::calendar_cmd::render_event(
            &updated.event,
            mailypoppins::calendar_view::local_zone(),
            &names
        )
    );
    Ok(())
}

/// The first day of the series `event` belongs to, as `event.get` answers
/// it: the rule's start, else the event's own first day.
async fn series_first_day(
    connection: &mut mp_client::Connection,
    account: &str,
    event: &str,
) -> Result<Option<chrono::NaiveDate>> {
    let answer = daemon_try_call(
        connection,
        "event.get",
        serde_json::json!({"account": account, "event": event}),
    )
    .await
    .map_err(|e| refusal(account, e))?;
    let got: mp_protocol::calendar::EventGetResult =
        serde_json::from_value(answer).context("reading the daemon's event.get answer")?;
    let rule_start = got
        .series
        .and_then(|series| series.recurrence)
        .and_then(|rule| rule.start)
        .and_then(|start| chrono::NaiveDate::parse_from_str(&start, "%Y-%m-%d").ok());
    if rule_start.is_some() {
        return Ok(rule_start);
    }
    let zone = mailypoppins::calendar_view::local_zone();
    Ok(match &got.event.time {
        mp_protocol::calendar::CalendarEventTime::AllDay { start, .. } => {
            chrono::NaiveDate::parse_from_str(start, "%Y-%m-%d").ok()
        }
        mp_protocol::calendar::CalendarEventTime::Timed { start, .. } => {
            chrono::DateTime::parse_from_rfc3339(start)
                .ok()
                .map(|at| at.with_timezone(&zone).date_naive())
        }
    })
}

/// `mp event cancel`: the meeting cancelled, and who was told.
async fn routed_event_cancel(
    cancel: mp_protocol::calendar::EventCancelParams,
    json: bool,
) -> Result<()> {
    let account = cancel.account.clone();
    let next = event_write_next("event.cancel", &account, &cancel.event);
    let params = serde_json::to_value(cancel)?;
    let mut connection = operation_session().await;
    let result =
        run_admin_operation(&mut connection, "event.cancel", params, &account, &next).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let cancelled: mp_protocol::calendar::EventCancelResult =
        serde_json::from_value(result).context("reading the settled event.cancel result")?;
    println!(
        "{} Cancelled {}{}",
        "\u{2713}".green(),
        scope_prefix(cancelled.scope.as_deref()),
        cancelled.event
    );
    if !cancelled.notified.is_empty() {
        println!("  told: {}", cancelled.notified.join(", "));
    }
    if cancelled.nobody_invited {
        println!("  no mail was sent: nobody else was invited");
    }
    for line in mp_client::format::change_recipient_lines(
        &account,
        &cancelled.refused,
        &cancelled.queued,
        &cancelled.parked,
    ) {
        println!("{line}");
    }
    Ok(())
}

/// What a scoped cancel or delete names before the event id: `the series of`
/// or `the occurrence`.
fn scope_prefix(scope: Option<&str>) -> &'static str {
    match scope {
        Some("series") => "the series of ",
        Some("occurrence") => "the occurrence ",
        _ => "",
    }
}

/// `mp event delete`.
async fn routed_event_delete(
    account: &str,
    event: &str,
    scope: Option<EventScopeArg>,
    json: bool,
) -> Result<()> {
    let params = serde_json::to_value(mp_protocol::calendar::EventDeleteParams {
        account: account.to_string(),
        event: event.to_string(),
        scope: scope.map(|scope| scope.word().to_string()),
    })?;
    let mut connection = operation_session().await;
    // A delete tells nobody, and a second run of one that took is refused
    // naming the event it no longer finds.
    let result = run_admin_operation(
        &mut connection,
        "event.delete",
        params,
        account,
        mailypoppins::daemon::client::RUN_AGAIN,
    )
    .await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&result)?);
        return Ok(());
    }
    let deleted: mp_protocol::calendar::EventDeleteResult =
        serde_json::from_value(result).context("reading the settled event.delete result")?;
    println!(
        "{} Deleted {}{}",
        "\u{2713}".green(),
        scope_prefix(deleted.scope.as_deref()),
        deleted.event
    );
    Ok(())
}

/// `mp event respond`: the settled answer, the time it proposed, and how it
/// reached the organizer.
async fn routed_event_respond(
    account: &str,
    event: &str,
    response: EventResponse,
    answer: &AnswerFlags,
    propose: &ProposeFlags,
    json: bool,
) -> Result<()> {
    let mut connection = operation_session().await;
    let proposed = propose.proposed();
    let settled = respond(
        &mut connection,
        account,
        event,
        response,
        answer,
        proposed.as_ref(),
    )
    .await?;
    // A failed answer ([`EventRespondResult::failed`]) is a failure, as
    // `mp event respond` reports an invitation mail's answer: no tick line
    // before the error, and with `--json`
    // the object still printed, so a script reads `"delivered": false` and
    // exit status 1. A reply that waits in the outbox, or one a server's
    // answer did not get past, is named under the answer, exit 0.
    if json {
        println!("{}", serde_json::to_string_pretty(&settled)?);
    }
    let unreached = mp_client::format::change_recipient_lines(
        account,
        &settled.refused,
        &settled.queued,
        &settled.parked,
    );
    if settled.failed() {
        if !json {
            for line in &unreached {
                eprintln!("{line}");
            }
        }
        return Err(anyhow!(
            "Failed to send the RSVP for {} to the organizer",
            settled.event
        ));
    }
    if json {
        return Ok(());
    }
    let how = match (settled.via.as_str(), settled.delivered) {
        ("imip", true) => "iMIP reply sent to the organizer",
        // Refused for good, the reply will not reach the organizer later.
        ("imip", false) if !settled.refused.is_empty() => {
            "the iMIP reply did not reach the organizer"
        }
        ("imip", false) => "the iMIP reply did not reach the organizer yet",
        (_, true) => "through the server, organizer told",
        (_, false) => "through the server, organizer not told",
    };
    println!(
        "{} {} {}: {how}",
        "\u{2713}".green(),
        response.verb(),
        settled.event
    );
    for line in unreached {
        println!("{line}");
    }
    if let Some(comment) = settled.comment.as_deref() {
        println!("  comment: {comment}");
    }
    if let Some(slot) = &settled.proposed_time {
        println!(
            "  proposed: {}",
            mp_client::format::time_span(
                &slot.start,
                &slot.end,
                &mailypoppins::calendar_view::local_zone()
            )
        );
    }
    Ok(())
}

/// `mp util gc`: the sweep is the daemon's, the report is
/// [`report_sweep_outcome`]'s, and an account with no store is a note.
async fn routed_store_gc(account: &str, dry_run: bool, force: bool) -> Result<()> {
    let mut connection = operation_session().await;
    let params = serde_json::json!({"account": account, "dry_run": dry_run, "force": force});
    let started = daemon_try_call(&mut connection, "diagnostic.store_gc", params).await;
    let started = match started {
        Ok(started) => started,
        Err(error) if is_storeless(&error) => {
            println!(
                "  {} {} has no store yet; nothing to sweep",
                "\u{b7}".dimmed(),
                account
            );
            return Ok(());
        }
        Err(error) => return Err(anyhow!("{}", error.message)),
    };
    let result = settle(&mut connection, &started).await?;
    report_sweep_outcome(account, &sweep_outcome(&result, dry_run), true);
    Ok(())
}

/// One settled `diagnostic.store_gc` result, back as the outcome
/// [`report_sweep_outcome`] renders.
///
/// `dry_run` is the flag the caller asked for, used only when the answer does
/// not carry one of its own.
fn sweep_outcome(
    result: &serde_json::Value,
    dry_run: bool,
) -> mailypoppins::store::sweep::SweepOutcome {
    use mailypoppins::store::sweep::{BlobKind, EvictedBlob, SweepDecision, SweepOutcome};

    let number = |key: &str| result[key].as_u64().unwrap_or_default();
    let decision = &result["decision"];
    SweepOutcome {
        cap_bytes: number("cap_bytes"),
        before_bytes: number("before_bytes"),
        after_bytes: number("after_bytes"),
        evicted: result["evicted"]
            .as_array()
            .map(|blobs| {
                blobs
                    .iter()
                    .map(|blob| EvictedBlob {
                        hash: wire_str(&blob["hash"]).to_string(),
                        kind: BlobKind::from_wire(wire_str(&blob["kind"])),
                        size: blob["size"].as_u64().unwrap_or_default(),
                        newest_date: blob["newest_date"].as_i64().unwrap_or_default(),
                        past_horizon: blob["past_horizon"].as_bool().unwrap_or(false),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        decision: match wire_str(&decision["kind"]) {
            "warned_first_breach" => SweepDecision::WarnedFirstBreach,
            "refused_too_much" => SweepDecision::RefusedTooMuch {
                would_evict_bytes: decision["would_evict_bytes"].as_u64().unwrap_or_default(),
            },
            "evicted" => SweepDecision::Evicted,
            _ => SweepDecision::UnderCap {
                cleared_marker: decision["cleared_marker"].as_bool().unwrap_or(false),
            },
        },
        dry_run: result["dry_run"].as_bool().unwrap_or(dry_run),
    }
}

/// `mp util cutover`: the drafts import and the file-era scan are the daemon's, and
/// the `rm -rf` block is printed once for every account that named a remnant.
async fn routed_cutover(accounts: &[String], dry_run: bool) -> Result<()> {
    use mailypoppins::cutover::{CutoverReport, LegacyRemnant};

    let mut connection = operation_session().await;
    if dry_run {
        mailypoppins::cutover::print_dry_run_notice();
    }
    let mut reports: Vec<CutoverReport> = Vec::new();
    for account in accounts {
        mailypoppins::cutover::print_account_header(account);
        let started = daemon_try_call(
            &mut connection,
            "config.cutover",
            serde_json::json!({"account": account, "dry_run": dry_run}),
        )
        .await;
        let started = match started {
            Ok(started) => started,
            Err(error) if is_storeless(&error) => {
                mailypoppins::cutover::print_no_store();
                continue;
            }
            Err(error) => return Err(anyhow!("{}", error.message)),
        };
        let result = settle(&mut connection, &started).await?;
        let strings = |value: &serde_json::Value| -> Vec<String> {
            value
                .as_array()
                .map(|rows| rows.iter().map(|row| wire_str(row).to_string()).collect())
                .unwrap_or_default()
        };
        let report = CutoverReport {
            account: account.clone(),
            imported: strings(&result["drafts"]["imported"])
                .into_iter()
                .map(PathBuf::from)
                .collect(),
            already_indexed: result["drafts"]["already_indexed"]
                .as_u64()
                .unwrap_or_default() as usize,
            skipped: strings(&result["drafts"]["skipped"]),
            collisions: strings(&result["drafts"]["collisions"]),
            remnants: result["remnants"]
                .as_array()
                .map(|rows| {
                    rows.iter()
                        .map(|row| LegacyRemnant {
                            path: PathBuf::from(wire_str(&row["path"])),
                            md_files: row["md_files"].as_u64().unwrap_or_default() as usize,
                            bytes: row["bytes"].as_u64().unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
        };
        mailypoppins::cutover::print_report(
            &report,
            &mailypoppins::config::account_dir(account),
            dry_run,
        );
        reports.push(report);
    }
    let remnants: Vec<&LegacyRemnant> = reports.iter().flat_map(|r| &r.remnants).collect();
    mailypoppins::cutover::print_footer(&remnants);
    Ok(())
}

/// The configuration as the daemon holds it: where it lives, whether there is
/// one, and what it says.
///
/// `mp config init` and `mp config add-account` ask this **before** they
/// prompt, which is how the client learns the two facts each command's first
/// line prints, and what lets the declined branch satisfy
/// `MAILYPOPPINS_DAEMON_REQUIRE`.
async fn routed_config_state() -> Result<(PathBuf, bool, GlobalConfig)> {
    let mut connection = daemon_connection().await;
    let result = daemon_call(&mut connection, "config.get", serde_json::json!({})).await;
    let config: GlobalConfig = serde_json::from_value(result["config"].clone())
        .context("reading the effective configuration the daemon reported")?;
    Ok((
        PathBuf::from(wire_str(&result["path"])),
        wire_str(&result["state"]) != "absent",
        config,
    ))
}

/// `mp config show`: the effective configuration, rendered from `config.get`,
/// and whether each password and token is stored, from `account.credentials`.
///
/// Each account's `[folders]` come from `mailbox.list` with `ignored: true`,
/// every folder the server last listed with its policy (#0141); an account
/// the daemon cannot list yet says why instead.
async fn routed_config_show() -> Result<()> {
    let (path, _, config) = routed_config_state().await?;
    let mut connection = daemon_connection().await;
    let answer = daemon_try_call(
        &mut connection,
        "account.credentials",
        serde_json::json!({}),
    )
    .await
    .map_err(|error| anyhow!("{}", error.message))?;
    let credentials: mp_protocol::account::AccountCredentials = serde_json::from_value(answer)
        .context("reading the credential presence the daemon reported")?;
    let mut signatures = mailypoppins::config_cmd::Signatures::default();
    for account in &config.accounts {
        let answer = daemon_try_call(
            &mut connection,
            "signature.list",
            serde_json::json!({"account": account.name}),
        )
        .await
        .map_err(|error| anyhow!("{}", error.message))?;
        let listing: mp_protocol::signature::SignatureListing = serde_json::from_value(answer)
            .context("reading the signature listing the daemon reported")?;
        if signatures.files.is_empty() {
            for name in &listing.names {
                let answer = daemon_try_call(
                    &mut connection,
                    "signature.read",
                    serde_json::json!({"name": name}),
                )
                .await
                .map_err(|error| anyhow!("{}", error.message))?;
                signatures.files.push(
                    serde_json::from_value(answer)
                        .context("reading the signature the daemon reported")?,
                );
            }
        }
        signatures
            .defaults
            .insert(account.name.clone(), listing.default);
    }
    let mut folders = mailypoppins::config_cmd::show::AccountFolders::new();
    for account in &config.accounts {
        let mut params = mp_client::queries::mailbox_list_params(&account.name);
        params["ignored"] = serde_json::json!(true);
        let rows = daemon_try_call(&mut connection, "mailbox.list", params)
            .await
            .map(|answer| mp_client::queries::decode_mailbox_rows(&answer))
            .map_err(|error| error.message);
        folders.insert(account.name.clone(), rows);
    }
    cmd_config_show(&config, &path, &credentials, &signatures, &folders)
}

/// One `signature.*` call, its refusal raised as the daemon worded it.
async fn signature_call(
    connection: &mut mp_client::Connection,
    method: &str,
    params: serde_json::Value,
) -> Result<serde_json::Value> {
    daemon_try_call(connection, method, params)
        .await
        .map_err(|error| anyhow!("{}", error.message))
}

/// `mp block add`: the daemon's `sender.block`, the call the TUI and the desktop
/// make too (PERSO-261); this process only prints.
async fn routed_block(address: &str, keep_existing: bool, json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    let answer = daemon_try_call(
        &mut connection,
        mp_protocol::sender::METHOD_SENDER_BLOCK,
        serde_json::json!({"address": address, "move_existing": !keep_existing}),
    )
    .await
    .map_err(|error| anyhow!("{}", error.message))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let blocked: mp_protocol::sender::SenderBlocked =
        serde_json::from_value(answer).context("reading the answer to the block")?;
    print!("{}", render_blocked(&blocked));
    Ok(())
}

/// What `mp block add` prints: the entry, then a line per account whose mail
/// moved and per account that has no Junk folder.
fn render_blocked(blocked: &mp_protocol::sender::SenderBlocked) -> String {
    let mut out = if blocked.added {
        format!("{} Blocked {}\n", "\u{2713}".green(), blocked.entry)
    } else {
        format!("{} was already blocked\n", blocked.entry)
    };
    for moved in &blocked.moved {
        out.push_str(&format!(
            "  {}: moved {} message(s) to {}\n",
            moved.account, moved.count, moved.mailbox
        ));
    }
    for skipped in &blocked.skipped {
        out.push_str(&format!("  {} {}\n", "\u{2717}".red(), skipped.reason));
    }
    out
}

/// `mp block remove`: the daemon's `sender.unblock`.
async fn routed_unblock(address: &str, json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    let answer = daemon_try_call(
        &mut connection,
        mp_protocol::sender::METHOD_SENDER_UNBLOCK,
        serde_json::json!({"address": address}),
    )
    .await
    .map_err(|error| anyhow!("{}", error.message))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let unblocked: mp_protocol::sender::SenderUnblocked =
        serde_json::from_value(answer).context("reading the answer to the unblock")?;
    if unblocked.removed {
        println!(
            "{} Unblocked {}; its mail already in Junk stays there",
            "\u{2713}".green(),
            unblocked.entry
        );
    } else {
        println!("{} was not blocked", unblocked.entry);
    }
    Ok(())
}

/// `mp block list`: the daemon's `sender.list`, one entry per line.
async fn routed_blocked(json: bool) -> Result<()> {
    let mut connection = daemon_connection().await;
    let answer = daemon_try_call(
        &mut connection,
        mp_protocol::sender::METHOD_SENDER_LIST,
        serde_json::json!({}),
    )
    .await
    .map_err(|error| anyhow!("{}", error.message))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let listed: mp_protocol::sender::BlockedSenders =
        serde_json::from_value(answer).context("reading the blocked senders")?;
    if listed.entries.is_empty() {
        println!("No blocked senders");
    }
    for entry in &listed.entries {
        println!("{entry}");
    }
    Ok(())
}

/// `mp notes <action>`: one daemon call per verb, the `note.*` method the TUI
/// and the desktop make too (PERSO-315); this process only prints.
///
/// `account` is the `-A` or first configured account, which names the account
/// of a selector that does not name its own and of a new email.
async fn routed_notes(account: &str, action: NotesAction) -> Result<()> {
    use mp_protocol::note::{self as wire, Note, NoteCleared, NoteExport, NoteListing};

    let account = (!account.is_empty()).then(|| account.to_string());
    let with_account = |mut params: serde_json::Value| {
        if let Some(account) = &account {
            params["account"] = serde_json::json!(account);
        }
        params
    };
    let instruction = |preset: Option<String>, text: Option<String>| {
        let mut params = serde_json::json!({});
        if let Some(preset) = preset {
            params["preset"] = serde_json::json!(preset);
        }
        if let Some(text) = text {
            params["text"] = serde_json::json!(text);
        }
        params
    };
    let merge = |mut into: serde_json::Value, from: serde_json::Value| {
        if let (Some(into), serde_json::Value::Object(from)) = (into.as_object_mut(), from) {
            into.extend(from);
        }
        into
    };
    let (method, params, json) = match &action {
        NotesAction::Add {
            selectors,
            preset,
            text,
            json,
        } => (
            wire::METHOD_NOTE_SET_MANY,
            merge(
                with_account(serde_json::json!({"selectors": selectors})),
                instruction(preset.clone(), text.clone()),
            ),
            *json,
        ),
        NotesAction::New { preset, text, json } => (
            wire::METHOD_NOTE_SET,
            merge(
                with_account(serde_json::json!({})),
                instruction(preset.clone(), text.clone()),
            ),
            *json,
        ),
        NotesAction::Edit {
            id,
            preset,
            text,
            json,
        } => (
            wire::METHOD_NOTE_SET,
            merge(
                serde_json::json!({"id": id}),
                instruction(preset.clone(), text.clone()),
            ),
            *json,
        ),
        NotesAction::List { state, json } => (
            wire::METHOD_NOTE_LIST,
            match state {
                Some(state) => serde_json::json!({"state": state}),
                None => serde_json::json!({}),
            },
            *json,
        ),
        NotesAction::Export { handoff, ids, json } => (
            if *handoff {
                wire::METHOD_NOTE_HANDOFF
            } else {
                wire::METHOD_NOTE_EXPORT
            },
            if ids.is_empty() {
                serde_json::json!({})
            } else {
                serde_json::json!({"ids": ids})
            },
            *json,
        ),
        NotesAction::Done {
            selector,
            id,
            result,
            json,
        } => (
            wire::METHOD_NOTE_DONE,
            match (selector, id) {
                (Some(selector), _) => {
                    with_account(serde_json::json!({"selector": selector, "result": result}))
                }
                (None, id) => serde_json::json!({"id": id, "result": result}),
            },
            *json,
        ),
        NotesAction::Clear { selector, id, done } => (
            if *done {
                wire::METHOD_NOTE_CLEAR_DONE
            } else {
                wire::METHOD_NOTE_CLEAR
            },
            match (selector, id) {
                _ if *done => serde_json::json!({}),
                (Some(selector), _) => with_account(serde_json::json!({"selector": selector})),
                (None, id) => serde_json::json!({"id": id}),
            },
            false,
        ),
        NotesAction::Presets { json } => (wire::METHOD_NOTE_PRESETS, serde_json::json!({}), *json),
        NotesAction::Send { .. } => unreachable!("`mp notes send` runs routed_notes_send"),
    };

    let mut connection = daemon_connection().await;
    let answer = daemon_try_call(&mut connection, method, params)
        .await
        .map_err(|error| anyhow!("{}", error.message))?;
    if json {
        println!("{}", serde_json::to_string_pretty(&answer)?);
        return Ok(());
    }
    let read = |what: &str| anyhow!("reading the daemon's {method} answer: {what}");
    match action {
        NotesAction::Add { .. } => {
            let set: NoteListing =
                serde_json::from_value(answer).map_err(|e| read(&e.to_string()))?;
            for note in &set.notes {
                println!("{} {}", "\u{2713}".green(), note_line(note));
            }
        }
        NotesAction::New { .. } | NotesAction::Edit { .. } => {
            let note: Note = serde_json::from_value(answer).map_err(|e| read(&e.to_string()))?;
            println!("{} {}", "\u{2713}".green(), note_line(&note));
        }
        NotesAction::List { .. } => {
            let listed: NoteListing =
                serde_json::from_value(answer).map_err(|e| read(&e.to_string()))?;
            print!("{}", render_notes(&listed.notes));
        }
        NotesAction::Export { .. } => {
            let export: NoteExport =
                serde_json::from_value(answer).map_err(|e| read(&e.to_string()))?;
            if export.ids.is_empty() {
                eprintln!("No open notes to export");
            }
            print!("{}", export.text);
        }
        NotesAction::Done { .. } => {
            let note: Note = serde_json::from_value(answer).map_err(|e| read(&e.to_string()))?;
            println!("{} Done: {}", "\u{2713}".green(), note_line(&note));
        }
        NotesAction::Clear { .. } => {
            let cleared: NoteCleared =
                serde_json::from_value(answer).map_err(|e| read(&e.to_string()))?;
            match cleared.removed {
                0 => println!("No note to clear"),
                1 => println!("{} Cleared 1 note", "\u{2713}".green()),
                n => println!("{} Cleared {n} notes", "\u{2713}".green()),
            }
        }
        NotesAction::Presets { .. } => {
            let presets: wire::NotePresets =
                serde_json::from_value(answer).map_err(|e| read(&e.to_string()))?;
            for preset in &presets.presets {
                let text = if preset.needs_text { " (+ text)" } else { "" };
                println!(
                    "{}  {}{text}: {}",
                    preset.key, preset.label, preset.instruction
                );
            }
        }
        NotesAction::Send { .. } => unreachable!("`mp notes send` runs routed_notes_send"),
    }
    Ok(())
}

/// `mp notes send`: what the TUI's `x` does where it reaches hc (PERSO-428).
/// `note.export` renders the prompt for the open notes and changes nothing;
/// the batch file is written and given to the agent in the hc terminal
/// [`AGENT_TERMINAL`](mp_core::agent_send::AGENT_TERMINAL), a new one started
/// in the background when none runs, since the CLI has no pane of its own;
/// only then does `note.handoff` mark the notes it exported handed off.
async fn routed_notes_send(agent: &mailypoppins::config::AgentConfig, json: bool) -> Result<()> {
    use mp_core::agent_send::{self, AGENT_TERMINAL};
    use mp_protocol::note::{self as wire, NoteExport};

    let mut connection = daemon_connection().await;
    let mut call = async |method: &str, params: serde_json::Value| -> Result<NoteExport> {
        let answer = daemon_try_call(&mut connection, method, params)
            .await
            .map_err(|error| anyhow!("{}", error.message))?;
        serde_json::from_value(answer)
            .map_err(|e| anyhow!("reading the daemon's {method} answer: {e}"))
    };
    let export = call(wire::METHOD_NOTE_EXPORT, serde_json::json!({})).await?;
    if export.ids.is_empty() {
        bail!("No open notes to send");
    }
    let agent = agent.for_client(mailypoppins::config::AgentClient::Cli);
    let command = notes_send_command(&agent)?;
    let cwd = PathBuf::from(mailypoppins::config::expand_tilde(&agent.cwd));
    if !cwd.is_dir() {
        bail!(
            "[agent] cwd {} is not a directory; the notes stay open",
            cwd.display()
        );
    }
    let now = chrono::Local::now();
    let batch = mp_core::agent_batch::write_batch(
        &mp_core::agent_batch::batch_dir(),
        &now.format("%Y%m%d-%H%M%S").to_string(),
        &export.text,
    )
    .map_err(|e| anyhow!("{e}; the notes stay open"))?;
    let outcome = send_notes_batch(
        &mut agent_send::ProcessHc,
        AGENT_TERMINAL,
        &command,
        &batch,
        &now.format("%Y-%m-%d").to_string(),
        &cwd,
    )?;
    let done = notes_sent_line(outcome, export.ids.len());
    call(
        wire::METHOD_NOTE_HANDOFF,
        serde_json::json!({ "ids": export.ids }),
    )
    .await
    .map_err(|e| anyhow!("{done}, but the notes were not marked handed off: {e}"))?;
    if json {
        let answer = serde_json::json!({
            "outcome": notes_sent_word(outcome),
            "ids": export.ids,
            "batch": batch,
        });
        println!("{}", serde_json::to_string_pretty(&answer)?);
    } else {
        println!("{} {done}", "\u{2713}".green());
    }
    Ok(())
}

/// The harness command `mp notes send` routes: `[agent] harness`'s, which
/// must start pi, the one harness the routing takes.
fn notes_send_command(agent: &mailypoppins::config::AgentConfig) -> Result<Vec<String>> {
    let Some(command) = agent.default_command() else {
        bail!(
            "[agent.commands] names no {:?}; the notes stay open",
            agent.harness
        );
    };
    if !mp_core::agent_send::routable(&command) {
        bail!(
            "`mp notes send` gives the notes only to pi, and [agent] harness is {:?}; \
             the notes stay open",
            agent.harness
        );
    }
    Ok(command)
}

/// Give `batch` to the agent in `terminal` through `hc`, a new one started
/// in the background when none runs. No `hc` here, or a refusal, is the
/// error; the notes are then to stay open.
fn send_notes_batch(
    hc: &mut dyn mp_core::agent_send::Hc,
    terminal: &str,
    command: &[String],
    batch: &std::path::Path,
    date: &str,
    cwd: &std::path::Path,
) -> Result<mp_core::agent_send::Outcome> {
    use mp_core::agent_send::{self, Outcome, Placement, Request};
    let request = Request {
        terminal,
        command,
        batch,
        date,
        cwd,
        placement: Placement::Background,
    };
    match agent_send::send(hc, request) {
        Ok(Outcome::NotRoutable) => {
            bail!("no `hc` on PATH to reach the agent with; the notes stay open")
        }
        Ok(outcome) => Ok(outcome),
        Err(e) => bail!("Cannot send the notes: {e}; the notes stay open"),
    }
}

/// The line `mp notes send` prints once the agent has `count` notes, as the
/// TUI's status line says it.
fn notes_sent_line(outcome: mp_core::agent_send::Outcome, count: usize) -> String {
    outcome
        .said(count)
        .unwrap_or_else(|| format!("Did not send {}", mp_core::agent_send::notes(count)))
}

/// The `outcome` word of `mp notes send --json`.
fn notes_sent_word(outcome: mp_core::agent_send::Outcome) -> &'static str {
    use mp_core::agent_send::Outcome;
    match outcome {
        Outcome::Sent => "sent",
        Outcome::Queued => "queued",
        Outcome::Steered => "steered",
        Outcome::Started => "started",
        Outcome::NotRoutable => "not_routable",
    }
}

/// One note in a line: its id, its state, and what it is on.
fn note_line(note: &mp_protocol::note::Note) -> String {
    let target = match &note.selector {
        Some(selector) => selector.clone(),
        None => format!("new email from {}", note.account),
    };
    let orphaned = if note.orphaned { " (orphaned)" } else { "" };
    format!(
        "{}  {:<10}  {target}{orphaned}",
        note.id,
        note.state.as_str()
    )
}

/// What `mp notes list` prints: a line per note, then indented, the mail's
/// subject, the note's preset and text, and its result.
fn render_notes(notes: &[mp_protocol::note::Note]) -> String {
    if notes.is_empty() {
        return "No notes\n".to_string();
    }
    let mut out = String::new();
    for note in notes {
        out.push_str(&note_line(note));
        out.push('\n');
        if note.selector.is_some() {
            let who = if note.draft_id.is_some() {
                format!("to {}", note.to)
            } else {
                format!("from {}", mailypoppins::parse::readable_sender(&note.from))
            };
            out.push_str(&format!("    {}, {who}\n", note.subject));
        }
        let preset = note
            .preset
            .as_deref()
            .map(|key| format!("[{key}] "))
            .unwrap_or_default();
        if !preset.is_empty() || !note.text.is_empty() {
            let text = note.text.replace('\n', "\n    ");
            out.push_str(&format!("    {preset}{text}\n"));
        }
        if let Some(result) = &note.result {
            out.push_str(&format!("    = {}\n", result.replace('\n', "\n      ")));
        }
    }
    out
}

/// `mp signature list`: the names, the account's default marked.
fn render_signature_listing(listing: &mp_protocol::signature::SignatureListing) -> String {
    if listing.names.is_empty() {
        return "No signatures (create one with `mp signature new <name>`)\n".to_string();
    }
    let mut out = String::new();
    for name in &listing.names {
        let marker = if listing.default.as_deref() == Some(name.as_str()) {
            "  (default)"
        } else {
            ""
        };
        out.push_str(&format!("{name}{marker}\n"));
    }
    out
}

/// `mp signature <action>`: every listing and every change is the daemon's
/// `signature.*`, the family the TUI's `cs` overlay and the desktop's
/// Signatures dialog call; this process only prints, and runs `$EDITOR` on
/// the file the daemon names.
async fn routed_signature(account: &str, action: SignatureAction) -> Result<()> {
    use mp_protocol::signature::{SignatureFile, SignatureListing};
    let mut connection = daemon_connection().await;
    let listing = |answer: serde_json::Value| -> Result<SignatureListing> {
        serde_json::from_value(answer).context("reading the signature listing the daemon reported")
    };
    let file = |answer: serde_json::Value| -> Result<SignatureFile> {
        serde_json::from_value(answer).context("reading the signature the daemon reported")
    };
    match action {
        SignatureAction::List { json } => {
            let answer = signature_call(
                &mut connection,
                "signature.list",
                serde_json::json!({"account": account}),
            )
            .await?;
            if json {
                println!("{}", serde_json::to_string_pretty(&answer)?);
            } else {
                print!("{}", render_signature_listing(&listing(answer)?));
            }
        }
        SignatureAction::Show { name, path } => {
            let read = file(
                signature_call(
                    &mut connection,
                    "signature.read",
                    serde_json::json!({"name": name}),
                )
                .await?,
            )?;
            if path {
                println!("{}", read.path);
            } else if read.content.ends_with('\n') || read.content.is_empty() {
                print!("{}", read.content);
            } else {
                println!("{}", read.content);
            }
        }
        SignatureAction::New { name } => {
            let created = file(
                signature_call(
                    &mut connection,
                    "signature.create",
                    serde_json::json!({"name": name}),
                )
                .await?,
            )?;
            println!("{}", created.path);
        }
        SignatureAction::Edit { name } => {
            // The daemon names the file and this process runs the editor on
            // it, as `mp draft edit` does for a draft.
            let read = file(
                signature_call(
                    &mut connection,
                    "signature.read",
                    serde_json::json!({"name": name}),
                )
                .await?,
            )?;
            run_editor(std::path::Path::new(&read.path))?;
            println!("{} Signature '{name}' edited", "\u{2713}".green());
        }
        SignatureAction::Rename { old, new } => {
            signature_call(
                &mut connection,
                "signature.rename",
                serde_json::json!({"account": account, "old": old, "new": new}),
            )
            .await?;
            println!(
                "{} Renamed signature '{old}' to '{new}'",
                "\u{2713}".green()
            );
        }
        SignatureAction::Delete { name } => {
            signature_call(
                &mut connection,
                "signature.delete",
                serde_json::json!({"account": account, "name": name}),
            )
            .await?;
            println!("{} Deleted signature '{name}'", "\u{2713}".green());
        }
        SignatureAction::Default {
            name: None,
            none: false,
        } => {
            let answer = signature_call(
                &mut connection,
                "signature.list",
                serde_json::json!({"account": account}),
            )
            .await?;
            match listing(answer)?.default {
                Some(name) => println!("{name}"),
                None => println!("(none)"),
            }
        }
        SignatureAction::Default { name, .. } => {
            signature_call(
                &mut connection,
                "signature.set_default",
                serde_json::json!({"account": account, "name": name}),
            )
            .await?;
            match name {
                Some(name) => println!(
                    "{} Default signature of {account}: '{name}'",
                    "\u{2713}".green()
                ),
                None => println!("{} {account} has no default signature", "\u{2713}".green()),
            }
        }
    }
    Ok(())
}

/// `mp config set-password`: the prompt is this process's terminal's, or the
/// line `--stdin` reads from a pipe; the value crosses the socket once, and
/// nothing else about it is written here.
///
/// Without a kind the one value is stored as both the IMAP and the SMTP
/// password, by one `config.set_password` that names no kind (PERSO-297).
async fn routed_set_password(which: Option<&str>, account: &str, stdin: bool) -> Result<()> {
    if let Some(which) = which {
        mailypoppins::config_cmd::password::check_kind(which);
    }
    let value = if stdin {
        mailypoppins::config_cmd::password::from_stdin()?
    } else {
        mailypoppins::config_cmd::password::prompt(which, account)?
    };
    let mut params = serde_json::json!({"account": account, "value": value});
    if let Some(which) = which {
        params["kind"] = serde_json::json!(which);
    }
    let mut connection = daemon_connection().await;
    daemon_try_call(&mut connection, "config.set_password", params)
        .await
        .map_err(|error| anyhow!("{}", error.message))?;
    println!(
        "{}",
        mailypoppins::config_cmd::password::stored_line(which, account)
    );
    Ok(())
}

/// `mp config reset-secrets`: the confirmation and every password prompt are
/// this process's; the unlinking and the writes are the daemon's.
async fn routed_reset_secrets() -> Result<()> {
    let (_, _, config) = routed_config_state().await?;
    let secrets_file = mailypoppins::secrets::secrets_path();
    let token_dir = mailypoppins::config::tokens_dir();

    println!("{}", "=== Reset Secrets ===".bold().cyan());
    println!();
    println!("This will:");
    println!("  - Delete {}", secrets_file.display());
    println!("  - Delete {}/*.enc", token_dir.display());
    println!("  - Prompt you to re-enter SMTP/IMAP passwords for each account");
    println!("  - For Graph accounts, you will need to re-run `mp config oauth2-login`");
    println!();
    print!("Continue? [y/N] ");
    io::stdout().flush()?;
    let mut answer = String::new();
    io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_lowercase().as_str(), "y" | "yes") {
        println!("{}", mp_client::format::CANCELLED_LINE);
        return Ok(());
    }

    let mut connection = daemon_connection().await;
    let removed = daemon_try_call(
        &mut connection,
        "config.reset_secrets",
        serde_json::json!({}),
    )
    .await
    .map_err(|error| anyhow!("{}", error.message))?;
    for path in removed["removed"].as_array().unwrap_or(&Vec::new()) {
        println!("{} Removed {}", "\u{2713}".green(), wire_str(path));
    }

    if config.accounts.is_empty() {
        println!();
        println!(
            "{} No accounts configured. Run `mp config init` to create one.",
            "\u{26a0}".yellow()
        );
        return Ok(());
    }

    println!();
    for account in &config.accounts {
        match account.auth_method {
            AuthMethod::Password => {
                println!(
                    "{} Account '{}' (Password auth)",
                    "\u{25b6}".cyan(),
                    account.name.bold()
                );
                let smtp_pw = dialoguer::Password::new()
                    .with_prompt(format!("  SMTP password for '{}'", account.name))
                    .interact()
                    .context("SMTP password input cancelled")?;
                store_password(&mut connection, &account.name, "smtp", &smtp_pw).await?;
                println!("    {} SMTP password stored", "\u{2713}".green());

                print!("  Use a separate IMAP password? [y/N] ");
                io::stdout().flush()?;
                let mut sep = String::new();
                io::stdin().read_line(&mut sep)?;
                if matches!(sep.trim().to_lowercase().as_str(), "y" | "yes") {
                    let imap_pw = dialoguer::Password::new()
                        .with_prompt(format!("  IMAP password for '{}'", account.name))
                        .interact()
                        .context("IMAP password input cancelled")?;
                    store_password(&mut connection, &account.name, "imap", &imap_pw).await?;
                    println!("    {} IMAP password stored", "\u{2713}".green());
                }
            }
            AuthMethod::Graph => {
                println!(
                    "{} Account '{}' (Graph auth) -- run `{}` to re-acquire token",
                    "\u{2139}".blue(),
                    account.name.bold(),
                    mp_core::mp_command::here(&[
                        "config",
                        "oauth2-login",
                        "--account",
                        &account.name
                    ])
                );
            }
            AuthMethod::RetiredOAuth2 => {
                println!(
                    "{} {}",
                    "\u{26a0}".yellow(),
                    mailypoppins::config::retired_oauth2_message(&account.name)
                );
            }
        }
    }

    println!();
    println!("{} Secrets reset complete.", "\u{2713}".green().bold());
    Ok(())
}

/// One password across the socket, and nothing about it anywhere else.
async fn store_password(
    connection: &mut mp_client::Connection,
    account: &str,
    kind: &str,
    value: &str,
) -> Result<()> {
    daemon_try_call(
        connection,
        "config.set_password",
        serde_json::json!({"account": account, "kind": kind, "value": value}),
    )
    .await
    .map(|_| ())
    .map_err(|error| anyhow!("{}", error.message))
}

/// `mp config oauth2-login`: the daemon runs the device flow and reports the
/// verification URL and the user code; this process renders them (`INT-04`).
async fn routed_oauth2_login(global: &GlobalConfig, account: Option<&str>) -> Result<()> {
    // The default is the client's: the first Graph account, else the first
    // account at all, which the daemon then refuses with the reason.
    let name = match account {
        Some(name) => name.to_string(),
        None => global
            .accounts
            .iter()
            .find(|a| a.auth_method == AuthMethod::Graph)
            .or_else(|| global.accounts.first())
            .ok_or_else(|| anyhow!("No accounts configured"))?
            .name
            .clone(),
    };

    let mut connection = operation_session().await;
    sign_in(&mut connection, serde_json::json!({"account": name}), &name).await
}

/// One `config.oauth2_login`, its start line, the device code as the daemon
/// reports it and the stored line: `mp config oauth2-login`'s rendering, and
/// the setup wizards' sign-in of a candidate account.
async fn sign_in(
    connection: &mut mp_client::Connection,
    params: serde_json::Value,
    name: &str,
) -> Result<()> {
    let started = daemon_try_call(connection, "config.oauth2_login", params)
        .await
        .map_err(|error| anyhow!("{}", error.message))?;
    println!("{}", paint(&mp_client::format::oauth2_start_line(name)));

    let id = wire_str(&started["operation_id"]).to_string();
    let settled = await_operation(connection, &id, |payload| {
        if payload["phase"].as_str()
            == Some(mailypoppins::daemon::methods::config::DEVICE_CODE_PHASE)
        {
            if let Some((uri, code)) = payload["message"].as_str().and_then(|m| m.split_once(' ')) {
                print!("{}", mp_client::format::oauth2_device_code_lines(uri, code));
            }
        }
    })
    .await;
    match settled {
        Settled::Done(_) => {
            println!("{}", paint(&mp_client::format::oauth2_stored_line(name)));
            Ok(())
        }
        Settled::Failed(message) => Err(anyhow!("{message}")),
    }
}

/// How long one connection test or mailbox listing may take: it dials a
/// server, so the store-read budget is too short for a slow one.
const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The setup wizards' door onto the daemon (`mailypoppins::config_cmd`).
struct DaemonWizard {
    connection: mp_client::Connection,
}

impl mailypoppins::config_cmd::WizardDaemon for DaemonWizard {
    async fn probe(
        &mut self,
        candidate: &serde_json::Value,
        check: &str,
        password: Option<&str>,
    ) -> Result<mailypoppins::config_cmd::Probe> {
        let mut params = serde_json::json!({"account": candidate, "check": check});
        if let Some(password) = password {
            params["password"] = serde_json::json!(password);
        }
        let answer =
            daemon_try_call_within(&mut self.connection, "config.probe", params, PROBE_TIMEOUT)
                .await
                .map_err(|error| anyhow!("{}", error.message))?;
        Ok(mailypoppins::config_cmd::Probe::from_answer(&answer))
    }

    async fn sign_in(&mut self, candidate: &serde_json::Value) -> Result<()> {
        let name = wire_str(&candidate["name"]).to_string();
        sign_in(
            &mut self.connection,
            serde_json::json!({"account": name, "candidate": candidate}),
            &name,
        )
        .await
    }

    async fn init(&mut self, candidate: &serde_json::Value, replace: bool) -> Result<PathBuf> {
        // The two globals the wizard has always written, so a file it makes
        // reads the same as before the daemon wrote it.
        let answer = daemon_try_call(
            &mut self.connection,
            "config.init",
            serde_json::json!({
                "account": candidate,
                "replace": replace,
                "theme": mailypoppins::tui::theme::DEFAULT_THEME_NAME,
                "notifications": false,
            }),
        )
        .await
        .map_err(|error| anyhow!("{}", error.message))?;
        Ok(PathBuf::from(wire_str(&answer["path"])))
    }

    async fn add_account(&mut self, candidate: &serde_json::Value) -> Result<()> {
        daemon_try_call(
            &mut self.connection,
            "config.add_account",
            serde_json::json!({"account": candidate}),
        )
        .await
        .map_err(|error| anyhow!("{}", error.message))?;
        Ok(())
    }

    async fn set_password(&mut self, account: &str, kind: &str, value: &str) -> Result<()> {
        daemon_try_call(
            &mut self.connection,
            "config.set_password",
            serde_json::json!({"account": account, "kind": kind, "value": value}),
        )
        .await
        .map_err(|error| anyhow!("{}", error.message))?;
        Ok(())
    }
}

/// A daemon session that will follow an operation.
///
/// A client only receives `operation.progress` and `operation.finished` if it
/// subscribed first, which `state.bootstrap` is: a session that skipped it
/// waits forever for a notification nobody addressed to it.
async fn operation_session() -> mp_client::Connection {
    let mut connection = daemon_connection().await;
    match connection.subscribe_within(DAEMON_TIMEOUT).await {
        Ok(_) => connection,
        Err(mp_client::ClientError::Rpc(error)) => {
            eprintln!("{} {}", "\u{2717}".red(), error.message);
            std::process::exit(1);
        }
        Err(e) => unanswered("state.bootstrap", e),
    }
}

/// Start one operation of the admin slice and wait for its result, raising the
/// refusal the daemon spelled out.
///
/// `next` is what the diagnostic says to do when the daemon went away while
/// the operation ran: [`RUN_AGAIN`](mailypoppins::daemon::client::RUN_AGAIN)
/// for one a second run cannot repeat the effect of, else how to check what
/// the first run did ([`event_write_next`]).
async fn run_admin_operation(
    connection: &mut mp_client::Connection,
    method: &str,
    params: serde_json::Value,
    account: &str,
    next: &str,
) -> Result<serde_json::Value> {
    match run_operation_awaiting_open(connection, method, params, DAEMON_TIMEOUT).await {
        Ok(Settled::Done(result)) => Ok(result),
        Ok(Settled::Failed(message)) => Err(anyhow!("{message}")),
        Err(mp_client::ClientError::Rpc(error)) => Err(refusal(account, error)),
        Err(e @ (mp_client::ClientError::Closed | mp_client::ClientError::Io(_))) => {
            mailypoppins::daemon::client::went_away(&format!("{method}: {e}"), next)
        }
        Err(e) => unanswered(method, e),
    }
}

/// What to do when the daemon went away while `method` wrote `event` of
/// `account` and told someone of it: the answer, the change or the
/// cancellation may have reached the organizer or the attendees already, and
/// a second run would mail them a second one, so the line says how to check
/// first. A server event's state comes back with a sync; an invitation
/// mail's (`imip:`) reply or change goes out through the outbox.
fn event_write_next(method: &str, account: &str, event: &str) -> String {
    let (what, who, again) = match method {
        "event.respond" => ("the answer", "the organizer", "answering again"),
        "event.update" => ("the change", "the attendees", "changing it again"),
        _ => ("the cancellation", "the attendees", "cancelling it again"),
    };
    let show = mp_core::mp_command::here(&["event", "show", event, "-A", account]);
    if event.starts_with("imip:") {
        let outbox = mp_core::mp_command::here(&["outbox", "list", "-A", account]);
        return format!(
            "{what} may already have gone to {who}: check `{outbox}` and `{show}` before {again}"
        );
    }
    let sync = mp_core::mp_command::here(&["sync", "-A", account]);
    let check = if method == "event.respond" {
        "check your answer with"
    } else {
        "check the event with"
    };
    format!(
        "{what} may already have reached {who}: run `{sync}`, then {check} `{show}` before {again}"
    )
}

/// Wait for an operation this slice started, with no progress to render: a
/// store gc, a calendar rebuild, a cutover or a retention sweep, each of
/// which a second run does again from what the first left.
async fn settle(
    connection: &mut mp_client::Connection,
    started: &serde_json::Value,
) -> Result<serde_json::Value> {
    settle_or(connection, started, mailypoppins::daemon::client::RUN_AGAIN).await
}

/// [`settle`], with `next` for what to do when the daemon went away first.
async fn settle_or(
    connection: &mut mp_client::Connection,
    started: &serde_json::Value,
    next: &str,
) -> Result<serde_json::Value> {
    match connection.settle(started).await {
        Ok(Settled::Done(result)) => Ok(result),
        Ok(Settled::Failed(message)) => Err(anyhow!("{message}")),
        Err(_) => mailypoppins::daemon::client::went_away(
            "the connection closed with an operation still running",
            next,
        ),
    }
}

/// Run the editor `mp_core::editor` resolves on `path` in this terminal and
/// wait for it: an editor is a terminal session, which only the client has.
fn run_editor(path: &std::path::Path) -> Result<()> {
    let editor = mp_core::editor::template();
    let status = mp_core::editor::command(&editor, path)
        .map_err(|e| anyhow!("{e}"))?
        .status()
        .with_context(|| format!("running {editor}"))?;
    if !status.success() {
        return Err(anyhow!("{editor} exited with {status}"));
    }
    Ok(())
}

/// `mp config open` (PERSO-320): `config.toml` in the editor, then a
/// `config.reload` when the editor changed it, and the outcome in words.
///
/// The daemon reads the file once and nothing watches it, so without the
/// reload an edit waited for the next restart, and a key the load ignores
/// showed only as a warning on the next command. An unchanged file asks the
/// daemon nothing; a changed one reaches it the way every other `mp config`
/// command that touches the configuration does, starting one if none runs.
async fn cmd_config_open() -> Result<()> {
    let path = config_path();
    let shown = path.display().to_string();
    if !path.exists() {
        eprintln!(
            "{} Config file not found at {shown}. Run `mp config init` to create it.",
            "\u{2717}".red()
        );
        std::process::exit(1);
    }
    let before = std::fs::read(&path).with_context(|| format!("reading {shown}"))?;
    run_editor(&path)?;
    // A file the editor removed is not reloaded: the daemon would read its
    // absence as "no configuration" and stop every account.
    let after = std::fs::read_to_string(&path).with_context(|| format!("reading {shown}"))?;
    if after.as_bytes() == before {
        println!("{}", mp_client::format::config_unchanged_line(&shown));
        return Ok(());
    }
    let warnings = mailypoppins::config::config_warnings(&after);

    let mut connection = daemon_connection().await;
    let answer = daemon_try_call_within(
        &mut connection,
        "config.reload",
        serde_json::json!({}),
        DAEMON_MUTATION_TIMEOUT,
    )
    .await;
    let refused = match answer {
        Ok(result) => {
            let list = |key: &str| -> Vec<String> {
                result[key]
                    .as_array()
                    .map(|names| {
                        names
                            .iter()
                            .filter_map(|name| name.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default()
            };
            println!(
                "{} {}",
                "\u{2713}".green(),
                mp_client::format::config_reloaded_line(
                    &list("added"),
                    &list("updated"),
                    &list("removed")
                )
            );
            false
        }
        Err(error) => {
            let Some(refusal) = mp_client::format::config_refusal(&error) else {
                return Err(anyhow!("{}", error.message));
            };
            eprintln!(
                "{} {}",
                "\u{2717}".red(),
                mp_client::format::config_refused_line(&refusal)
            );
            eprintln!("  {}", mp_client::format::CONFIG_KEPT_LINE);
            true
        }
    };
    for warning in &warnings {
        eprintln!(
            "{} {}",
            "\u{26a0}".yellow(),
            mp_client::format::config_warning_line(&shown, warning)
        );
    }
    if refused {
        std::process::exit(1);
    }
    Ok(())
}

/// Whether a refusal is the daemon saying this account has no store at all,
/// which several commands of this slice report as a note and walk past.
fn is_storeless(error: &mp_protocol::RpcError) -> bool {
    error.code == mp_protocol::ErrorCode::AccountNotReady.code()
}

/// The command and, where the no-daemon list distinguishes one, the
/// subcommand, as they were typed.
///
/// Taken from clap's own [`ArgMatches`](clap::ArgMatches) rather than from a
/// match over [`Commands`], so the strings are the ones on the command line,
/// kebab-case and all, and a renamed variant cannot silently move a command on
/// or off [`mailypoppins::daemon::client::needs_daemon`]'s list.
fn invocation(matches: &clap::ArgMatches) -> (Option<&str>, Option<&str>) {
    let command = matches.subcommand_name();
    let subcommand = matches
        .subcommand()
        .and_then(|(_, inner)| inner.subcommand_name());
    (command, subcommand)
}

/// `--all-accounts` beside `-A`, wherever `-A` was written.
///
/// The `conflicts_with = "account"` on each `--all-accounts` catches `-A` only
/// when it follows the subcommand: clap checks a subcommand's conflicts against
/// its own matches, and a global flag written before the subcommand is
/// propagated into them after that check. This is the same refusal for the
/// other spelling, so `mp -A work draft send-approved --all-accounts` cannot
/// send every account's drafts.
fn refuse_all_accounts_with_selector(cli: &Cli) -> std::result::Result<(), clap::Error> {
    let all_accounts = match &cli.command {
        Some(Commands::Draft {
            action: DraftAction::SendApproved { all_accounts, .. },
        }) => *all_accounts,
        Some(Commands::Sync { all_accounts, .. }) => *all_accounts,
        Some(Commands::Util {
            action: UtilAction::Gc { all_accounts, .. },
        }) => *all_accounts,
        _ => false,
    };
    if all_accounts && cli.account.is_some() {
        return Err(conflict(
            "the argument '--all-accounts' cannot be used with '--account <ACCOUNT>'",
        ));
    }
    Ok(())
}

/// The topic groups of `mp --help`, in the order printed, each command under
/// one heading. clap has no headings for subcommands (its `Commands:` block
/// is one list), so [`cli_command`] renders this table into the top-level
/// help template. A command missing here still prints, under "Other
/// commands:", and fails `every_command_sits_in_one_help_group`.
const COMMAND_GROUPS: &[(&str, &[&str])] = &[
    (
        "Mail",
        &[
            "draft",
            "outbox",
            "mail",
            "attachment",
            "notes",
            "mailbox",
            "sync",
            "watch",
            "block",
        ],
    ),
    ("Calendar", &["calendar", "event"]),
    (
        "Setup",
        &[
            "account",
            "config",
            "signature",
            "contacts",
            "hooks",
            "daemon",
            "completions",
        ],
    ),
    ("Maintenance", &["util", "help"]),
];

/// The flat command names 0.14 replaced with nouns and verbs (PERSO-436),
/// each with what to type now. An old name runs nothing: it fails as a usage
/// error naming its replacement ([`renamed_command`]).
//
// Remove in 0.16, with `renamed_command` and its call in `main`: the old
// names are refused this way for 0.14 and 0.15 only.
const RENAMED_COMMANDS: &[(&str, &str)] = &[
    ("new", "`mp draft new`"),
    ("reply", "`mp draft reply`"),
    ("forward", "`mp draft forward`"),
    ("edit", "`mp draft edit`"),
    ("list", "`mp draft list`"),
    ("path", "`mp draft path`"),
    ("validate", "`mp draft validate`"),
    ("mark-approved", "`mp draft approve`"),
    ("mark-draft", "`mp draft unapprove`"),
    ("send", "`mp draft send`"),
    ("send-approved", "`mp draft send-approved`"),
    ("list-mailboxes", "`mp mailbox list`"),
    ("list-messages", "`mp mail list`"),
    ("show", "`mp mail show`"),
    ("search", "`mp mail search`"),
    ("open", "`mp attachment open`"),
    ("save", "`mp attachment save`"),
    ("export", "`mp mail export`"),
    ("archive", "`mp mail archive`"),
    ("move", "`mp mail move`"),
    (
        "delete",
        "`mp draft delete` for a draft or `mp mail delete` for received mail",
    ),
    ("block", "`mp block add`"),
    ("unblock", "`mp block remove`"),
    ("blocked", "`mp block list`"),
    (
        "invite",
        "`mp event respond <selector> accept|tentative|decline`",
    ),
    ("store", "`mp util gc`"),
    ("cutover", "`mp util cutover`"),
    ("dump-mailbox", "`mp util dump-mailbox`"),
    ("dump-keys", "`mp util dump-keys`"),
];

/// What `mp send --invite` and `mp draft send --invite` became (PERSO-437),
/// the end of [`renamed_command`]'s error for them.
//
// Remove in 0.16 with `RENAMED_COMMANDS`.
const INVITE_REPLACEMENT: &str = "`mp event create`, which mails the invitation from an \
     account without a server calendar (--summary for --subject, --body for --description; \
     --to, --cc, --start, --end, --duration, --location, --uid, --sequence and -s as before). \
     `mp event create --help` lists its flags.";

/// The usage error for an old flat command name, read off `args` (the whole
/// argv, program name first) before clap parses it.
///
/// The command is the first word that is neither an option nor the value of
/// one, which skips the global options written before it (`-A work`,
/// `--profile=dev`) whatever clap defines them as; nothing after `--` is a
/// command. Only that first word is read (and for `block`, both an old
/// command and a new noun, the one after it), so `mp draft list` or a
/// selector further on never matches.
///
/// The one word it shares with something else is the bare `mp <SELECTOR>`
/// draft preview: a draft whose id is an old name. Before 0.14 clap took that
/// word as the command (a subcommand wins over the positional), so such a
/// draft was never previewable by its bare id; refusing it here takes nothing
/// away, and `mp drafts/<id>` previews it as before.
fn renamed_command<I, S>(args: I) -> Option<clap::Error>
where
    I: IntoIterator<Item = S>,
    S: AsRef<std::ffi::OsStr>,
{
    let cmd = <Cli as clap::CommandFactory>::command();
    let mut words = args
        .into_iter()
        .skip(1)
        .map(|word| word.as_ref().to_string_lossy().into_owned());
    // Nothing after `--` is a command.
    let command = first_word(&mut words, &[&cmd]).filter(|word| word != "--")?;
    let rest: Vec<String> = words.collect();
    // `--invite` on either spelling of the send was an invitation, which
    // `mp event create` sends now (PERSO-437).
    let invite = rest
        .iter()
        .take_while(|word| *word != "--")
        .any(|word| word == "--invite");
    // The verb after `draft` is its first word that is no option, the
    // global ones and the draft verbs' skipped (`mp draft -A work send`).
    let draft_verb = || {
        let noun = cmd.find_subcommand("draft")?;
        let mut options: Vec<&clap::Command> = vec![&cmd, noun];
        options.extend(noun.get_subcommands());
        first_word(&mut rest.iter().cloned(), &options)
    };
    let invite_send = match command.as_str() {
        "send" => Some("send"),
        "draft" if draft_verb().as_deref() == Some("send") => Some("draft send"),
        _ => None,
    };
    if let (Some(send), true) = (invite_send, invite) {
        return Some(cli_command().bin_name("mp").error(
            clap::error::ErrorKind::InvalidSubcommand,
            format!("`mp {send} --invite` was replaced in 0.14: use {INVITE_REPLACEMENT}"),
        ));
    }
    let (old, new) = RENAMED_COMMANDS
        .iter()
        .find(|(old, _)| *old == command.as_str())?;
    // `block` is an old command and a new noun: `mp block add` is today's,
    // `mp block someone@example.com` yesterday's. The first word after it
    // that is not an option decides, the options of the noun's verbs (the old
    // command's) and the global ones skipped; nothing at all is left to clap.
    if let Some(noun) = cmd.find_subcommand(old) {
        let mut options: Vec<&clap::Command> = vec![&cmd, noun];
        options.extend(noun.get_subcommands());
        let mut after = rest.iter().cloned();
        let next = match first_word(&mut after, &options) {
            Some(word) if word == "--" => after.next(),
            next => next,
        };
        match next {
            None => return None,
            Some(word) if noun.find_subcommand(&word).is_some() || word == "help" => return None,
            Some(_) => {}
        }
    }
    Some(cli_command().bin_name("mp").error(
        clap::error::ErrorKind::InvalidSubcommand,
        format!("`mp {old}` was renamed in 0.14: use {new}. `mp --help` lists the commands."),
    ))
}

/// The first word of `words` that is neither an option nor the value of one,
/// or `--` itself, for [`renamed_command`]. An option takes the next word as
/// its value when one of `commands` defines it as taking one (`-A work`); its
/// `--opt=value` and `-Avalue` forms carry theirs.
fn first_word(
    words: &mut impl Iterator<Item = String>,
    commands: &[&clap::Command],
) -> Option<String> {
    let takes_value = |arg: &clap::Arg| !arg.is_positional() && arg.get_action().takes_values();
    let long_takes_value = |name: &str| {
        commands
            .iter()
            .flat_map(|cmd| cmd.get_arguments())
            .any(|arg| takes_value(arg) && arg.get_long() == Some(name))
    };
    let short_takes_value = |short: char| {
        commands
            .iter()
            .flat_map(|cmd| cmd.get_arguments())
            .any(|arg| takes_value(arg) && arg.get_short() == Some(short))
    };
    loop {
        let word = words.next()?;
        if word == "--" {
            return Some(word);
        }
        if let Some(long) = word.strip_prefix("--") {
            if !long.contains('=') && long_takes_value(long) {
                words.next();
            }
            continue;
        }
        if let Some(shorts) = word.strip_prefix('-').filter(|s| !s.is_empty()) {
            // `-A work` takes the next word; `-Awork` carries its value.
            let mut chars = shorts.chars();
            if let (Some(short), None) = (chars.next(), chars.next()) {
                if short_takes_value(short) {
                    words.next();
                }
            }
            continue;
        }
        return Some(word);
    }
}

/// The clap command of `mp`, its top-level help grouped by [`COMMAND_GROUPS`].
fn cli_command() -> clap::Command {
    let cmd = <Cli as clap::CommandFactory>::command();
    // Read off a built copy, the only one that lists clap's own `help`
    // subcommand; `cmd` itself stays unbuilt, for `get_matches` to name the
    // binary from argv as it builds it.
    let mut built = cmd.clone();
    built.build();
    let template = grouped_help_template(&built);
    cmd.help_template(template)
}

/// clap's default help template with its one `Commands:` block replaced by
/// a block per topic group, laid out and styled the way clap lays out its
/// own: names in the literal style, descriptions in one column.
fn grouped_help_template(cmd: &clap::Command) -> String {
    let styles = cmd.get_styles();
    let (header, literal) = (styles.get_header(), styles.get_literal());
    let visible: Vec<&clap::Command> = cmd.get_subcommands().filter(|s| !s.is_hide_set()).collect();
    let width = visible
        .iter()
        .map(|s| s.get_name().len())
        .max()
        .unwrap_or(0);
    let ungrouped: Vec<&str> = visible
        .iter()
        .map(|s| s.get_name())
        .filter(|name| !COMMAND_GROUPS.iter().any(|(_, names)| names.contains(name)))
        .collect();
    let groups = COMMAND_GROUPS
        .iter()
        .copied()
        .chain((!ungrouped.is_empty()).then_some(("Other", ungrouped.as_slice())));
    let mut blocks = String::new();
    for (topic, names) in groups {
        blocks.push_str(&format!("{header}{topic} commands:{header:#}\n"));
        for name in names {
            let Some(sub) = visible.iter().find(|s| s.get_name() == *name) else {
                continue;
            };
            let about = sub.get_about().map(|a| a.to_string()).unwrap_or_default();
            let pad = " ".repeat(width - name.len());
            blocks.push_str(&format!("  {literal}{name}{literal:#}{pad}  {about}\n"));
        }
        blocks.push('\n');
    }
    format!(
        "{{before-help}}{{about-with-newline}}\n\
         {{usage-heading}} {{usage}}\n\n\
         {blocks}\
         {header}Arguments:{header:#}\n{{positionals}}\n\n\
         {header}Options:{header:#}\n{{options}}{{after-help}}"
    )
}

/// A usage conflict clap's own checks cannot see, reported the way clap
/// reports one, under the binary's name rather than the crate's.
fn conflict(message: impl std::fmt::Display) -> clap::Error {
    cli_command()
        .bin_name("mp")
        .error(clap::error::ErrorKind::ArgumentConflict, message)
}

/// `-A` on a command that names no account, wherever `-A` was written.
///
/// The daemon's lifecycle, the shell completions, the key dump, the account
/// listing and the six `mp config` commands that are about the whole file
/// (`init`, `show`, `add-account`, `reset-secrets`, `path`, `open`) act on no
/// account,
/// so an `-A` there is a mistake to report rather than a value to ignore:
/// `mp daemon status -A alpha` used to be accepted and mean nothing. Each of
/// them shadows the global flag with a hidden [`NoAccount`], which keeps it
/// out of their help, and this refuses it, whether it was written before the
/// subcommand or after it.
fn refuse_account_where_meaningless(
    cli: &Cli,
    command_label: &str,
) -> std::result::Result<(), clap::Error> {
    let shadowed = match &cli.command {
        Some(Commands::Daemon { no_account, .. })
        | Some(Commands::Completions { no_account, .. })
        | Some(Commands::Util {
            action: UtilAction::DumpKeys { no_account, .. },
        })
        | Some(Commands::Account { no_account, .. }) => no_account,
        Some(Commands::Config { action }) => match action {
            ConfigAction::Init { no_account }
            | ConfigAction::Show { no_account }
            | ConfigAction::ResetSecrets { no_account }
            | ConfigAction::AddAccount { no_account }
            | ConfigAction::Path { no_account }
            | ConfigAction::Open { no_account } => no_account,
            ConfigAction::SetPassword { .. } | ConfigAction::Oauth2Login => return Ok(()),
        },
        _ => return Ok(()),
    };
    if shadowed.account.is_some() || cli.account.is_some() {
        return Err(conflict(format!(
            "the argument '--account <ACCOUNT>' cannot be used with 'mp {command_label}', \
             which acts on no account"
        )));
    }
    Ok(())
}

/// Write the `shell` completion script for `mp` to `out`.
fn write_completions(shell: clap_complete::Shell, out: &mut dyn Write) -> Result<()> {
    let mut cmd = cli_command();
    clap_complete::generate(shell, &mut cmd, "mp", out);
    Ok(())
}

fn main() -> Result<()> {
    // Before anything resolves a path: a `cargo test` build of this binary
    // would otherwise resolve into the test sandbox (PERSO-369).
    mp_core::config::use_real_directories();
    // Two steps rather than `Cli::parse()`, which is these two: the matches
    // carry the typed command name that the daemon policy is written in.
    // `get_matches` answers `--help` and `--version` and exits, exactly as
    // `parse` does, so the help surface does not move.
    if let Some(error) = renamed_command(std::env::args_os()) {
        error.exit();
    }
    let matches = cli_command().get_matches();
    let cli =
        <Cli as clap::FromArgMatches>::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    // A closed stdout ends every command but the daemon itself, whose stdout
    // nobody reads and whose tasks must outlive a failed print.
    let serves = matches!(
        &cli.command,
        Some(Commands::Daemon {
            action: mailypoppins::daemon::lifecycle::DaemonAction::Run { .. },
            ..
        })
    );
    if !serves {
        end_on_a_closed_pipe();
    }
    // The profile picks the config and data roots, so it is settled before
    // the log file or anything else resolves a path, and while this process
    // still has one thread, since settling it writes `MAILYPOPPINS_PROFILE`
    // for the children to inherit (PERSO-176). A refusal is a usage error.
    if let Err(e) = mp_core::profile::apply(cli.profile.as_deref()) {
        eprintln!("{} {e}", "\u{2717}".red());
        std::process::exit(2);
    }
    // A read that is a few requests on one connection has nothing to run in
    // parallel, so it runs on this thread rather than starting a worker per
    // core first (one per core on a 12-core host, before the first byte goes
    // to the socket). Everything else keeps the multi-thread runtime: the
    // daemon and the TUI need it, and a command that runs engine code here may
    // reach `block_in_place`, which a current-thread runtime refuses.
    let one_connection_read = matches!(
        &cli.command,
        Some(
            Commands::Mail {
                action: MailAction::List { .. }
            } | Commands::Mail {
                action: MailAction::Show { .. }
            } | Commands::Mail {
                action: MailAction::Search { .. }
            } | Commands::Draft {
                action: DraftAction::List { .. }
            } | Commands::Block {
                action: BlockAction::List { .. }
            } | Commands::Notes {
                action: NotesAction::List { .. }
            } | Commands::Calendar {
                action: CalendarAction::List { .. }
            }
        )
    );
    let mut runtime = if one_connection_read {
        tokio::runtime::Builder::new_current_thread()
    } else {
        tokio::runtime::Builder::new_multi_thread()
    };
    runtime
        .enable_all()
        .build()
        .context("starting the async runtime")?
        .block_on(run(matches, cli))
}

/// A closed stdout ends the command the way it ends `cat`, with nothing on
/// stderr: `mp mail list --json | head` stops once `head` has its lines.
///
/// Rust ignores SIGPIPE, so a print to a closed pipe is a panic in `println!`
/// rather than the end of the process. The disposition stays ignored, since a
/// write to a daemon socket that went away must stay an error the client can
/// report; the panic hook instead recognises the failed print, by the sentence
/// `std` panics with and the EPIPE it carries, and ends the process by the
/// signal it would have died of. Any other panic goes to the hook before it.
fn end_on_a_closed_pipe() {
    let next = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info.payload();
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied());
        let closed_pipe = message.is_some_and(|message| {
            message.starts_with("failed printing to std")
                && message.ends_with(&format!("(os error {})", libc::EPIPE))
        });
        if closed_pipe {
            end_by_the_closed_pipe();
        }
        next(info);
    }));
}

/// End the process by SIGPIPE, the status a shell reports as 141.
fn end_by_the_closed_pipe() -> ! {
    // SAFETY: the default disposition for SIGPIPE, then the signal raised in
    // this thread, which terminates the process; no handler runs.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        libc::raise(libc::SIGPIPE);
    }
    std::process::exit(128 + libc::SIGPIPE)
}

async fn run(matches: clap::ArgMatches, cli: Cli) -> Result<()> {
    init_logging();
    refuse_all_accounts_with_selector(&cli).unwrap_or_else(|e| e.exit());
    let (command_name, subcommand_name) = invocation(&matches);
    let command_label = match (command_name, subcommand_name) {
        (Some(command), Some(sub)) => format!("{command} {sub}"),
        (Some(command), None) => command.to_string(),
        _ => "(no subcommand)".to_string(),
    };
    refuse_account_where_meaningless(&cli, &command_label).unwrap_or_else(|e| e.exit());

    // Asking a command that can never reach the daemon to prove it did is a
    // mistake in the test, not a failure of the command, and saying so here
    // costs less than debugging an exit 1 from the end of the run.
    if mailypoppins::daemon::client::routing_required()
        && !mailypoppins::daemon::client::needs_daemon(command_name, subcommand_name)
    {
        eprintln!(
            "{} `mp {command_label}` is on the no-daemon list, so {} cannot be satisfied",
            "\u{2717}".red(),
            mailypoppins::daemon::client::REQUIRE_ENV,
        );
        std::process::exit(1);
    }

    info!(
        "mailypoppins started: {:?}",
        std::env::args().collect::<Vec<_>>()
    );

    // The daemon commands own their startup order (MIG-04, config load, socket)
    // and must not run the client preamble below, which loads secrets and SMTP
    // credentials this process has no use for.
    if let Some(Commands::Daemon { action, .. }) = &cli.command {
        let code = mailypoppins::daemon::lifecycle::dispatch(action.clone()).await;
        std::process::exit(code);
    }

    // A completion script is generated from the clap definition alone: no
    // config, no secrets, no daemon, and nothing on stderr to pollute an eval.
    if let Some(Commands::Completions { shell, .. }) = &cli.command {
        // Rendered into a buffer first: clap_complete panics on a write error,
        // and `mp completions zsh | head` closing the pipe is not one.
        let mut script = Vec::new();
        write_completions(*shell, &mut script)?;
        match io::stdout().write_all(&script) {
            Err(e) if e.kind() == io::ErrorKind::BrokenPipe => end_by_the_closed_pipe(),
            other => other?,
        }
        return Ok(());
    }

    // Move a pre-#0022 ~/.config/email directory before anything reads config
    // or secrets out of it. A failure here is fatal: the alternative is running
    // against an empty config and silently re-prompting for every password.
    if let Err(e) = mailypoppins::config::migrate_legacy_config_dir() {
        eprintln!("{} {}", "\u{2717}".red(), e);
        std::process::exit(1);
    }

    // Load global config from ~/.config/mailypoppins/config.toml
    // A warning (a key the load ignored, PERSO-118) goes to stderr as well as
    // the log, because a config typo otherwise surfaces only as a command
    // that cannot find what the user believes they configured.
    let global_config = match mailypoppins::config::load_global_config_with_warnings() {
        Ok((config, warnings)) => {
            for warning in &warnings {
                eprintln!("{} {}: {warning}", "⚠".yellow(), config_path().display());
            }
            config
        }
        Err(e) => {
            eprintln!("{} {}", "⚠".yellow(), e);
            eprintln!("  Some commands may not work without proper configuration.");
            GlobalConfig::default()
        }
    };

    // Copy any legacy `[accounts.*.signatures]` tables into the app-managed
    // signatures directory + state file (#0107), before anything resolves a
    // signature out of them. Non-fatal: a signature that fails to migrate
    // costs a warning, not a startup.
    if let Err(e) = mailypoppins::signatures::migrate_config_signatures(&global_config) {
        eprintln!("{} signature migration: {e:#}", "⚠".yellow());
    }

    // The TUI opens no secret: whether an account has its passwords and token
    // is the daemon's `account.credentials`, and every send and sync is a
    // daemon call. So a launch of it skips the two secret reads below, the
    // backend's opening and the SMTP credential load, which every other
    // command still runs for the lines they print.
    let launches_tui = cli.command.is_none() && cli.selector.is_none();

    // Initialize the secrets backend (encrypted file by default, or OS keyring
    // if the user opted in via `secrets_backend = "keyring"` in config.toml).
    let secrets = if launches_tui {
        Ok(())
    } else {
        mailypoppins::config::init_secrets_backend(&global_config)
    };
    // `mp config reset-secrets` is the command the undecryptable-file refusal
    // names, so that refusal must not stop it (PERSO-199): it reads no secret,
    // and over a file this machine cannot decrypt it skips the SMTP load below
    // rather than warn that the backend never opened.
    let resets_secrets = matches!(
        &cli.command,
        Some(Commands::Config {
            action: ConfigAction::ResetSecrets { .. }
        })
    );
    let mut secrets_open = true;
    if let Err(e) = secrets {
        match &e {
            mailypoppins::secrets::SecretsError::Undecryptable(_, _) if resets_secrets => {
                secrets_open = false;
            }
            mailypoppins::secrets::SecretsError::Undecryptable(_, _) => {
                eprintln!("{} {}", "\u{2717}".red(), e);
                std::process::exit(1);
            }
            mailypoppins::secrets::SecretsError::Other(err) => {
                eprintln!(
                    "{} Could not initialize secrets backend: {}",
                    "\u{26a0}".yellow(),
                    err
                );
            }
        }
    }

    // Resolve which account to use
    let account_config: mailypoppins::config::AccountConfig = if let Some(ref name) = cli.account {
        global_config
            .accounts
            .iter()
            .find(|a| a.name == *name)
            .cloned()
            .unwrap_or_else(|| {
                eprintln!("{} Account '{}' not found in config", "⚠".yellow(), name);
                mailypoppins::config::AccountConfig::default()
            })
    } else {
        global_config.accounts.first().cloned().unwrap_or_default()
    };

    // Load SMTP config from account config + keyring.
    //
    // Unused from P4-U14, when the invitation answer (then `mp invite`) started submitting its reply through
    // the daemon (`event.respond` since PERSO-200), and deleted with the rest of the direct engine paths by
    // P4-U15. The call itself stays: the two warning lines it prints when there
    // are no credentials are part of what every command has always printed.
    // A Graph account sends through Graph and has no SMTP transport by design,
    // so it skips the load and its warning, as does an account whose one
    // server is its calendar's (PERSO-318), and so does the nameless
    // stand-in for no account at all: no configuration, or an `-A` naming
    // none, which the lines above have already said (PERSO-199).
    let _smtp_config = if launches_tui
        || !secrets_open
        || account_config.name.is_empty()
        || account_config.auth_method == AuthMethod::Graph
        || account_config.syncs_only_a_calendar()
    {
        None
    } else {
        Some(SmtpConfig::load(&account_config).unwrap_or_else(|e| {
            eprintln!("{} Could not load SMTP config: {}", "⚠".yellow(), e);
            eprintln!("  Some commands may not work without proper configuration.");
            SmtpConfig {
                account: account_config.name.clone(),
                host: "localhost".to_string(),
                port: 465,
                username: String::new(),
                password: String::new(),
                default_from: "user@example.com".to_string(),
                accept_invalid_certs: false,
            }
        }))
    };

    match cli.command {
        Some(Commands::Draft {
            action: DraftAction::Send { selector, yes },
        }) => {
            // The account this command is bound to picked the transport before
            // the selector was read, so a cross-account selector fails loudly
            // rather than sending from the wrong account.
            ensure_selector_account_matches(&selector, &account_config)?;
            routed_send(&account_config, &selector, yes).await?;
        }

        // `--all-accounts` is a loop over the same body rather than a second
        // code path, in configuration order, and it keeps going past an account
        // with nothing to send (#0071).
        Some(Commands::Draft {
            action: DraftAction::SendApproved { all_accounts, yes },
        }) => {
            let accounts: Vec<mailypoppins::config::AccountConfig> = if all_accounts {
                global_config.accounts.clone()
            } else {
                vec![account_config.clone()]
            };
            if accounts.is_empty() {
                return Err(anyhow!("No account configured (check `mp config show`)"));
            }
            for account_config in accounts {
                routed_send_approved(&account_config, yes).await?;
            }
        }

        Some(Commands::Draft {
            action: DraftAction::List { status, json },
        }) => {
            let listing: mp_protocol::draft::DraftListing = draft_call(
                &account_config.name,
                "draft.list",
                serde_json::json!({
                    "account": account_config.name,
                    "status": status.map(DraftStatusFilter::as_str),
                }),
            )
            .await?;
            // The collisions first, because the index reported them before it
            // was read; the skipped files after the listing they are missing
            // from. Both are warnings about the directory: exit code 0.
            eprint!(
                "{}",
                mailypoppins::draft_cmd::render_collisions(&listing.collisions)
            );
            if json {
                println!("{}", serde_json::to_string_pretty(&listing)?);
            } else {
                print!("{}", mailypoppins::draft_cmd::render_list(&listing));
            }
            eprint!(
                "{}",
                mailypoppins::draft_cmd::render_skipped(&listing.skipped)
            );
        }

        Some(Commands::Draft {
            action: DraftAction::Validate { selector },
        }) => {
            let account_config = match &selector {
                Some(sel) => account_for_selector(sel, &account_config, &global_config)?,
                None => account_config.clone(),
            };
            let validation: mp_protocol::draft::DraftValidation = draft_call(
                &account_config.name,
                "draft.validate",
                serde_json::json!({"account": account_config.name, "selector": selector}),
            )
            .await?;
            print!(
                "{}",
                mailypoppins::draft_cmd::render_validation(&validation)
            );
            // The daemon refuses nothing about an invalid draft: reporting one
            // is its answer, and the exit code is this process's decision.
            if mailypoppins::draft_cmd::invalid_count(&validation) > 0 {
                mailypoppins::daemon::client::enforce_routing(&command_label);
                std::process::exit(1);
            }
        }

        Some(Commands::Draft {
            action: DraftAction::Approve { selector },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            routed_mark(&account_config.name, &selector, true).await?;
        }

        Some(Commands::Draft {
            action: DraftAction::Unapprove { selector },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            routed_mark(&account_config.name, &selector, false).await?;
        }

        Some(Commands::Draft {
            action: DraftAction::Resolve { selector, keep },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            routed_resolve(&account_config.name, &selector, keep).await?;
        }

        Some(Commands::Draft {
            action:
                DraftAction::New {
                    name,
                    to,
                    cc,
                    subject,
                    body,
                    signature,
                },
        }) => {
            // The `.md` suffixing rule is the daemon's, because the daemon owns
            // the directory the file lands in. Recipients, subject and body go
            // in with the create, so the draft is whole when it is written.
            let mut params = with_params(
                serde_json::json!({"account": account_config.name, "name": name}),
                with_params(signature.params(), body.read()?),
            );
            if !to.is_empty() || !cc.is_empty() || subject.is_some() {
                params["headers"] = serde_json::json!({
                    "to": to.join(", "),
                    "cc": cc.join(", "),
                    "bcc": "",
                    "subject": subject.unwrap_or_default(),
                });
            }
            let created: mp_protocol::draft::DraftCreated =
                draft_call(&account_config.name, "draft.create", params).await?;
            hand_back(
                &format!("{} {}", "\u{2713}".green(), created.selector),
                &created.selector,
            );
        }

        Some(Commands::Draft {
            action: DraftAction::Path { selector },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            let location: mp_protocol::draft::DraftLocation = draft_call(
                &account_config.name,
                "draft.path",
                serde_json::json!({"account": account_config.name, "selector": selector}),
            )
            .await?;
            println!("{}", location.path);
        }

        Some(Commands::Draft {
            action: DraftAction::Edit { selector },
        }) => {
            // The daemon names the file and this process runs the editor on it:
            // an editor is a terminal session, which only the client has.
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            let location: mp_protocol::draft::DraftLocation = draft_call(
                &account_config.name,
                "draft.path",
                serde_json::json!({"account": account_config.name, "selector": selector}),
            )
            .await?;
            run_editor(std::path::Path::new(&location.path))?;
            hand_back(
                &format!("{} {}", "\u{2713}".green(), location.selector),
                &location.selector,
            );
        }

        Some(Commands::Draft {
            action:
                DraftAction::Reply {
                    selector,
                    all,
                    mailbox,
                    body,
                    signature,
                },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            // Read once: a miss fetches the message and asks again.
            let extra = with_params(signature.params(), body.read()?);
            let created = fetch_on_miss(
                &account_config,
                &selector,
                mailbox.as_deref(),
                StandIn::Allowed,
                async |selector: &str, mailbox: Option<&str>| {
                    routed_from_source(
                        &account_config.name,
                        "draft.reply",
                        selector,
                        mailbox,
                        all,
                        false,
                        extra.clone(),
                    )
                    .await
                },
            )
            .await?;
            hand_back(
                &format!(
                    "{} reply to {}\n{}",
                    "\u{2713}".green(),
                    created.source.map(|s| s.selector).unwrap_or_default(),
                    created.selector
                ),
                &created.selector,
            );
        }

        Some(Commands::Draft {
            action:
                DraftAction::Forward {
                    selector,
                    mailbox,
                    as_attachment,
                    body,
                    signature,
                },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            // Read once: a miss fetches the message and asks again.
            let extra = with_params(signature.params(), body.read()?);
            let created = fetch_on_miss(
                &account_config,
                &selector,
                mailbox.as_deref(),
                StandIn::Allowed,
                async |selector: &str, mailbox: Option<&str>| {
                    routed_from_source(
                        &account_config.name,
                        "draft.forward",
                        selector,
                        mailbox,
                        false,
                        as_attachment,
                        extra.clone(),
                    )
                    .await
                },
            )
            .await?;
            hand_back(
                &format!(
                    "{} forward of {}\n{}",
                    "\u{2713}".green(),
                    created.source.map(|s| s.selector).unwrap_or_default(),
                    created.selector
                ),
                &created.selector,
            );
        }

        Some(Commands::Mailbox {
            action: MailboxAction::List { json },
        }) => {
            // Which transport answers, the credentials it needs and the session
            // it opens are all the daemon's (P4-U10); what stays here is the
            // wording of the listing.
            routed_list_mailboxes(&account_config, json).await?;
        }

        Some(Commands::Sync {
            limit,
            full,
            mailbox,
            dry_run,
            all_accounts,
        }) => {
            // `--all-accounts` is a loop over the same body rather than a
            // second code path, like `draft send-approved --all-accounts`: each
            // account resolves its own transport and targets, so the
            // per-account sync is exactly what the single-account form does.
            let accounts: Vec<AccountConfig> = if all_accounts {
                global_config.accounts.clone()
            } else {
                vec![account_config.clone()]
            };
            // An empty config (or a `-A` that named nothing) resolves to
            // `AccountConfig::default()`, whose name is empty: without this the
            // run reports `✗ : <error>` for an account that does not exist
            // (#0071 review).
            if accounts.is_empty() || accounts.iter().all(|a| a.name.is_empty()) {
                return Err(anyhow!("No account to sync (check `mp config show`)"));
            }
            let limit = (!full).then_some(limit);
            routed_sync(&accounts, limit, mailbox.as_deref(), dry_run).await?;
        }

        Some(Commands::Watch { mailbox, timeout }) => {
            // The Graph refusal moved into the daemon with the rest of the
            // account knowledge; the timeout stayed here, because a client's
            // patience is the client's (P4-U10).
            routed_watch(&account_config, &mailbox, timeout).await?;
        }

        Some(Commands::Mail {
            action: MailAction::Archive { selectors, mailbox },
        }) => {
            act_on_selectors(
                &MessageAction::Archive,
                &selectors,
                mailbox.as_deref(),
                &account_config,
                &global_config,
            )
            .await?;
        }

        Some(Commands::Mail {
            action:
                MailAction::Move {
                    selectors,
                    destination,
                    mailbox,
                },
        }) => {
            act_on_selectors(
                &MessageAction::Move {
                    destination: &destination,
                },
                &selectors,
                mailbox.as_deref(),
                &account_config,
                &global_config,
            )
            .await?;
        }

        Some(Commands::Block {
            action:
                BlockAction::Add {
                    address,
                    keep_existing,
                    json,
                },
        }) => {
            routed_block(&address, keep_existing, json).await?;
        }

        Some(Commands::Block {
            action: BlockAction::Remove { address, json },
        }) => {
            routed_unblock(&address, json).await?;
        }

        Some(Commands::Block {
            action: BlockAction::List { json },
        }) => {
            routed_blocked(json).await?;
        }

        Some(Commands::Notes {
            action: NotesAction::Send { json },
        }) => {
            routed_notes_send(&global_config.agent, json).await?;
        }

        Some(Commands::Notes { action }) => {
            routed_notes(&account_config.name, action).await?;
        }

        Some(Commands::Draft {
            action:
                DraftAction::Delete {
                    selectors,
                    force,
                    sent,
                },
        }) => {
            if sent {
                // The upgrade path (#0073): a version that did not retire a
                // sent draft on send leaves a directory of `status: sent`
                // files with nothing left to do to them. Clear them in one
                // call, file and row alike.
                routed_sweep(&account_config.name).await?;
            } else {
                act_on_selectors(
                    &MessageAction::Discard { force },
                    &selectors,
                    None,
                    &account_config,
                    &global_config,
                )
                .await?;
            }
        }

        Some(Commands::Mail {
            action: MailAction::Delete { selectors, mailbox },
        }) => {
            act_on_selectors(
                &MessageAction::Delete,
                &selectors,
                mailbox.as_deref(),
                &account_config,
                &global_config,
            )
            .await?;
        }

        Some(Commands::Attachment {
            action: AttachmentAction::Open { selector, mailbox },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            let mut connection = daemon_connection().await;
            let message = routed_attachments(
                &mut connection,
                &account_config,
                &selector,
                mailbox.as_deref(),
            )
            .await?;
            if message.attachments.is_empty() {
                return Err(anyhow!("{} has no attachments", message.selector));
            }
            // Attachments are blobs; the system opener needs files, so the
            // daemon materialises each part into its own handle directory and
            // the client launches the opener - the one half of this only the
            // user's own session can do (ANO-15). The handles are deliberately
            // not released: the viewer just started is holding the file, and
            // the handle's own lifetime is what ends it. The body's inline
            // images open only when the message has no other attachment
            // (PERSO-165), so a signed PDF does not open its logos too.
            for part in mailypoppins::read_cmd::parts_to_open(&message.attachments) {
                let (_handle, path, _name) = routed_materialise(
                    &mut connection,
                    &account_config.name,
                    &message.selector,
                    part,
                )
                .await?;
                mailypoppins::parse::open_file_with_system(&path)?;
                println!("{} opened {}", "\u{2713}".green(), path.display());
            }
        }

        Some(Commands::Attachment {
            action:
                AttachmentAction::Save {
                    selector,
                    output,
                    mailbox,
                },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            // The destination is the user's, so this process resolves it twice
            // over: the absolute form is what the writes use, because the daemon
            // was started from somewhere else and its cwd means nothing
            // (ANO-15), and the spelling is what the user reads back.
            let spelled = output.unwrap_or_else(|| PathBuf::from("."));
            let dest = mailypoppins::daemon::client::absolutise(&spelled);

            let mut connection = daemon_connection().await;
            let message = routed_attachments(
                &mut connection,
                &account_config,
                &selector,
                mailbox.as_deref(),
            )
            .await?;
            if message.attachments.is_empty() {
                return Err(anyhow!("{} has no attachments", message.selector));
            }

            std::fs::create_dir_all(&dest)
                .with_context(|| format!("creating {}", dest.display()))?;
            // The daemon hands back the name the sender chose and never renames
            // a part; two parts sent under one name are two handles carrying
            // that one name, and the `_1` rule that makes them two files is
            // applied here, where the names become paths. Within this call
            // only: saving the same message twice writes the same two names
            // rather than growing a copy per run. The body's inline images
            // are saved too, after the real attachments, which is the order
            // the listing comes in (PERSO-165): a pasted screenshot or a
            // phone photo is sent as one.
            let mut written: Vec<String> = Vec::new();
            for entry in &message.attachments {
                let (handle, path, name) = routed_materialise(
                    &mut connection,
                    &account_config.name,
                    &message.selector,
                    entry.part,
                )
                .await?;
                let name = mailypoppins::daemon::client::unique_name(name, &written);
                let bytes =
                    std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
                let out = dest.join(&name);
                std::fs::write(&out, &bytes)
                    .with_context(|| format!("writing {}", out.display()))?;
                release_handle(&mut connection, &handle).await;
                written.push(name);
            }
            for name in &written {
                let path = spelled.join(name).display().to_string();
                hand_back(&format!("{} {path}", "\u{2713}".green()), &path);
            }
        }

        // The `.eml` export (PERSO-174): `mp attachment save`'s shape with one file, the
        // message itself. The daemon reads the stored raw message, or asks
        // the server for it when the row has none (every Graph row), and the
        // copy into the user's directory is this process's, for the reason
        // `mp attachment save` gives.
        Some(Commands::Mail {
            action:
                MailAction::Export {
                    selector,
                    output,
                    mailbox,
                },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            let spelled = output.unwrap_or_else(|| PathBuf::from("."));
            let dest = mailypoppins::daemon::client::absolutise(&spelled);

            let mut connection = daemon_connection().await;
            let message = routed_message_target(
                &mut connection,
                &account_config,
                &selector,
                mailbox.as_deref(),
            )
            .await?;
            let (handle, path, name) =
                routed_export(&mut connection, &account_config.name, &message.selector).await?;
            std::fs::create_dir_all(&dest)
                .with_context(|| format!("creating {}", dest.display()))?;
            let bytes =
                std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
            let out = dest.join(&name);
            std::fs::write(&out, &bytes).with_context(|| format!("writing {}", out.display()))?;
            release_handle(&mut connection, &handle).await;
            let shown = spelled.join(&name).display().to_string();
            hand_back(&format!("{} {shown}", "\u{2713}".green()), &shown);
        }

        // The read surface over the store (#0062): both offline, both reusing
        // the queries `store::read` already had. `mp mail show` is the single-message
        // half, addressed by the same selector grammar every other received
        // command takes, and resolved through `account_for_selector` first so a
        // cross-account selector opens the right store (the #0073 follow-up).
        Some(Commands::Mail {
            action:
                MailAction::Show {
                    selector,
                    mailbox,
                    json,
                },
        }) => {
            let account_config = account_for_selector(&selector, &account_config, &global_config)?;
            let message = routed_show(&account_config, &selector, mailbox.as_deref()).await?;
            if json {
                println!("{}", mailypoppins::read_cmd::to_json(&message)?);
            } else {
                print!("{}", mailypoppins::read_cmd::render_show(&message));
            }
        }

        Some(Commands::Mail {
            action:
                MailAction::List {
                    mailbox,
                    limit,
                    json,
                },
        }) => {
            routed_list_messages(&account_config, mailbox.as_deref(), limit, json).await?;
        }

        Some(Commands::Mail {
            action:
                MailAction::Search {
                    query,
                    mailbox,
                    from,
                    to,
                    cc,
                    subject,
                    body,
                    filename,
                    has_attachment,
                    after,
                    before,
                    limit,
                    sort,
                    full,
                    local,
                    json,
                },
        }) => {
            // One parser, one AST (#0086a): the positional grammar and the
            // flags build the identical query. A malformed query is an error
            // with a caret, never a silent search for less.
            let flags = mailypoppins::search::Flags {
                from,
                to,
                cc,
                subject,
                body,
                filename,
                has_attachment,
                after,
                before,
            };
            let query_ast =
                mailypoppins::search::from_cli(&query, &flags).map_err(|e| anyhow!("{e}"))?;

            if local {
                // Resolve mailbox scope: --mailbox flag > in: directive > all.
                let mailbox_name = mailbox.or_else(|| query_ast.in_mailbox.clone());
                // The daemon's `message.search` resolves the name against the
                // account's sidebar (#0141), so a folder only the server names
                // is found and an unknown one is refused in its words.
                let mailbox_key = mailbox_name;
                // One hit past the limit tells a cut answer from one that
                // had exactly `limit` hits (PERSO-175).
                let (mut hits, answered_order) = routed_search(
                    &account_config.name,
                    &query,
                    mailbox_key.as_deref(),
                    &flags,
                    limit.saturating_add(1),
                    sort,
                    full,
                )
                .await?;
                let truncated = hits.len() > limit;
                hits.truncate(limit);
                if json {
                    let results = mailypoppins::read_cmd::SearchResultsJson::local(
                        &account_config.name,
                        &query,
                        truncated,
                        hits.iter()
                            .map(|hit| {
                                mailypoppins::read_cmd::ListedMessage::from_wire(
                                    &account_config.name,
                                    &hit.mailbox,
                                    &hit.row,
                                    hit.body.clone(),
                                )
                            })
                            .collect(),
                    );
                    println!("{}", serde_json::to_string_pretty(&results)?);
                } else {
                    let rows: Vec<_> = hits
                        .into_iter()
                        .map(|hit| {
                            (
                                selected_row(&account_config.name, hit.row, &hit.mailbox),
                                hit.body,
                            )
                        })
                        .collect();
                    print!(
                        "{}",
                        mailypoppins::read_cmd::render_search(
                            &account_config.name,
                            &query,
                            answered_order,
                            &rows
                        )
                    );
                }
                // An early return leaves the check at the bottom of `main`
                // unrun, so it happens here instead. Every early return out of
                // a routed command owes this line.
                mailypoppins::daemon::client::enforce_routing(&command_label);
                return Ok(());
            }

            let params = server_search_params(
                &account_config.name,
                &query,
                mailbox.as_deref(),
                &flags,
                limit,
                sort,
            );
            routed_server_search(&account_config, &query, params, full, json).await?;
        }

        // The index, the ranking and the cache are all the daemon's from
        // P4-U14; the glyphs, the tab-delimited projection and the
        // all-accounts loop stay here.
        Some(Commands::Contacts { action }) => match action {
            ContactsAction::Search {
                query,
                parsable,
                json,
                limit,
            } => {
                let acct = cli.account.clone();
                let name = pick_account_named(&global_config, acct.as_deref())?
                    .name
                    .clone();
                routed_contacts_search(&name, query.as_deref(), parsable, json, limit).await?;
            }
            ContactsAction::Rebuild => {
                let acct = cli.account.clone();
                routed_contacts_rebuild(&accounts_for(&global_config, acct.as_deref())?).await?;
            }
            ContactsAction::Stats => {
                let acct = cli.account.clone();
                let name = pick_account_named(&global_config, acct.as_deref())?
                    .name
                    .clone();
                routed_contacts_stats(&name).await?;
            }
        },

        Some(Commands::Signature { action }) => {
            let acct = cli.account.clone();
            let account = pick_account_named(&global_config, acct.as_deref())?
                .name
                .clone();
            routed_signature(&account, action).await?;
        }

        Some(Commands::Calendar { action }) => match action {
            CalendarAction::Rebuild => {
                let acct = cli.account.clone();
                routed_calendar_rebuild(&accounts_for(&global_config, acct.as_deref())?).await?;
            }
            CalendarAction::List { json } => {
                let account = match cli.account.as_deref() {
                    Some(named) => Some(
                        pick_account_named(&global_config, Some(named))?
                            .name
                            .clone(),
                    ),
                    None => None,
                };
                routed_calendar_list(account.as_deref(), json).await?;
            }
            CalendarAction::View {
                layout,
                on,
                from,
                to,
                accounts,
                calendars,
                hidden,
                zone,
                json,
            } => {
                let accounts = accounts
                    .iter()
                    .map(|named| {
                        Ok(pick_account_named(&global_config, Some(named))?
                            .name
                            .clone())
                    })
                    .collect::<Result<Vec<_>>>()?;
                let request = ViewRequest {
                    layout: layout.into(),
                    on,
                    range: from.zip(to),
                    accounts,
                    calendars,
                    hidden,
                    zone,
                };
                routed_calendar_view(request, json).await?;
            }
            CalendarAction::Show { calendar } => {
                let account = pick_account_named(&global_config, cli.account.as_deref())?;
                routed_calendar_visibility(&account.name, &calendar, true).await?;
            }
            CalendarAction::Freebusy {
                addresses,
                on,
                from,
                to,
                interval,
                zone,
                json,
            } => {
                let account = pick_account_named(&global_config, cli.account.as_deref())?
                    .name
                    .clone();
                let request = FreeBusyRequest {
                    addresses,
                    on,
                    range: from.zip(to),
                    interval,
                    zone,
                };
                routed_calendar_freebusy(&account, request, json).await?;
            }
            CalendarAction::Reminders { json } => {
                let account = match cli.account.as_deref() {
                    Some(named) => Some(
                        pick_account_named(&global_config, Some(named))?
                            .name
                            .clone(),
                    ),
                    None => None,
                };
                routed_calendar_reminders(account.as_deref(), json).await?;
            }
            CalendarAction::Reminder { action } => {
                let account = pick_account_named(&global_config, cli.account.as_deref())?;
                routed_calendar_reminder(&account.name, action).await?;
            }
            CalendarAction::Hide { calendar } => {
                let account = pick_account_named(&global_config, cli.account.as_deref())?;
                routed_calendar_visibility(&account.name, &calendar, false).await?;
            }
        },

        // The invitation mail rather than its event: the mail's own account
        // answers, as for every other received selector, so a cross-account
        // selector names its account. The invitation, the reply it builds and
        // the submission are the daemon's, `ANO-4`'s refusal included; the
        // one line the command prints is this process's.
        Some(Commands::Event {
            action:
                EventAction::Respond {
                    event,
                    mailbox,
                    response,
                    answer,
                    propose,
                    json,
                },
        }) if respond_names_mail(&event, mailbox.as_deref()) => {
            let account_config = account_for_selector(&event, &account_config, &global_config)?;
            let invite = InvitationMail {
                selector: &event,
                mailbox: mailbox.as_deref(),
            };
            routed_rsvp(&account_config, invite, response, &answer, &propose, json).await?;
        }

        Some(Commands::Event { action }) => {
            let account_config = pick_account_named(&global_config, cli.account.as_deref())?;
            let account = account_config.name.clone();
            match action {
                // An account without a server calendar has no calendar to
                // create the event in, so its invitation goes out by mail
                // (`send.invite`, PERSO-437), as `mp event respond` answers an
                // invitation mail by mail; the daemon's `event.create`
                // refuses such an account on the same `calendar_backend`.
                EventAction::Create { event, json } => {
                    let by_mail = account_config.calendar_backend()
                        == mailypoppins::config::CalendarBackendKind::None;
                    if let Some(refusal) = event.misplaced(&account, by_mail, json) {
                        return Err(anyhow!(refusal));
                    }
                    if by_mail {
                        let mail = &event.by_mail;
                        run_send_invite(
                            account_config,
                            signature_params(mail.no_signature, mail.signature.as_deref()),
                            event.invite_request()?,
                            mail.uid.as_deref(),
                            mail.yes,
                        )
                        .await?;
                    } else {
                        routed_event_create(&account, &event, json).await?;
                    }
                }
                EventAction::Update {
                    event,
                    scope,
                    fields,
                    json,
                } => {
                    routed_event_update(&account, &event, scope, &fields, json).await?;
                }
                EventAction::Cancel {
                    event,
                    scope,
                    comment,
                    occurrence,
                    json,
                } => {
                    let cancel = mp_protocol::calendar::EventCancelParams {
                        account,
                        event,
                        scope: scope.map(|scope| scope.word().to_string()),
                        comment,
                        occurrence,
                    };
                    routed_event_cancel(cancel, json).await?;
                }
                EventAction::Delete { event, scope, json } => {
                    routed_event_delete(&account, &event, scope, json).await?;
                }
                EventAction::Show { event, json } => {
                    routed_event_show(&account, &event, json).await?;
                }
                EventAction::Respond {
                    event,
                    mailbox: _,
                    response,
                    answer,
                    propose,
                    json,
                } => {
                    routed_event_respond(&account, &event, response, &answer, &propose, json)
                        .await?;
                }
            }
        }

        Some(Commands::Hooks { action }) => {
            let acct = cli.account.clone();
            match action {
                HooksAction::List { json } => {
                    routed_hooks_list(&accounts_for(&global_config, acct.as_deref())?, json)
                        .await?;
                }
                HooksAction::Test {
                    hook,
                    selector,
                    mailbox,
                    json,
                } => {
                    let account = account_for_hook(&global_config, acct.as_deref(), &hook)?;
                    routed_hooks_test(&account, &hook, &selector, mailbox.as_deref(), json).await?;
                }
                HooksAction::Replay {
                    hook,
                    selector,
                    mailbox,
                } => {
                    let account = account_for_hook(&global_config, acct.as_deref(), &hook)?;
                    routed_hooks_replay(&account, &hook, &selector, mailbox.as_deref()).await?;
                }
            }
        }

        Some(Commands::Outbox { action }) => {
            cmd_outbox(&account_config, action).await?;
        }

        Some(Commands::Util {
            action:
                UtilAction::Gc {
                    dry_run,
                    force,
                    all_accounts,
                },
        }) => {
            let accounts: Vec<AccountConfig> = if all_accounts {
                global_config.accounts.clone()
            } else {
                vec![account_config.clone()]
            };
            if accounts.is_empty() || accounts.iter().all(|a| a.name.is_empty()) {
                return Err(anyhow!("No account to sweep (check `mp config show`)"));
            }
            for account in &accounts {
                if accounts.len() > 1 {
                    println!(
                        "\n{}",
                        format!("\u{2500}\u{2500} {} \u{2500}\u{2500}", account.name).bold()
                    );
                }
                routed_store_gc(&account.name, dry_run, force).await?;
            }
        }

        Some(Commands::Util {
            action: UtilAction::Cutover { dry_run },
        }) => {
            let acct = cli.account.clone();
            routed_cutover(&accounts_for(&global_config, acct.as_deref())?, dry_run).await?;
        }

        Some(Commands::Util {
            action: UtilAction::DumpKeys { json, .. },
        }) => {
            if json {
                print!("{}", mailypoppins::tui::dump_keys_json());
            } else {
                print!("{}", mailypoppins::tui::dump_keys());
            }
        }

        Some(Commands::Util {
            action: UtilAction::DumpMailbox { json: _, mailbox },
        }) => {
            // `--json` is `required = true`, so the format is already pinned.
            let accounts: Vec<mailypoppins::config::AccountConfig> = match cli.account {
                Some(ref name) => global_config
                    .accounts
                    .iter()
                    .filter(|a| a.name == *name)
                    .cloned()
                    .collect(),
                None => global_config.accounts.clone(),
            };
            if accounts.is_empty() {
                return Err(anyhow!("No account to dump (check `mp config show`)"));
            }
            let filter = mailbox.unwrap_or_default();
            let records = routed_dump(&accounts, &filter).await?;
            let stdout = io::stdout();
            let mut out = stdout.lock();
            out.write_all(mailypoppins::dump::to_ndjson(&records).as_bytes())?;
            out.flush()?;
        }

        Some(Commands::Config { action }) => {
            match action {
                // Both wizards ask the daemon where the configuration is and
                // whether there is one *before* they prompt, which is the pair
                // of facts their first line prints and what lets the declined
                // branch prove it routed (P4-U14).
                ConfigAction::Init { .. } => {
                    let (path, exists, _) = routed_config_state().await?;
                    let mut wizard = DaemonWizard {
                        connection: operation_session().await,
                    };
                    cmd_config_init(&mut wizard, &path, exists).await?;
                }
                ConfigAction::Show { .. } => routed_config_show().await?,
                ConfigAction::SetPassword { which, stdin } => {
                    let acct_name = cli
                        .account
                        .clone()
                        .or_else(|| global_config.accounts.first().map(|a| a.name.clone()))
                        .unwrap_or_else(|| "main".to_string());
                    routed_set_password(which.as_deref(), &acct_name, stdin).await?;
                }
                ConfigAction::AddAccount { .. } => {
                    let (path, exists, config) = routed_config_state().await?;
                    let names: Vec<String> =
                        config.accounts.iter().map(|a| a.name.clone()).collect();
                    let mut wizard = DaemonWizard {
                        connection: operation_session().await,
                    };
                    cmd_config_add_account(&mut wizard, &path, exists, &names).await?;
                }
                ConfigAction::Oauth2Login => {
                    let acct_name = cli.account.clone();
                    routed_oauth2_login(&global_config, acct_name.as_deref()).await?;
                }

                ConfigAction::ResetSecrets { .. } => routed_reset_secrets().await?,
                ConfigAction::Path { .. } => cmd_config_path(),
                ConfigAction::Open { .. } => cmd_config_open().await?,
            }
        }

        None => {
            if let Some(ref selector) = cli.selector {
                // Preview mode (dry run): a draft selector, never a path. The
                // daemon renders the record, including the body cut-offs, and
                // passes no signature: the body already carries it (#0099).
                let account_config =
                    account_for_selector(selector, &account_config, &global_config)?;
                let preview: mp_protocol::draft::DraftPreview = draft_call(
                    &account_config.name,
                    "draft.preview",
                    serde_json::json!({"account": account_config.name, "selector": selector}),
                )
                .await?;
                print!("{}", mailypoppins::draft_cmd::render_preview(&preview));
            } else {
                // No selector, no subcommand: the TUI, on the account `-A`
                // names when it names one.
                let account = match cli.account.as_deref() {
                    Some(name) => {
                        Some(pick_account_named(&global_config, Some(name))?.name.clone())
                    }
                    None => None,
                };
                mailypoppins::tui::run(
                    mailypoppins::daemon::client::tui_connector(),
                    account.as_deref(),
                )?;
            }
        }
        Some(Commands::Account { action, .. }) => match action {
            AccountAction::List { daemon } => {
                let entries = if daemon {
                    routed_account_list().await
                } else {
                    mailypoppins::daemon::methods::account::entries(&global_config.accounts)
                };
                print!("{}", render_accounts(&entries));
            }
        },

        // Dispatched and exited before the client preamble above, so control
        // never arrives here.
        Some(Commands::Daemon { .. }) => unreachable!("daemon commands exit before dispatch"),
        Some(Commands::Completions { .. }) => unreachable!("completions exit before dispatch"),
    }

    // The parity hook (P4-U2): with MAILYPOPPINS_DAEMON_REQUIRE set, a command
    // that answered from this process fails here instead of producing output a
    // parity test would credit to the daemon.
    mailypoppins::daemon::client::enforce_routing(&command_label);

    Ok(())
}

#[cfg(test)]
mod tests {
    use mp_core::agent_send::{Hc, HcOutput, Outcome};

    /// Each visible command of `mp` sits in exactly one help group, and no
    /// group names a command that does not exist: a new command cannot drop
    /// into "Other commands:" and a renamed one cannot linger in the table.
    #[test]
    fn every_command_sits_in_one_help_group() {
        let mut cmd = <super::Cli as clap::CommandFactory>::command();
        cmd.build();
        let mut visible: Vec<&str> = cmd
            .get_subcommands()
            .filter(|s| !s.is_hide_set())
            .map(|s| s.get_name())
            .collect();
        let mut grouped: Vec<&str> = super::COMMAND_GROUPS
            .iter()
            .flat_map(|(_, names)| names.iter().copied())
            .collect();
        visible.sort_unstable();
        grouped.sort_unstable();
        assert_eq!(grouped, visible);
    }

    /// An `hc` that answers each call with the next scripted output and
    /// records it; `None` answers as a missing program.
    struct ScriptedHc {
        answers: std::collections::VecDeque<Option<(i32, String)>>,
        calls: Vec<Vec<String>>,
    }

    impl ScriptedHc {
        fn new(answers: Vec<Option<(i32, &str)>>) -> Self {
            ScriptedHc {
                answers: answers
                    .into_iter()
                    .map(|answer| answer.map(|(code, out)| (code, out.to_string())))
                    .collect(),
                calls: Vec::new(),
            }
        }
    }

    impl Hc for ScriptedHc {
        fn run(&mut self, args: &[String]) -> std::io::Result<HcOutput> {
            self.calls.push(args.to_vec());
            match self.answers.pop_front().expect("an answer scripted") {
                Some((code, stdout)) => Ok(HcOutput {
                    code,
                    stdout,
                    stderr: String::new(),
                }),
                None => Err(std::io::Error::from(std::io::ErrorKind::NotFound)),
            }
        }
    }

    fn words(words: &[&str]) -> Vec<String> {
        words.iter().map(|w| w.to_string()).collect()
    }

    /// `hc ls --json` listing a live pi named `agent-test` with `status`.
    fn pi_listed(status: &str) -> String {
        format!(
            r#"{{"terminals":[{{"address":"t1","agent":"pi","name":"agent-test","state":"live","status":"{status}"}}]}}"#
        )
    }

    fn send(hc: &mut ScriptedHc) -> anyhow::Result<Outcome> {
        let command = mailypoppins::config::AgentConfig::default()
            .default_command()
            .expect("the built-in pi command");
        super::send_notes_batch(
            hc,
            "agent-test",
            &command,
            std::path::Path::new("/d/notes/batch-1.md"),
            "2026-12-10",
            std::path::Path::new("/w"),
        )
    }

    /// A free agent gets the line by `hc send` to the terminal named, and
    /// the CLI says it sent the notes; a working one gets it queued.
    #[test]
    fn mp_notes_send_sends_to_a_free_agent_and_queues_for_a_busy_one() {
        let mut hc = ScriptedHc::new(vec![Some((0, &pi_listed("done"))), Some((0, ""))]);
        assert_eq!(send(&mut hc).unwrap(), Outcome::Sent);
        assert_eq!(
            hc.calls[1],
            words(&[
                "send",
                "agent-test",
                "Work through the notes in /d/notes/batch-1.md."
            ])
        );
        assert_eq!(
            super::notes_sent_line(Outcome::Sent, 2),
            "Sent 2 notes to the agent"
        );

        let listed = pi_listed("working");
        let mut hc = ScriptedHc::new(vec![
            Some((0, &listed)),
            Some((0, &listed)),
            Some((0, "")),
            Some((0, "")),
        ]);
        assert_eq!(send(&mut hc).unwrap(), Outcome::Queued);
        assert_eq!(hc.calls[3], words(&["keys", "agent-test", "alt+enter"]));
        assert_eq!(
            super::notes_sent_line(Outcome::Queued, 3),
            "Queued 3 notes for the agent after its turn"
        );
        assert_eq!(
            super::notes_sent_line(Outcome::Steered, 1),
            "Sent 1 note into the agent's current turn"
        );
        assert_eq!(
            super::notes_sent_line(Outcome::Started, 4),
            "Started the agent on 4 notes"
        );
        assert_eq!(super::notes_sent_word(Outcome::Started), "started");
        assert_eq!(super::notes_sent_word(Outcome::Queued), "queued");
    }

    /// One note is "1 note" in every line `mp notes send` prints.
    #[test]
    fn mp_notes_send_says_1_note_for_one_note() {
        for (outcome, said) in [
            (Outcome::Sent, "Sent 1 note to the agent"),
            (
                Outcome::Queued,
                "Queued 1 note for the agent after its turn",
            ),
            (
                Outcome::Steered,
                "Sent 1 note into the agent's current turn",
            ),
            (Outcome::Started, "Started the agent on 1 note"),
            (Outcome::NotRoutable, "Did not send 1 note"),
        ] {
            assert_eq!(super::notes_sent_line(outcome, 1), said, "{outcome:?}");
        }
    }

    /// No agent: a new one starts detached under the terminal's name, since
    /// the CLI has no pane or space of its own.
    #[test]
    fn mp_notes_send_starts_an_agent_in_the_background() {
        let mut hc = ScriptedHc::new(vec![Some((0, r#"{"terminals":[]}"#)), Some((0, "{}"))]);
        assert_eq!(send(&mut hc).unwrap(), Outcome::Started);
        assert_eq!(
            hc.calls[1][..7],
            words(&[
                "run",
                "--bg",
                "--no-parent",
                "--name",
                "agent-test",
                "--cwd",
                "/w"
            ])[..]
        );
        assert!(
            !hc.calls[1].iter().any(|w| w == "--label"),
            "no Herdr tab: {:?}",
            hc.calls[1]
        );
    }

    /// No `hc` on PATH and an agent waiting for an answer are errors that say
    /// why and that the notes stay open; nothing is typed into a blocked one.
    #[test]
    fn mp_notes_send_refuses_without_hc_or_with_a_blocked_agent() {
        let mut hc = ScriptedHc::new(vec![None]);
        let err = send(&mut hc).unwrap_err().to_string();
        assert!(err.contains("no `hc` on PATH"), "{err}");
        assert!(err.ends_with("the notes stay open"), "{err}");

        let mut hc = ScriptedHc::new(vec![Some((0, &pi_listed("blocked"))), Some((9, ""))]);
        let err = send(&mut hc).unwrap_err().to_string();
        assert!(err.contains("is waiting for an answer"), "{err}");
        assert!(err.ends_with("the notes stay open"), "{err}");
        assert_eq!(hc.calls.len(), 2, "only `hc ls` and the guarded `hc send`");
    }

    /// Another harness is refused before any batch or hc call, naming it.
    #[test]
    fn mp_notes_send_takes_only_pi() {
        let config: mailypoppins::config::AgentConfig =
            toml::from_str("harness = \"claude\"").expect("an [agent] table");
        let err = super::notes_send_command(&config).unwrap_err().to_string();
        assert!(
            err.contains("only to pi") && err.contains("\"claude\""),
            "{err}"
        );
        let pi = super::notes_send_command(&mailypoppins::config::AgentConfig::default())
            .expect("pi routes");
        assert_eq!(pi[0], "pi");
        let unnamed: mailypoppins::config::AgentConfig =
            toml::from_str("harness = \"nope\"").expect("an [agent] table");
        let err = super::notes_send_command(&unnamed).unwrap_err().to_string();
        assert!(err.contains("names no \"nope\""), "{err}");
    }

    /// A change to an event that tells someone, cut off by the daemon going
    /// away, says how to check it before it is made again, for a server
    /// event and for an invitation mail's.
    #[test]
    fn an_event_write_cut_off_says_how_to_check_it() {
        assert_eq!(
            super::event_write_next("event.update", "evoqs", "ev-1"),
            "the change may already have reached the attendees: run `mp sync -A evoqs`, \
             then check the event with `mp event show ev-1 -A evoqs` before changing it again"
        );
        assert_eq!(
            super::event_write_next("event.cancel", "evoqs", "ev-1"),
            "the cancellation may already have reached the attendees: run `mp sync -A evoqs`, \
             then check the event with `mp event show ev-1 -A evoqs` before cancelling it again"
        );
        assert_eq!(
            super::event_write_next("event.respond", "perso", "imip:42"),
            "the answer may already have gone to the organizer: check `mp outbox list -A perso` \
             and `mp event show 'imip:42' -A perso` before answering again"
        );
    }

    /// `mp sync`'s run over its accounts against a scripted stand-in daemon
    /// (PERSO-321): the `^C` branches no live daemon reaches on demand.
    mod sync_run {
        use std::collections::VecDeque;
        use std::path::PathBuf;
        use std::sync::{Arc, Mutex};

        use serde_json::{json, Value};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::UnixListener;

        use super::super::{sync_accounts, Interrupts, SyncOutput, SyncRun, SyncRunEnd};
        use mailypoppins::config::AccountConfig;

        /// What a script answers one request with: its reply, `Ok` a result
        /// and `Err` an error object, and the notifications sent after it.
        type Answer = (Result<Value, Value>, Vec<Value>);

        /// A socket in a scratch directory of its own.
        fn socket(name: &str) -> PathBuf {
            let dir =
                std::env::temp_dir().join(format!("mp-sync-run-{}-{name}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("a scratch dir");
            let socket = dir.join("d.sock");
            let _ = std::fs::remove_file(&socket);
            socket
        }

        /// One `state.event` notification.
        fn event(kind: &str, payload: Value) -> Value {
            json!({"jsonrpc": "2.0", "method": "state.event",
                   "params": {"instance_id": "i", "revision": 2, "kind": kind, "payload": payload}})
        }

        /// A finished event of `id`.
        fn finished(id: &str, state: &str, rest: Value) -> Value {
            let mut payload = json!({"operation_id": id, "state": state});
            for (key, value) in rest.as_object().cloned().unwrap_or_default() {
                payload[key] = value;
            }
            event("operation.finished", payload)
        }

        /// A pass's outcome, as `sync.completed` carries it.
        fn outcome(account: &str, saved: u64) -> Value {
            json!({"account": account, "bodies_truncated": 0, "error": null,
                   "failed_mutations": 0, "flags_updated": 0, "non_converging": [],
                   "pruned": 0, "prunes_deferred": 0, "saved": saved, "severity": "ok",
                   "skipped": 0, "uid_rebound": 0, "uidvalidity_resets": 0})
        }

        /// A stand-in daemon answering each request with `script`, and the
        /// methods it was asked, in order. A `null` among the notifications
        /// closes the connection there, as a daemon that exits does.
        fn daemon(
            name: &str,
            script: impl FnMut(&str, &Value) -> Answer + Send + 'static,
        ) -> (PathBuf, Arc<Mutex<Vec<String>>>) {
            let path = socket(name);
            let listener = UnixListener::bind(&path).expect("bind");
            let asked = Arc::new(Mutex::new(Vec::new()));
            let seen = Arc::clone(&asked);
            let mut script = script;
            tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("accept");
                let (read, mut write) = stream.into_split();
                let mut lines = BufReader::new(read).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let request: Value = serde_json::from_str(&line).expect("a request");
                    let method = request["method"].as_str().unwrap_or_default().to_string();
                    seen.lock().unwrap().push(method.clone());
                    let (reply, then) = script(&method, &request["params"]);
                    let mut frame = json!({"jsonrpc": "2.0", "id": request["id"]});
                    match reply {
                        Ok(result) => frame["result"] = result,
                        Err(error) => frame["error"] = error,
                    }
                    for value in std::iter::once(frame).chain(then) {
                        if value.is_null() {
                            return;
                        }
                        let mut bytes = serde_json::to_vec(&value).expect("json");
                        bytes.push(b'\n');
                        write.write_all(&bytes).await.expect("write");
                    }
                }
            });
            (path, asked)
        }

        /// The `^C`s of a test: `taken` answers in turn (then `false`), and
        /// the first `fires` calls to `next` resolve at once, the others never.
        struct Script {
            taken: VecDeque<bool>,
            fires: usize,
        }

        impl Interrupts for Script {
            fn taken(&mut self) -> bool {
                self.taken.pop_front().unwrap_or(false)
            }

            async fn next(&mut self) {
                if self.fires == 0 {
                    std::future::pending::<()>().await;
                }
                self.fires -= 1;
            }
        }

        /// Every line said, `(stderr, line)`.
        #[derive(Default)]
        struct Record(Vec<(bool, String)>);

        impl SyncOutput for Record {
            fn out(&mut self, line: &str) {
                self.0.push((false, line.to_string()));
            }

            fn err(&mut self, line: &str) {
                self.0.push((true, line.to_string()));
            }
        }

        fn accounts(names: &[&str]) -> Vec<AccountConfig> {
            names
                .iter()
                .map(|name| AccountConfig {
                    name: name.to_string(),
                    ..Default::default()
                })
                .collect()
        }

        async fn run(
            path: &std::path::Path,
            names: &[&str],
            interrupts: &mut Script,
        ) -> (SyncRunEnd, Vec<(bool, String)>) {
            let mut connection = mp_client::Connection::connect(path).await.expect("connect");
            let mut record = Record::default();
            let run = SyncRun {
                limit: Some(50),
                mailbox: None,
                dry_run: true,
            };
            let end = sync_accounts(
                &mut connection,
                &accounts(names),
                &run,
                interrupts,
                &mut record,
            )
            .await;
            (end, record.0)
        }

        /// A `^C` whose cancel the daemon refuses because the pass had already
        /// ended prints the pass as it ended, then says nothing was
        /// cancelled, and stops the run.
        #[tokio::test]
        async fn a_cancel_that_came_too_late_prints_the_pass_then_says_nothing_was_cancelled() {
            let (path, asked) = daemon("too-late", |method, _| match method {
                "sync.quick" => (Ok(json!({"operation_id": "op-1"})), Vec::new()),
                "operation.cancel" => (
                    Err(
                        json!({"code": -32602, "message": "operation op-1 has already succeeded",
                               "data": {"operation_id": "op-1", "state": "succeeded"}}),
                    ),
                    vec![finished(
                        "op-1",
                        "succeeded",
                        json!({"result": {"blocked": false, "outcome": outcome("a", 3)}}),
                    )],
                ),
                other => panic!("unexpected {other}"),
            });
            let mut interrupts = Script {
                taken: VecDeque::new(),
                fires: 1,
            };
            let (end, said) = run(&path, &["a"], &mut interrupts).await;

            let pass: mp_protocol::events::SyncCompleted =
                serde_json::from_value(outcome("a", 3)).expect("an outcome");
            let mut expected: Vec<(bool, String)> =
                mp_client::format::sync_cli_lines_dry_run(&pass)
                    .into_iter()
                    .map(|line| (false, line))
                    .collect();
            expected.push((
                false,
                "\u{2139} The sync of a had already ended: nothing was cancelled".to_string(),
            ));
            assert_eq!(said, expected);
            assert_eq!(
                end,
                SyncRunEnd {
                    attempted: 0,
                    failed: Vec::new(),
                    interrupted: true
                }
            );
            assert_eq!(*asked.lock().unwrap(), ["sync.quick", "operation.cancel"]);
        }

        /// `^C` on the sync of an account whose one server is its calendar's
        /// says the client stopped waiting and the calendar sync finishes in
        /// the daemon, since a calendar sync has no point to stop at.
        #[tokio::test]
        async fn a_ctrl_c_on_a_calendar_only_sync_says_the_calendar_sync_finishes() {
            let (path, asked) = daemon("calendar-only", |method, _| match method {
                "sync.quick" => (Ok(json!({"operation_id": "op-1"})), Vec::new()),
                "operation.cancel" => (
                    Ok(json!({"operation_id": "op-1", "state": "cancelled"})),
                    Vec::new(),
                ),
                other => panic!("unexpected {other}"),
            });
            let mut connection = mp_client::Connection::connect(&path)
                .await
                .expect("connect");
            let mut record = Record::default();
            let run = SyncRun {
                limit: Some(50),
                mailbox: None,
                dry_run: false,
            };
            let calendar = AccountConfig {
                name: "cal".to_string(),
                calendar_backend: Some(mailypoppins::config::CalendarBackendKind::Ews),
                ..Default::default()
            };
            assert!(calendar.syncs_only_a_calendar());
            let mut interrupts = Script {
                taken: VecDeque::new(),
                fires: 1,
            };
            let end = sync_accounts(
                &mut connection,
                std::slice::from_ref(&calendar),
                &run,
                &mut interrupts,
                &mut record,
            )
            .await;
            assert_eq!(
                record.0,
                [(
                    false,
                    "\u{26a0} Stopped waiting for the calendar sync of cal: a calendar sync is not \
                     cut short, so it finishes in the daemon"
                        .to_string()
                )]
            );
            assert!(end.interrupted);
            assert_eq!(*asked.lock().unwrap(), ["sync.quick", "operation.cancel"]);
        }

        /// A `^C` between two accounts stops the run before the second starts.
        #[tokio::test]
        async fn a_ctrl_c_between_two_accounts_stops_the_run_before_the_next() {
            let (path, asked) = daemon("between", |method, _| match method {
                "sync.quick" => (
                    Ok(json!({"operation_id": "op-1"})),
                    vec![finished(
                        "op-1",
                        "succeeded",
                        json!({"result": {"blocked": false, "outcome": outcome("a", 0)}}),
                    )],
                ),
                other => panic!("unexpected {other}"),
            });
            let mut interrupts = Script {
                taken: VecDeque::from([false, true]),
                fires: 0,
            };
            let (end, said) = run(&path, &["a", "b"], &mut interrupts).await;

            assert_eq!(
                end,
                SyncRunEnd {
                    attempted: 1,
                    failed: Vec::new(),
                    interrupted: true
                }
            );
            assert_eq!(
                *asked.lock().unwrap(),
                ["sync.quick"],
                "b was never started"
            );
            assert!(
                said.iter().any(|(_, line)| line.contains("── a ──")),
                "{said:?}"
            );
            assert!(
                !said.iter().any(|(_, line)| line.contains("── b ──")),
                "{said:?}"
            );
        }

        /// A pass cancelled from elsewhere, or with the tick a joined pass's
        /// cancel stopped, says it was cancelled and keeps what stays; it is
        /// no failure, and the run goes on to the next account.
        #[tokio::test]
        async fn a_pass_cancelled_elsewhere_says_so_and_the_run_goes_on() {
            let mut next = 0;
            let (path, _) = daemon("elsewhere", move |method, params| match method {
                "sync.quick" => {
                    next += 1;
                    let id = format!("op-{next}");
                    (
                        Ok(json!({"operation_id": id})),
                        vec![finished(
                            &id,
                            "cancelled",
                            json!({"error": {"code": -32008, "message": format!("operation {id} was cancelled")}}),
                        )],
                    )
                }
                "operation.status" => (
                    Ok(json!({"operation_id": params["operation_id"], "state": "cancelled"})),
                    Vec::new(),
                ),
                other => panic!("unexpected {other}"),
            });
            let mut interrupts = Script {
                taken: VecDeque::new(),
                fires: 0,
            };
            let (end, said) = run(&path, &["a", "b"], &mut interrupts).await;

            assert_eq!(
                end,
                SyncRunEnd {
                    attempted: 2,
                    failed: Vec::new(),
                    interrupted: false
                }
            );
            let cancelled: Vec<&str> = said
                .iter()
                .filter(|(_, line)| line.starts_with('\u{26a0}'))
                .map(|(_, line)| line.as_str())
                .collect();
            assert_eq!(
                cancelled,
                [
                    "\u{26a0} Sync of a cancelled: what it already ingested stays, and the next sync goes on from there",
                    "\u{26a0} Sync of b cancelled: what it already ingested stays, and the next sync goes on from there",
                ]
            );
        }

        /// The line a pass cut short by the daemon stopping ends with.
        const CUT_BY_SHUTDOWN: &str = "\u{26a0} Sync of a cut short by the daemon stopping: what it \
                                       already ingested stays, and the next sync goes on from there";

        /// A pass the daemon cancelled because it was stopping says so on
        /// stderr and counts as failed, so the run exits non-zero, and the
        /// run stops there: the daemon is gone for every account after it.
        /// The daemon refuses everything once it stops, so the client asks
        /// it nothing more.
        #[tokio::test]
        async fn a_pass_the_daemon_cancelled_as_it_stopped_says_so_and_fails() {
            let (path, asked) = daemon("shutdown-cancel", |method, _| match method {
                "sync.quick" => (
                    Ok(json!({"operation_id": "op-1"})),
                    vec![
                        event(
                            "daemon.shutting_down",
                            json!({"grace_secs": 0, "pending": []}),
                        ),
                        finished(
                            "op-1",
                            "cancelled",
                            json!({"error": {"code": -32008, "message": "operation op-1 was cancelled"}}),
                        ),
                    ],
                ),
                _ => (
                    Err(json!({"code": -32009, "message": "the daemon is shutting down"})),
                    Vec::new(),
                ),
            });
            let mut interrupts = Script {
                taken: VecDeque::new(),
                fires: 0,
            };
            let (end, said) = run(&path, &["a", "b"], &mut interrupts).await;

            assert_eq!(
                end,
                SyncRunEnd {
                    attempted: 1,
                    failed: vec!["a".to_string()],
                    interrupted: false
                }
            );
            assert_eq!(said.last(), Some(&(true, CUT_BY_SHUTDOWN.to_string())));
            assert_eq!(
                *asked.lock().unwrap(),
                ["sync.quick"],
                "b was never started"
            );
        }

        /// A daemon that announced its stop and closed the connection before
        /// the pass's end reached the client is the same cut, never the
        /// silent success or the "start one" advice of a daemon that is not
        /// there.
        #[tokio::test]
        async fn a_pass_whose_daemon_stopped_and_hung_up_says_it_was_cut_short() {
            let (path, _) = daemon("shutdown-hangup", |method, _| match method {
                "sync.quick" => (
                    Ok(json!({"operation_id": "op-1"})),
                    vec![
                        event(
                            "daemon.shutting_down",
                            json!({"grace_secs": 0, "pending": []}),
                        ),
                        Value::Null,
                    ],
                ),
                other => panic!("unexpected {other}"),
            });
            let mut interrupts = Script {
                taken: VecDeque::new(),
                fires: 0,
            };
            let (end, said) = run(&path, &["a"], &mut interrupts).await;

            assert_eq!(end.failed, ["a"]);
            assert_eq!(said.last(), Some(&(true, CUT_BY_SHUTDOWN.to_string())));
        }

        /// `mp sync --full` is `sync.full`, and a full pass the daemon's stop
        /// cut short ends as a quick one does: the line on stderr, a failed
        /// account.
        #[tokio::test]
        async fn a_full_sync_the_daemons_stop_cut_short_says_so_and_fails() {
            let (path, asked) = daemon("shutdown-full", |method, _| match method {
                "sync.full" => (
                    Ok(json!({"operation_id": "op-1"})),
                    vec![
                        event(
                            "daemon.shutting_down",
                            json!({"grace_secs": 0, "pending": []}),
                        ),
                        finished(
                            "op-1",
                            "cancelled",
                            json!({"error": {"code": -32008, "message": "operation op-1 was cancelled"}}),
                        ),
                    ],
                ),
                other => panic!("unexpected {other}"),
            });
            let mut connection = mp_client::Connection::connect(&path)
                .await
                .expect("connect");
            let mut record = Record::default();
            let run = SyncRun {
                limit: None,
                mailbox: None,
                dry_run: false,
            };
            let mut interrupts = Script {
                taken: VecDeque::new(),
                fires: 0,
            };
            let end = sync_accounts(
                &mut connection,
                &accounts(&["a"]),
                &run,
                &mut interrupts,
                &mut record,
            )
            .await;
            assert_eq!(end.failed, ["a"]);
            assert_eq!(record.0.last(), Some(&(true, CUT_BY_SHUTDOWN.to_string())));
            assert_eq!(*asked.lock().unwrap(), ["sync.full"]);
        }
    }

    mod batch_lines {
        use super::super::{BatchLines, BatchPiece};
        use mp_protocol::draft::DraftEntry;
        use mp_protocol::send::{ApprovedOutcome, SendOutcome, SentCopy};
        use serde_json::json;

        fn entry(selector: &str, to: &str) -> DraftEntry {
            DraftEntry {
                id: selector.to_string(),
                selector: selector.to_string(),
                path: format!("/d/{selector}.md"),
                status: "approved".to_string(),
                to: Some(to.to_string()),
                cc: None,
                bcc: None,
                subject: None,
                date: None,
                valid: true,
                ready: true,
                server: None,
                note: None,
            }
        }

        fn failed(selector: &str, reason: &str) -> SendOutcome {
            SendOutcome {
                account: "work".to_string(),
                selector: Some(selector.to_string()),
                message_id: String::new(),
                status_line: reason.to_string(),
                recipients: Vec::new(),
                sent_copy: SentCopy::NotRequested,
                settle_error: None,
                retry_until: None,
            }
        }

        fn outcome() -> ApprovedOutcome {
            ApprovedOutcome {
                account: "work".to_string(),
                results: vec![failed("a", "no a"), failed("b", "no b")],
                sent: 0,
                failed: 2,
            }
        }

        fn started(done: u64, selector: &str) -> serde_json::Value {
            json!({"phase": "draft", "done": done, "total": 2, "message": selector})
        }

        /// The `draft_done` report of draft `done - 1`, carrying the outcome a
        /// failed send of `selector` with `reason` has.
        fn settled(done: u64, selector: &str, reason: &str) -> serde_json::Value {
            json!({
                "phase": "draft_done", "done": done, "total": 2, "message": null,
                "outcome": serde_json::to_value(failed(selector, reason)).unwrap(),
            })
        }

        /// On a terminal a draft's half line opens as it starts and its line,
        /// a failure included, closes it as it settles; nothing is left for
        /// the settle, so no line is printed twice.
        #[test]
        fn a_terminal_opens_each_line_and_closes_it_as_the_draft_settles() {
            let (a, b) = (
                entry("a", "ivana@example.com"),
                entry("b", "robin@example.com"),
            );
            let approved = [&a, &b];
            let mut batch = BatchLines::new(&approved, true, Vec::new());
            assert_eq!(
                batch.progress(&started(0, "a")),
                [BatchPiece::Opened("ivana@example.com".into())]
            );
            assert_eq!(
                batch.progress(&settled(1, "a", "no a")),
                [BatchPiece::Closed("\u{2717} no a".into())]
            );
            assert_eq!(
                batch.progress(&started(1, "b")),
                [BatchPiece::Opened("robin@example.com".into())]
            );
            assert_eq!(
                batch.progress(&settled(2, "b", "no b")),
                [BatchPiece::Closed("\u{2717} no b".into())]
            );
            assert_eq!(batch.settle(&outcome()), []);
        }

        /// Off a terminal each line is written whole when its draft settles.
        #[test]
        fn a_pipe_gets_each_line_whole_as_the_draft_settles() {
            let (a, b) = (
                entry("a", "ivana@example.com"),
                entry("b", "robin@example.com"),
            );
            let approved = [&a, &b];
            let mut batch = BatchLines::new(&approved, false, Vec::new());
            assert_eq!(batch.progress(&started(0, "a")), []);
            assert_eq!(
                batch.progress(&settled(1, "a", "no a")),
                [BatchPiece::Whole(
                    "ivana@example.com".into(),
                    "\u{2717} no a".into()
                )]
            );
            assert_eq!(batch.progress(&started(1, "b")), []);
            assert_eq!(
                batch.progress(&settled(2, "b", "no b")),
                [BatchPiece::Whole(
                    "robin@example.com".into(),
                    "\u{2717} no b".into()
                )]
            );
            assert_eq!(batch.settle(&outcome()), []);
        }

        /// A `draft_done` carrying the draft's outcome prints the line the
        /// settle would have printed for the same result, through the same
        /// formatter, and the settle then prints nothing for it.
        #[test]
        fn a_reported_outcome_renders_the_line_the_settle_would() {
            let (a, b) = (
                entry("a", "ivana@example.com"),
                entry("b", "robin@example.com"),
            );
            let approved = [&a, &b];
            let result = failed("a", "no a");
            let settle_line = mp_client::format::send_approved_line(&result);

            let mut batch = BatchLines::new(&approved, false, Vec::new());
            assert_eq!(batch.progress(&started(0, "a")), []);
            let report = json!({
                "phase": "draft_done", "done": 1, "total": 2, "message": null,
                "outcome": serde_json::to_value(&result).unwrap(),
            });
            assert_eq!(
                batch.progress(&report),
                [BatchPiece::Whole("ivana@example.com".into(), settle_line)]
            );
            let rest = batch.settle(&outcome());
            assert_eq!(
                rest,
                [BatchPiece::Whole(
                    "robin@example.com".into(),
                    "\u{2717} no b".into()
                )],
                "only the draft no report settled is left for the settle"
            );
        }

        /// A half line left open when the batch ends without settling (a
        /// failed or cancelled operation, an error return, a panic) is closed
        /// by the printer's drop, so what is printed next starts a line of its
        /// own; one the settle closed is not closed twice.
        #[test]
        fn a_half_line_left_open_is_closed_when_the_printer_goes() {
            let (a, b) = (
                entry("a", "ivana@example.com"),
                entry("b", "robin@example.com"),
            );
            let approved = [&a, &b];
            let mut out = Vec::new();
            {
                let mut batch = BatchLines::new(&approved, true, &mut out);
                let pieces = batch.progress(&started(0, "a"));
                batch.emit(&pieces);
            }
            assert_eq!(
                String::from_utf8(out).unwrap(),
                "Sending to ivana@example.com... \n"
            );

            let mut out = Vec::new();
            {
                let mut batch = BatchLines::new(&approved, true, &mut out);
                let pieces = batch.progress(&started(0, "a"));
                batch.emit(&pieces);
                let pieces = batch.settle(&outcome());
                batch.emit(&pieces);
            }
            let text = String::from_utf8(out).unwrap();
            assert!(
                text.ends_with(&format!("{}\n", super::super::paint("\u{2717} no b"))),
                "the settle closed the line and the drop added nothing: {text:?}"
            );
            assert_eq!(text.matches('\n').count(), 2, "{text:?}");
        }

        /// A daemon that predates `draft_done` gets the lines at the settle,
        /// the first one closing the half line the terminal opened and no
        /// second one opened behind it.
        #[test]
        fn an_older_daemon_gets_every_line_at_the_settle() {
            let (a, b) = (
                entry("a", "ivana@example.com"),
                entry("b", "robin@example.com"),
            );
            let approved = [&a, &b];
            let mut batch = BatchLines::new(&approved, true, Vec::new());
            assert_eq!(
                batch.progress(&started(0, "a")),
                [BatchPiece::Opened("ivana@example.com".into())]
            );
            assert_eq!(batch.progress(&started(1, "b")), []);
            assert_eq!(
                batch.settle(&outcome()),
                [
                    BatchPiece::Closed("\u{2717} no a".into()),
                    BatchPiece::Whole("robin@example.com".into(), "\u{2717} no b".into()),
                ]
            );
        }
    }

    use super::{handed_back, is_drafts_selector, search_params, server_search_params};

    /// A server search over every mailbox names none, so the daemon runs its
    /// account-wide search, as the TUI and the desktop ask for it; `--mailbox`
    /// names its one mailbox.
    #[test]
    fn a_server_search_over_every_mailbox_names_none() {
        let every = server_search_params(
            "tum",
            "invoice",
            None,
            &Default::default(),
            50,
            Default::default(),
        );
        assert_eq!(
            every,
            serde_json::json!({"account": "tum", "query": "invoice", "limit": 50})
        );
        let one = server_search_params(
            "tum",
            "invoice",
            Some("Sent"),
            &Default::default(),
            50,
            Default::default(),
        );
        assert_eq!(one["mailboxes"], serde_json::json!(["Sent"]));
    }

    /// A search with no filter sends only the three keys every daemon
    /// accepts, so one that predates the field filters does not refuse it;
    /// a filter the user gave travels under its wire name (PERSO-175).
    #[test]
    fn a_search_sends_only_the_filters_the_user_gave() {
        let plain = search_params(
            "tum",
            "invoice",
            &Default::default(),
            20,
            Default::default(),
        );
        assert_eq!(
            plain,
            serde_json::json!({"account": "tum", "query": "invoice", "limit": 20})
        );
        // Newest is the daemon's default and is not spelled out; another
        // order travels by its wire name (PERSO-273).
        let oldest = search_params(
            "tum",
            "invoice",
            &Default::default(),
            20,
            mp_protocol::listing::SearchOrder::Oldest,
        );
        assert_eq!(oldest["order"], "oldest");

        let flags = mailypoppins::search::Flags {
            has_attachment: true,
            from: Some("borrmann".into()),
            ..Default::default()
        };
        let filtered = search_params("tum", "", &flags, 20, Default::default());
        assert_eq!(filtered["has_attachment"], true);
        assert_eq!(filtered["from"], "borrmann");
    }

    /// A terminal keeps the decorated lines and a pipe gets the bare value
    /// alone, however many lines the decoration spans (#0144).
    #[test]
    fn a_pipe_gets_the_bare_value_and_a_terminal_the_decorated_lines() {
        let decorated = "\u{2713} reply to mp://tum/inbox/a\nmp://tum/drafts/b";
        assert_eq!(handed_back(true, decorated, "mp://tum/drafts/b"), decorated);
        assert_eq!(
            handed_back(false, decorated, "mp://tum/drafts/b"),
            "mp://tum/drafts/b"
        );
    }

    /// `mp draft delete` and `mp mail delete` each refuse the other kind of
    /// selector by its shape (#0073): the reserved `drafts` mailbox segment,
    /// or `--mailbox drafts` beside an elided selector, names a draft;
    /// anything else is received.
    #[test]
    fn a_drafts_selector_is_recognised_by_its_mailbox_segment() {
        assert!(is_drafts_selector("mp://tum/drafts/abc123", None).unwrap());
        assert!(is_drafts_selector("drafts/abc123", None).unwrap());
        // The flag names the mailbox beside an elided key.
        assert!(is_drafts_selector("abc123", Some("drafts")).unwrap());
    }

    #[test]
    fn a_received_selector_is_not_a_draft() {
        assert!(!is_drafts_selector("mp://tum/INBOX/msg@example.com", None).unwrap());
        assert!(!is_drafts_selector("mp://tum/Archive/msg@example.com", None).unwrap());
        // A bare key with no drafts flag is a received key by default scope.
        assert!(!is_drafts_selector("msg@example.com", None).unwrap());
    }

    /// `--all-accounts` and `-A` answer the same question, so naming both is
    /// refused rather than silently widening a send or a sweep to every account.
    #[test]
    fn all_accounts_conflicts_with_an_account_selector() {
        use clap::Parser;
        for args in [
            &[
                "mp",
                "draft",
                "send-approved",
                "--all-accounts",
                "-A",
                "work",
                "-y",
            ][..],
            &["mp", "util", "gc", "--all-accounts", "-A", "work"][..],
            &["mp", "sync", "--all-accounts", "--account", "work"][..],
            &["mp", "-A", "work", "sync", "--all-accounts"][..],
            &[
                "mp",
                "-A",
                "work",
                "draft",
                "send-approved",
                "--all-accounts",
                "-y",
            ][..],
            &["mp", "--account", "work", "util", "gc", "--all-accounts"][..],
        ] {
            let err = super::Cli::try_parse_from(args)
                .and_then(|cli| super::refuse_all_accounts_with_selector(&cli))
                .err();
            assert_eq!(
                err.map(|e| e.kind()),
                Some(clap::error::ErrorKind::ArgumentConflict),
                "{args:?} must be refused"
            );
        }
        assert!(super::Cli::try_parse_from([
            "mp",
            "draft",
            "send-approved",
            "--all-accounts",
            "-y"
        ])
        .is_ok());
    }

    /// `-A` on a command that acts on no account is refused, written before or
    /// after the subcommand, and is not in that command's help; on a command
    /// that takes an account it still parses either way (2026-10-22).
    #[test]
    fn the_account_selector_is_refused_where_it_names_no_account() {
        use clap::{CommandFactory, Parser};
        for (args, label) in [
            (&["mp", "daemon", "status", "-A", "x"][..], "daemon status"),
            (&["mp", "-A", "x", "daemon", "stop"][..], "daemon stop"),
            (&["mp", "daemon", "-A", "x", "status"][..], "daemon status"),
            (&["mp", "completions", "zsh", "-A", "x"][..], "completions"),
            (
                &["mp", "--account", "x", "util", "dump-keys"][..],
                "util dump-keys",
            ),
            (&["mp", "account", "list", "-A", "x"][..], "account list"),
            (&["mp", "config", "path", "-A", "x"][..], "config path"),
            (&["mp", "-A", "x", "config", "show"][..], "config show"),
            (&["mp", "config", "init", "-A", "x"][..], "config init"),
            (
                &["mp", "config", "add-account", "-A", "x"][..],
                "config add-account",
            ),
            (
                &["mp", "config", "reset-secrets", "-A", "x"][..],
                "config reset-secrets",
            ),
            (&["mp", "config", "open", "-A", "x"][..], "config open"),
        ] {
            let cli = super::Cli::try_parse_from(args)
                .unwrap_or_else(|e| panic!("{args:?} must parse before the refusal: {e}"));
            let err = super::refuse_account_where_meaningless(&cli, label).err();
            assert_eq!(
                err.map(|e| e.kind()),
                Some(clap::error::ErrorKind::ArgumentConflict),
                "{args:?} must be refused"
            );
        }
        for args in [
            &["mp", "daemon", "status"][..],
            &["mp", "-A", "x", "config", "set-password", "smtp"][..],
            &["mp", "contacts", "stats", "-A", "x"][..],
        ] {
            let cli = super::Cli::try_parse_from(args).expect("parses");
            assert!(
                super::refuse_account_where_meaningless(&cli, "x").is_ok(),
                "{args:?} is accepted"
            );
        }
        let mut command = super::Cli::command();
        let status = command
            .find_subcommand_mut("daemon")
            .and_then(|daemon| daemon.find_subcommand_mut("status"))
            .expect("mp daemon status")
            .render_help()
            .to_string();
        assert!(!status.contains("--account"), "{status}");
    }

    /// `-s` and `--no-signature` belong to the commands that write a
    /// signature: `draft new`, `draft reply`, `draft forward`, and
    /// `event create` for an invitation by mail.
    #[test]
    fn the_signature_flags_are_only_on_the_draft_writers() {
        use clap::Parser;
        for args in [
            &["mp", "draft", "new", "memo", "-s", "work"][..],
            &["mp", "draft", "reply", "msg@example.com", "--no-signature"][..],
            &[
                "mp",
                "draft",
                "forward",
                "msg@example.com",
                "--signature",
                "work",
            ][..],
            &[
                "mp",
                "event",
                "create",
                "--summary",
                "s",
                "--start",
                "2026-11-18",
                "-s",
                "work",
            ][..],
        ] {
            assert!(super::Cli::try_parse_from(args).is_ok(), "{args:?} parses");
        }
        for args in [
            &["mp", "-s", "work", "draft", "new", "memo"][..],
            &["mp", "draft", "list", "--no-signature"][..],
            &["mp", "sync", "-s", "work"][..],
            &["mp", "draft", "send", "memo", "-s", "work"][..],
            &["mp", "draft", "send", "--invite", "-s", "work"][..],
        ] {
            assert!(
                super::Cli::try_parse_from(args).is_err(),
                "{args:?} is refused"
            );
        }
    }

    /// `mp send --invite` and `mp draft send --invite` name `mp event create`,
    /// which sends an invitation by mail now (PERSO-437); a plain send still
    /// names `mp draft send`, and an `--invite` after `--` is no flag.
    #[test]
    fn an_invitation_send_names_event_create() {
        let message = |args: &[&str]| {
            super::renamed_command(args).map(|error| {
                assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
                assert_eq!(error.exit_code(), 2, "{args:?} is a usage error");
                error.to_string()
            })
        };
        for (args, old) in [
            (
                &["mp", "send", "--invite", "--to", "a@example.com"][..],
                "send",
            ),
            (&["mp", "-A", "work", "send", "--invite"][..], "send"),
            (&["mp", "draft", "send", "--invite"][..], "draft send"),
            (
                &["mp", "--account=work", "draft", "send", "-y", "--invite"][..],
                "draft send",
            ),
            // Options between the noun and its verb are skipped, values
            // and all.
            (
                &["mp", "draft", "-A", "work", "send", "--invite"][..],
                "draft send",
            ),
            (
                &["mp", "draft", "--profile", "dev", "-y", "send", "--invite"][..],
                "draft send",
            ),
        ] {
            let text = message(args).unwrap_or_else(|| panic!("{args:?} must be refused"));
            assert!(
                text.contains(&format!(
                    "`mp {old} --invite` was replaced in 0.14: use `mp event create`"
                )),
                "{text}"
            );
            assert!(text.contains("--summary for --subject"), "{text}");
        }
        let plain = message(&["mp", "send", "memo"]).unwrap();
        assert!(plain.contains("use `mp draft send`."), "{plain}");
        assert!(message(&["mp", "send", "--", "--invite"])
            .unwrap()
            .contains("use `mp draft send`."));
        for args in [
            &["mp", "draft", "send", "memo"][..],
            &["mp", "draft", "send", "--", "--invite"][..],
            &["mp", "draft", "new", "--invite"][..],
            &["mp", "draft", "-A", "send", "new", "--invite"][..],
        ] {
            assert!(super::renamed_command(args).is_none(), "{args:?} runs");
        }
    }

    /// Where the event goes decides which flags fit: an account without a
    /// server calendar refuses the server's flags, one with a server calendar
    /// the invitation-by-mail flags, each naming every flag at fault
    /// (PERSO-437).
    #[test]
    fn event_create_refuses_the_flags_of_the_other_kind() {
        use clap::Parser;
        let flags = |extra: &[&str]| {
            let mut args = vec![
                "mp",
                "event",
                "create",
                "--summary",
                "s",
                "--start",
                "2026-11-18T10:00",
                "--duration",
                "1h",
            ];
            args.extend(extra);
            match super::Cli::try_parse_from(args).expect("parses").command {
                Some(super::Commands::Event {
                    action: super::EventAction::Create { event, json },
                }) => (event, json),
                _ => panic!("event create"),
            }
        };
        let (plain, json) = flags(&["--to", "a@example.com", "--zone", "Europe/Berlin"]);
        assert!(plain.misplaced("acct", true, json).is_none());
        assert!(plain.misplaced("acct", false, json).is_none());

        let (server, json) = flags(&[
            "--room",
            "r@example.com",
            "--teams",
            "--repeat",
            "weekly",
            "--optional",
            "o@example.com",
            "--json",
        ]);
        assert!(server.misplaced("acct", false, json).is_none());
        assert_eq!(
            server.misplaced("acct", true, json).unwrap(),
            "acct has no server calendar, so mp event create mails the invitation (iMIP), \
             which takes no --optional, --room, --teams, --repeat, --json: they are for an \
             event in a server calendar; --cc puts an attendee on the invitation's Cc line"
        );
        let (one, json) = flags(&["--calendar", "cal-1"]);
        assert_eq!(
            one.misplaced("acct", true, json).unwrap(),
            "acct has no server calendar, so mp event create mails the invitation (iMIP), \
             which takes no --calendar: it is for an event in a server calendar"
        );

        let (mail, json) = flags(&[
            "--cc",
            "c@example.com",
            "--uid",
            "u@example.com",
            "--sequence",
            "1",
            "-s",
            "work",
            "-y",
        ]);
        assert!(mail.misplaced("acct", true, json).is_none());
        assert_eq!(
            mail.misplaced("acct", false, json).unwrap(),
            "acct creates the event in its server calendar, whose server sends the \
             invitations, so it takes no --cc, --uid, --sequence, --signature, --yes: they are \
             for an invitation mailed from an account without a server calendar; --optional \
             invites an optional attendee"
        );
        let (quiet, json) = flags(&["--no-signature"]);
        assert_eq!(
            quiet.misplaced("acct", false, json).unwrap(),
            "acct creates the event in its server calendar, whose server sends the \
             invitations, so it takes no --no-signature: it is for an invitation mailed from \
             an account without a server calendar"
        );
    }

    /// The invitation by mail takes what `send.invite` took from the retired
    /// `--invite`: the summary as the subject, the description as the body, a
    /// repeated `--to` or `--cc` as one address line each.
    #[test]
    fn event_create_by_mail_maps_onto_the_invitation() {
        use clap::Parser;
        let cli = super::Cli::try_parse_from([
            "mp",
            "event",
            "create",
            "--summary",
            "Planning",
            "--start",
            "2026-07-20T14:00",
            "--end",
            "2026-07-20T15:00",
            "--location",
            "Room 1",
            "--body",
            "Agenda",
            "--to",
            "a@example.com",
            "--to",
            "B <b@example.com>",
            "--cc",
            "c@example.com",
            "--zone",
            "Europe/Berlin",
            "--all-day",
            "--uid",
            "u@example.com",
            "--sequence",
            "3",
        ])
        .expect("parses");
        let Some(super::Commands::Event {
            action: super::EventAction::Create { event, .. },
        }) = cli.command
        else {
            panic!("event create");
        };
        let request = event.invite_request().unwrap();
        assert_eq!(
            request.to.as_deref(),
            Some("a@example.com, B <b@example.com>")
        );
        assert_eq!(request.cc.as_deref(), Some("c@example.com"));
        assert_eq!(request.subject.as_deref(), Some("Planning"));
        assert_eq!(request.start.as_deref(), Some("2026-07-20T14:00"));
        assert_eq!(request.end.as_deref(), Some("2026-07-20T15:00"));
        assert_eq!(request.duration, None);
        assert_eq!(request.location.as_deref(), Some("Room 1"));
        assert_eq!(request.description.as_deref(), Some("Agenda"));
        assert_eq!(request.zone.as_deref(), Some("Europe/Berlin"));
        assert_eq!(request.all_day, Some(true));
        assert_eq!(request.sequence, Some(3));
        assert_eq!(event.by_mail.uid.as_deref(), Some("u@example.com"));

        let bare = super::Cli::try_parse_from([
            "mp",
            "event",
            "create",
            "--summary",
            "Planning",
            "--start",
            "2026-12-24",
        ])
        .expect("parses");
        let Some(super::Commands::Event {
            action: super::EventAction::Create { event, .. },
        }) = bare.command
        else {
            panic!("event create");
        };
        let request = event.invite_request().unwrap();
        assert_eq!((request.to, request.cc), (None, None));
        assert_eq!((request.zone, request.all_day), (None, None));
        assert_eq!(request.sequence, None);
    }

    /// `mp completions zsh` renders the whole command tree as a zsh completion
    /// function named for the `mp` binary, not the clap `mailypoppins` name.
    #[test]
    fn completions_render_a_zsh_script_for_mp() {
        use clap::Parser;
        let cli = super::Cli::try_parse_from(["mp", "completions", "zsh"]).expect("parses");
        assert!(matches!(
            cli.command,
            Some(super::Commands::Completions {
                shell: clap_complete::Shell::Zsh,
                ..
            })
        ));
        let mut out = Vec::new();
        super::write_completions(clap_complete::Shell::Zsh, &mut out).unwrap();
        let script = String::from_utf8(out).expect("UTF-8");
        assert!(script.contains("#compdef mp"), "{script:.200}");
        assert!(script.contains("_mp"));
        assert!(script.contains("daemon"));
        assert!(script.contains("completions"));
    }

    /// The global `-A` / `--account` reaches every subcommand, including the
    /// ones that used to declare a local `--account` and so rejected `-A`.
    #[test]
    fn the_global_account_selector_works_on_every_per_account_subcommand() {
        use clap::Parser;
        for args in [
            &["mp", "contacts", "stats", "-A", "x"][..],
            &["mp", "contacts", "search", "ada", "-A", "x"][..],
            &["mp", "contacts", "rebuild", "--account", "x"][..],
            &["mp", "calendar", "rebuild", "-A", "x"][..],
            &["mp", "calendar", "list", "-A", "x"][..],
            &["mp", "calendar", "hide", "cal-1", "-A", "x"][..],
            &["mp", "event", "show", "ev-1", "-A", "x"][..],
            &[
                "mp",
                "event",
                "create",
                "--summary",
                "s",
                "--start",
                "2026-11-18",
                "-A",
                "x",
            ][..],
            &["mp", "event", "respond", "ev-1", "accept", "-A", "x"][..],
            &["mp", "util", "cutover", "--dry-run", "-A", "x"][..],
            &["mp", "config", "set-password", "smtp", "-A", "x"][..],
            &["mp", "config", "oauth2-login", "--account", "x"][..],
        ] {
            let cli = super::Cli::try_parse_from(args)
                .unwrap_or_else(|e| panic!("{args:?} must parse: {e}"));
            assert_eq!(cli.account.as_deref(), Some("x"), "{args:?}");
        }
    }

    /// Every flat name 0.14 retired fails as a usage error naming its
    /// replacement, written alone or after the global options (PERSO-436).
    #[test]
    fn every_old_command_name_is_refused_with_its_replacement() {
        let message = |args: &[&str]| {
            super::renamed_command(args).map(|error| {
                assert_eq!(error.kind(), clap::error::ErrorKind::InvalidSubcommand);
                assert_eq!(error.exit_code(), 2, "{args:?} is a usage error");
                error.to_string()
            })
        };
        for (old, new) in super::RENAMED_COMMANDS {
            for args in [
                vec!["mp", old, "x"],
                vec!["mp", "-A", "work", old, "x"],
                vec!["mp", "--account", "work", old, "x"],
                vec!["mp", "--account=work", old, "x"],
                vec!["mp", "-Awork", old, "x"],
                vec!["mp", "--profile", "dev", "-A", "work", old, "x"],
                vec!["mp", "--profile=dev", old, "x"],
            ] {
                let text = message(&args).unwrap_or_else(|| panic!("{args:?} must be refused"));
                assert!(
                    text.contains(&format!("`mp {old}` was renamed in 0.14: use {new}.")),
                    "{text}"
                );
                assert!(text.contains("`mp --help` lists the commands"), "{text}");
            }
        }
        let delete = message(&["mp", "delete", "x"]).unwrap();
        assert!(
            delete.contains("`mp draft delete`") && delete.contains("`mp mail delete`"),
            "{delete}"
        );
        let invite = message(&["mp", "-A", "work", "invite", "accept", "x"]).unwrap();
        assert!(
            invite.contains("`mp event respond <selector> accept|tentative|decline`"),
            "{invite}"
        );
        let store = message(&["mp", "store", "gc"]).unwrap();
        assert!(store.contains("`mp util gc`"), "{store}");
    }

    /// The table reads the command word only: a new command, an option's
    /// value or a word after `--` that spells an old name runs as typed.
    #[test]
    fn a_new_command_or_an_option_value_is_not_an_old_name() {
        for args in [
            &["mp"][..],
            &["mp", "--help"][..],
            &["mp", "draft", "list"][..],
            &["mp", "mail", "archive", "send"][..],
            &["mp", "-A", "list", "draft", "list"][..],
            &["mp", "--account", "archive", "mail", "list"][..],
            &["mp", "--profile", "send", "sync"][..],
            &["mp", "--", "archive"][..],
            &["mp", "block", "add", "spam@example.com"][..],
            &["mp", "-A", "work", "block", "list"][..],
            &["mp", "block", "--help"][..],
            &["mp", "block"][..],
            &["mp", "drafts/a3f9c2e1b4d5f607"][..],
        ] {
            assert!(
                super::renamed_command(args).is_none(),
                "{args:?} is no old command"
            );
        }
        // The old `mp block <address>` is still caught past the noun, also
        // behind options, which are skipped as for the command word.
        for args in [
            &["mp", "block", "spam@example.com"][..],
            &["mp", "block", "-A", "work", "spam@example.com"][..],
            &["mp", "block", "--account=work", "spam@example.com"][..],
            &["mp", "block", "--keep-existing", "spam@example.com"][..],
            &["mp", "block", "--json", "-A", "work", "spam@example.com"][..],
            &["mp", "block", "--", "spam@example.com"][..],
        ] {
            let text = super::renamed_command(args)
                .unwrap_or_else(|| panic!("{args:?} must be refused"))
                .to_string();
            assert!(text.contains("use `mp block add`"), "{text}");
        }
        // Today's verbs behind the same options run as typed.
        for args in [
            &["mp", "block", "-A", "work", "list"][..],
            &["mp", "block", "--profile", "dev", "add", "spam@example.com"][..],
            &["mp", "block", "-A", "work"][..],
        ] {
            assert!(super::renamed_command(args).is_none(), "{args:?} runs");
        }
        // No old name is a command of today but `block`, which the word after
        // it tells apart.
        let cmd = super::cli_command();
        for (old, _) in super::RENAMED_COMMANDS {
            assert!(
                *old == "block" || cmd.find_subcommand(old).is_none(),
                "`mp {old}` is both refused and a command"
            );
        }
    }

    /// Every `mp ...` command the notes hand-off prompt tells the agent to
    /// run is one of today's: none is an old name, and each parses, a
    /// selector left out where the prompt names the command alone aside. The
    /// prompt is read from its snapshot, which `the_batch_prompt` in
    /// `src/daemon/notes.rs` pins to what the daemon renders.
    #[test]
    fn the_notes_prompt_names_only_commands_that_run() {
        let prompt = include_str!(
            "daemon/snapshots/mailypoppins__daemon__notes__tests__the_batch_prompt.snap"
        );
        let commands: Vec<&str> = prompt
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|quoted| quoted.starts_with("mp "))
            .collect();
        assert!(commands.len() >= 6, "{commands:?}");
        for command in commands {
            let line = command
                .replace("<selector>", "mp://tum/inbox/question@example.com")
                .replace("<id>", "e5a7712c")
                .replace("<name>", "follow-up")
                .replace("<address>", "ada@example.com")
                .replace("\"...\"", "text");
            let args: Vec<&str> = line.split_whitespace().collect();
            assert!(
                super::renamed_command(&args).is_none(),
                "`{command}` is an old name"
            );
            if let Err(error) = super::cli_command().try_get_matches_from(&args) {
                assert_eq!(
                    error.kind(),
                    clap::error::ErrorKind::MissingRequiredArgument,
                    "`{command}` does not parse: {error}"
                );
            }
        }
    }

    /// `mp event respond` takes an event id or the received invitation mail,
    /// by selector or by key with `--mailbox` (PERSO-436).
    #[test]
    fn event_respond_takes_an_event_id_or_an_invitation_mail() {
        use clap::Parser;
        let respond = |args: &[&str]| match super::Cli::try_parse_from(args)
            .unwrap_or_else(|e| panic!("{args:?} must parse: {e}"))
            .command
        {
            Some(super::Commands::Event {
                action: super::EventAction::Respond { event, mailbox, .. },
            }) => (event, mailbox),
            _ => panic!("{args:?} is `mp event respond`"),
        };
        assert_eq!(
            respond(&["mp", "event", "respond", "AAMkAG", "accept"]),
            ("AAMkAG".to_string(), None)
        );
        assert_eq!(
            respond(&[
                "mp",
                "event",
                "respond",
                "mp://tum/INBOX/inv@example.com",
                "decline",
                "--comment",
                "away",
            ]),
            ("mp://tum/INBOX/inv@example.com".to_string(), None)
        );
        assert_eq!(
            respond(&[
                "mp",
                "event",
                "respond",
                "inv@example.com",
                "tentative",
                "--mailbox",
                "INBOX",
            ]),
            ("inv@example.com".to_string(), Some("INBOX".to_string()))
        );
        // Every received selector form `mp invite` took answers the mail;
        // an event id, Graph's with a `/` included, answers the event.
        for (event, mailbox) in [
            ("mp://tum/inbox/inv@example.com", None),
            ("inbox/inv@example.com", None),
            ("inbox/inv@example.com/42", None),
            ("inv@example.com", None),
            ("<inv@example.com>", None),
            ("inv", Some("inbox")),
        ] {
            assert!(
                super::respond_names_mail(event, mailbox),
                "{event} {mailbox:?} names the invitation mail"
            );
        }
        // A CalDAV id is its href, `@` and all; a received selector is
        // never a file path, so a path-looking word is an event id too.
        for event in [
            "imip:42",
            "AAMkAGI2TG93AAA=",
            "AAMkAGI2/TG93+AAA=",
            "7h2kq0ffbs1p0cdq9r8m4e3o5k",
            "/dav/calendars/user/me@x.com/work/a1b2@host.ics",
            "/calendars/me/work/a1b2.ics",
            "./invite.eml",
        ] {
            assert!(
                !super::respond_names_mail(event, None),
                "{event} names an event"
            );
        }
    }

    /// `mp calendar view` takes `-A` more than once, before or after the
    /// subcommand, and every account it names reaches the view.
    #[test]
    fn calendar_view_takes_several_accounts() {
        use clap::Parser;
        let accounts = |args: &[&str]| match super::Cli::try_parse_from(args)
            .unwrap_or_else(|e| panic!("{args:?} must parse: {e}"))
            .command
        {
            Some(super::Commands::Calendar {
                action: super::CalendarAction::View { accounts, .. },
            }) => accounts,
            _ => panic!("{args:?} is a calendar view"),
        };
        assert_eq!(
            accounts(&["mp", "calendar", "view", "-A", "a", "-A", "b"]),
            ["a", "b"]
        );
        assert_eq!(accounts(&["mp", "-A", "a", "calendar", "view"]), ["a"]);
        assert!(accounts(&["mp", "calendar", "view", "week"]).is_empty());
        assert_eq!(
            accounts(&["mp", "calendar", "view", "day", "--on", "-1", "-A", "a"]),
            ["a"]
        );
    }
}
