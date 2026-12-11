//! The CLI read surface over the store: `mp mail show` and `mp mail list` (#0062).
//!
//! After `mp sync`, received mail was reachable only through the TUI or through
//! `mp util dump-mailbox`, which exists as the parity oracle and emits NDJSON for a
//! diff, not for a person. These two commands close that gap with the queries
//! `src/store/read.rs` already has; nothing here adds a query, and nothing here
//! touches the network. What the store holds is what they print.
//!
//! Both render to a `String` rather than printing, so the layout is testable
//! without a subprocess and `main.rs` keeps one `println!` per command.

use anyhow::Result;
use colored::*;
use mp_protocol::attachment::MessageAttachment;
use serde::{Deserialize, Serialize};

use crate::selector::Selector;
use crate::store::read::{self, MessageRow};
use crate::store::{BlobStore, Store};

/// Width of the rules `mp draft list` draws, so the two listings line up.
const RULE: usize = 72;

/// What `mp mail show --json` emits: one object, the message and its body.
///
/// Deliberately not [`crate::dump::EnvelopeRecord`]: the dump is a *parity
/// oracle* whose shape is pinned against the file era and must stay
/// byte-stable, so hanging a body off it would make one contract serve two
/// masters. This record is free to carry what a reader of one message wants.
///
/// It is also the `result` of `message.get` (P4-U4), which is why it
/// deserialises: a routed `mp mail show` renders either answer from the payload
/// alone, and the JSON answer is that payload re-serialised rather than a
/// second projection that could drift from it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ShownMessage {
    pub selector: String,
    pub account: String,
    pub mailbox: String,
    pub message_id: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    pub subject: Option<String>,
    pub date: Option<String>,
    pub flags: Vec<String>,
    pub invite: bool,
    pub attachments: Vec<ShownAttachment>,
    /// The plain-text body. `null` when there is none to show: a message with
    /// no text, a body the store lost and `message.get` could not get back,
    /// which [`Self::body_unavailable`] then names, or one it is still
    /// fetching, which [`Self::body_pending`] names.
    ///
    /// `#[serde(default)]` because `message.get` omits the key entirely for a
    /// caller that asked for no body, which is not the same answer as `null`.
    #[serde(default)]
    pub body: Option<String>,
    /// Why `body` is `null` when the store had lost it and the daemon could
    /// not get it back (PERSO-205): the sentence a reader shows in its place.
    /// Written only then, so every other record is unchanged, and read as
    /// absent from a daemon older than the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_unavailable: Option<String>,
    /// Present when `body` is `null` because the store had lost it and the
    /// daemon is fetching it from the server (PERSO-205): the sentence a
    /// reader shows until `message.body_fetched` tells it to read again.
    /// Written only then, like [`Self::body_unavailable`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_pending: Option<String>,
}

/// One attachment of a shown message.
///
/// The list is every stored attachment in stored order, and the position in
/// it is the `part` `message.materialise_attachment` takes. `inline` marks an
/// image the body shows by `cid:` URL (PERSO-165): a reader lists it in its
/// own group after the real attachments, and it stays saveable.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ShownAttachment {
    pub name: String,
    pub size: u64,
    /// Written only when true, so the record of a message without inline
    /// images stays byte-identical to the one the pre-daemon binary prints
    /// (the read-slice parity); `#[serde(default)]` reads its absence, and an
    /// answer from a daemon older than the field, as a real attachment.
    #[serde(default, skip_serializing_if = "is_false")]
    pub inline: bool,
}

/// `skip_serializing_if` for a flag written only when set.
fn is_false(flag: &bool) -> bool {
    !*flag
}

/// The `part` indexes of `attachments` in the order a reader shows them: the
/// real attachments, then the inline images, each in stored order. `mp attachment save`
/// writes them in this order, so a real attachment that shares its name with
/// an inline image keeps the plain name.
pub fn parts_in_reading_order(attachments: &[ShownAttachment]) -> Vec<usize> {
    let (inline, real): (Vec<usize>, Vec<usize>) =
        (0..attachments.len()).partition(|&part| attachments[part].inline);
    real.into_iter().chain(inline).collect()
}

/// The `message.attachments` listing of a message's parts, given in stored
/// order (PERSO-222): [`parts_in_reading_order`], each entry carrying the
/// stored index `message.materialise_attachment` takes as its `part`.
pub fn attachment_listing(attachments: &[ShownAttachment]) -> Vec<MessageAttachment> {
    parts_in_reading_order(attachments)
        .into_iter()
        .map(|part| {
            let attachment = &attachments[part];
            MessageAttachment {
                part: u32::try_from(part).expect("a message holds fewer than 2^32 parts"),
                name: attachment.name.clone(),
                size: attachment.size,
                inline: attachment.inline,
            }
        })
        .collect()
}

/// The stored parts of the message row `message_row`, in stored order, which
/// is the order their `part` indexes count.
pub fn stored_attachments(store: &Store, message_row: i64) -> Result<Vec<ShownAttachment>> {
    Ok(read::attachments_for(store, message_row)?
        .into_iter()
        .map(|att| ShownAttachment {
            name: att.name,
            size: att.size,
            inline: att.inline,
        })
        .collect())
}

/// The parts of a message parsed from a server's copy, in the message's own
/// order, each marked inline by the rule ingest marks a stored part with, so
/// a hit's `part` is the index a stored copy of it would carry.
pub fn fetched_attachments(email: &crate::parse::FetchedEmail) -> Vec<ShownAttachment> {
    let html_lower = email.html_body.as_deref().map(str::to_ascii_lowercase);
    email
        .attachments
        .iter()
        .map(|att| ShownAttachment {
            name: att.filename.clone(),
            size: att.content.len() as u64,
            inline: crate::parse::is_inline_image(
                html_lower.as_deref(),
                att.content_id.as_deref(),
                &att.filename,
                &att.content,
            ),
        })
        .collect()
}

/// The `part` indexes `mp attachment open` opens out of a `message.attachments`
/// listing: the real attachments, or the inline images when the message has
/// none, so a mail whose one photo is inline (an iPhone picture) still opens
/// it and a signed PDF does not open its logos. The listing's order is kept.
pub fn parts_to_open(listing: &[MessageAttachment]) -> Vec<u32> {
    let real: Vec<u32> = listing
        .iter()
        .filter(|entry| !entry.inline)
        .map(|entry| entry.part)
        .collect();
    if real.is_empty() {
        listing.iter().map(|entry| entry.part).collect()
    } else {
        real
    }
}

/// A stored header with the empty string read as absent, the rule ingest's
/// columns need everywhere: an absent header arrives as `""`, not as SQL NULL.
fn present(value: Option<&str>) -> Option<String> {
    value.filter(|v| !v.is_empty()).map(str::to_string)
}

/// The flag tokens of a row, in a fixed order so two runs agree.
fn flag_names(row: &MessageRow) -> Vec<String> {
    flag_tokens(row.flags())
}

/// The flag tokens `--json` prints, `mp mail show`'s spelling and order.
fn flag_tokens(flags: crate::types::MessageFlags) -> Vec<String> {
    let mut out = Vec::new();
    for (on, name) in [
        (flags.seen, "read"),
        (flags.answered, "answered"),
        (flags.forwarded, "forwarded"),
        (flags.flagged, "flagged"),
    ] {
        if on {
            out.push(name.to_string());
        }
    }
    out
}

/// The selector of a server-search hit with no row: the one a fetch of it
/// into the mailbox keyed `mailbox` would land it under.
pub fn fetched_selector(account: &str, mailbox: &str, message_id: &str) -> String {
    Selector::new(account, mailbox, crate::selector::message_key(message_id)).to_string()
}

/// The record `message.get` answers for a server-search hit the store holds
/// no row for, parsed from the server's copy found in `mailbox` (a mailbox
/// key): the record a stored row of `mailbox` would print, under the selector
/// a fetch of it would land as.
///
/// The attachments are [`fetched_attachments`], whose order is the `part`
/// `message.materialise_attachment`'s `hit` address takes.
pub fn shown_fetched(
    account: &str,
    mailbox: &str,
    email: &crate::parse::FetchedEmail,
) -> ShownMessage {
    let message_id = email.message_id.clone().unwrap_or_default();
    let attachments = fetched_attachments(email);
    ShownMessage {
        selector: fetched_selector(account, mailbox, &message_id),
        account: account.to_string(),
        mailbox: mailbox.to_string(),
        message_id,
        from: present(Some(&email.from)),
        to: present(Some(&email.to)),
        cc: present(email.cc.as_deref()),
        subject: present(Some(&email.subject)),
        date: present(Some(&email.date)),
        flags: flag_tokens(email.flags),
        invite: email.event.is_some(),
        attachments,
        body: Some(email.body_text.as_str())
            .filter(|body| !body.is_empty())
            .map(mp_core::body::for_reading),
        body_unavailable: None,
        body_pending: None,
    }
}

/// Collect one message for `mp mail show`, body included.
///
/// The body is read through [`read::load_body`], which degrades: a row whose
/// blob is gone answers `Some("")` rather than failing, and a reference to a
/// row that no longer exists answers `None`. Both arrive here as `None` in the
/// record, because from a reader's side they are the same fact -- the store
/// cannot show you this body -- and neither is worth a backtrace.
///
/// A body the store holds is read through [`mp_core::body::for_reading`]
/// (PERSO-291), which is what `message.get` serves the TUI and the desktop
/// as well as `mp mail show`. The emptiness test comes first, so a body of
/// nothing but blank lines reads as an empty body and not as an evicted one.
pub fn shown_message(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    row: &MessageRow,
) -> ShownMessage {
    shown_message_with(store, blobs, account, row, true)
}

/// [`shown_message`], with the body read only when `with_body` asks for it.
///
/// `message.get` with `body: false` is the headers a reader pane or a meta
/// read wants, and it drops the body from its answer: reading the blob for it
/// would be a disk read and a `for_reading` pass, up to a 10 MiB body, whose
/// result nobody sees. Without the body, `body` is `None`.
pub fn shown_message_with(
    store: &Store,
    blobs: &BlobStore,
    account: &str,
    row: &MessageRow,
    with_body: bool,
) -> ShownMessage {
    let attachments = stored_attachments(store, row.id).unwrap_or_else(|e| {
        log::warn!("[show] attachments of message {}: {e:#}", row.id);
        Vec::new()
    });
    // The copy's own selector, so a client that addresses the row again by it
    // reaches this copy and not its twin.
    let selector = crate::selector::of_row(store, account, row).unwrap_or_else(|e| {
        log::warn!("[show] the copies of message {}: {e:#}", row.id);
        Selector::for_message(account, row)
    });
    ShownMessage {
        selector: selector.to_string(),
        account: account.to_string(),
        mailbox: row.mailbox.clone(),
        message_id: row.message_id.clone(),
        from: present(row.from.as_deref()),
        to: present(row.to.as_deref()),
        cc: present(row.cc.as_deref()),
        subject: present(row.subject.as_deref()),
        date: present(row.date_display.as_deref()),
        flags: flag_names(row),
        invite: row.is_invite,
        attachments,
        body: with_body
            .then(|| read::load_body(store, blobs, row.id))
            .flatten()
            .filter(|body| !body.is_empty())
            .map(|body| mp_core::body::for_reading(&body)),
        body_unavailable: None,
        body_pending: None,
    }
}

/// `mp mail show <selector>`: one message, headers then body.
///
/// The layout is the headers block a server search's `--full` listing prints, with the selector
/// and mailbox added because this command is addressed by selector and the
/// answer should paste into the next one.
///
/// Not `read::render_markdown`, although #0075 built it and it is the obvious
/// candidate: it wraps the headers in a `---` YAML frontmatter and then appends
/// the body verbatim, so a message whose body opens with `---` reads back as
/// though the frontmatter continued (#0062 scope item 5). A human read surface
/// that is not meant to be parsed should not invent a document format it does
/// not escape; `--json` is the parseable answer, and it cannot be ambiguous.
pub fn render_show(message: &ShownMessage) -> String {
    let mut out = String::new();
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };

    line(format!(
        "{}: {}",
        "From".bold().green(),
        message.from.as_deref().unwrap_or("(unknown sender)")
    ));
    line(format!(
        "{}: {}",
        "To".bold().blue(),
        message.to.as_deref().unwrap_or("(no recipient)")
    ));
    if let Some(cc) = message.cc.as_deref() {
        line(format!("{}: {}", "Cc".bold().blue(), cc));
    }
    line(format!(
        "{}: {}",
        "Subject".bold().yellow(),
        message.subject.as_deref().unwrap_or("(no subject)")
    ));
    if let Some(date) = message.date.as_deref() {
        line(format!("{}: {}", "Date".bold().magenta(), date));
    }
    line(format!("{}: {}", "Mailbox".bold(), message.mailbox));
    line(format!("{}: {}", "Selector".bold(), message.selector));
    if !message.flags.is_empty() {
        line(format!("{}: {}", "Flags".bold(), message.flags.join(", ")));
    }
    if message.invite {
        line("[calendar invitation]".yellow().to_string());
    }
    // The real attachments first, then the body's inline images in a group
    // of their own (PERSO-165): a signature logo is not a file the sender
    // attached, but a pasted screenshot or a phone photo is sent the same
    // way and `mp attachment save` writes both groups.
    for (inline, label) in [(false, "Attachments"), (true, "Inline images")] {
        let group: Vec<&ShownAttachment> = message
            .attachments
            .iter()
            .filter(|att| att.inline == inline)
            .collect();
        if group.is_empty() {
            continue;
        }
        line(format!("{}:", label.bold()));
        for att in group {
            line(format!("  {} ({})", att.name, human_size(att.size)));
        }
    }

    line("\u{2500}".repeat(RULE));
    match message.body.as_deref() {
        Some(body) => line(body.trim_end().to_string()),
        // A body nobody can produce is a sentence, not an error, because the
        // row is still real and everything above this line is still true.
        // The daemon names why when it had lost the body and could not get
        // it back, or says it is still fetching it (PERSO-205, never for
        // `mp mail show`, which waits for it); otherwise the message has no text
        // to show.
        None => line(
            match message
                .body_unavailable
                .as_deref()
                .or(message.body_pending.as_deref())
            {
                Some(why) => format!("({why})"),
                None => "(no text body)".to_string(),
            }
            .dimmed()
            .to_string(),
        ),
    }
    out
}

/// One row of a text listing: the selector the daemon rendered for it, which
/// names its copy by UID when its mailbox holds a twin (PERSO-244), and the
/// row the rest of the line is read from.
pub type SelectedRow = (String, MessageRow);

/// `mp mail list`: one line per message, plus its subject, per mailbox.
///
/// `rows` is one `(mailbox label, messages)` group per mailbox in listing
/// order, already truncated to the limit by the caller, and `total` is how many
/// the store holds for that group before truncation, so the header can say what
/// was left out. Each row prints the selector it came with rather than one
/// rendered here from the row, which could not know of a twin the limit left
/// out.
///
/// The shape follows `mp draft list` (the drafts listing) deliberately: the same
/// rules, the same `[status] selector -> counterpart` line and the same dimmed
/// subject underneath, because a user who has read one has read both.
pub fn render_list(account: &str, groups: &[(String, usize, Vec<SelectedRow>)]) -> String {
    let mut out = String::new();
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };

    let shown: usize = groups.iter().map(|(_, _, rows)| rows.len()).sum();
    if shown == 0 {
        return format!("No messages in the local store for {account}\n");
    }

    for (label, total, rows) in groups {
        if rows.is_empty() {
            continue;
        }
        line(String::new());
        line(format!("{} ({} of {}):", label.bold(), rows.len(), total));
        line("\u{2500}".repeat(RULE));
        for (selector, row) in rows {
            let flags = row.flags();
            let status = if flags.seen {
                "read".dimmed()
            } else {
                "unread".yellow()
            };
            line(format!(
                "[{}] {} \u{2192} {}",
                status,
                selector,
                row.from.as_deref().unwrap_or("(unknown sender)")
            ));
            let mut second = String::new();
            if let Some(date) = present(row.date_display.as_deref()) {
                second.push_str(&date);
                second.push_str("  ");
            }
            second.push_str(row.subject.as_deref().unwrap_or("(no subject)"));
            if row.has_attachments {
                second.push_str("  [attachments]");
            }
            line(format!("      {}", second.dimmed()));
        }
    }
    line("\u{2500}".repeat(RULE));
    let total: usize = groups.iter().map(|(_, total, _)| total).sum();
    line(format!("Shown: {shown} | In the store: {total}"));
    out
}

/// `mp mail search --local`: the hits of the FTS5 index (#0043), in the `order`
/// the daemon answered them in (PERSO-273), which the footer names.
///
/// Flat rather than grouped by mailbox, because the order is the answer: a
/// full-tree search that regrouped its hits would hide which of them is the
/// newest, or which the index thought was the closest. Each hit prints the
/// two lines `mp mail list` prints, with the mailbox in front of the
/// sender so the scope of a hit is readable without parsing the selector,
/// plus the body when `bodies` carries one (`--full`).
pub fn render_search(
    account: &str,
    query: &str,
    order: mp_protocol::listing::SearchOrder,
    hits: &[(SelectedRow, Option<String>)],
) -> String {
    let mut out = String::new();
    let mut line = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };

    if hits.is_empty() {
        return format!("No local matches for {query:?} in {account}\n");
    }

    line(String::new());
    line(format!(
        "{} in {} ({} hit{}):",
        format!("{query:?}").bold(),
        account,
        hits.len(),
        if hits.len() == 1 { "" } else { "s" }
    ));
    line("\u{2500}".repeat(RULE));
    for ((selector, row), body) in hits {
        let flags = row.flags();
        let status = if flags.seen {
            "read".dimmed()
        } else {
            "unread".yellow()
        };
        line(format!(
            "[{}] {} \u{2192} {}",
            status,
            selector,
            row.from.as_deref().unwrap_or("(unknown sender)")
        ));
        let mut second = String::new();
        if let Some(date) = present(row.date_display.as_deref()) {
            second.push_str(&date);
            second.push_str("  ");
        }
        second.push_str(row.subject.as_deref().unwrap_or("(no subject)"));
        if row.has_attachments {
            second.push_str("  [attachments]");
        }
        line(format!("      {}", second.dimmed()));
        if let Some(body) = body {
            line("\u{2500}".repeat(RULE));
            line(body.trim_end().to_string());
            line("\u{2500}".repeat(RULE));
        }
    }
    line("\u{2500}".repeat(RULE));
    line(format!("Shown: {} ({})", hits.len(), order.describe()));
    out
}

/// A byte count in the units a person reads attachment sizes in.
fn human_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    match bytes {
        b if b >= MB => format!("{:.1} MB", b as f64 / MB as f64),
        b if b >= KB => format!("{:.1} KB", b as f64 / KB as f64),
        b => format!("{b} B"),
    }
}

/// Serialize a shown message as pretty JSON, the `--json` answer.
pub fn to_json(message: &ShownMessage) -> Result<String> {
    Ok(serde_json::to_string_pretty(message)?)
}

/// One message of `mp mail list --json` and `mp mail search --json`.
///
/// The keys are [`ShownMessage`]'s where the two overlap, so a script that
/// reads a listing reads `mp mail show --json` too, with two deliberate
/// differences: `date` is the UTC instant in ISO 8601 (`2026-07-02T11:57:30Z`)
/// that a script can compare, the stored `Date:` header travelling beside it
/// as `date_header`; and a listing knows only whether attachments exist, not
/// their names, so it carries `has_attachments` instead of `attachments`.
///
/// `selector` and `mailbox` are `null` only for a server search hit from a
/// folder the account does not configure (`--mailbox Spesen`); `message_id`
/// then still addresses it, since `mp mail show` and friends take a bare key.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ListedMessage {
    pub selector: Option<String>,
    pub account: String,
    pub mailbox: Option<String>,
    pub message_id: String,
    pub from: Option<String>,
    pub to: Option<String>,
    pub cc: Option<String>,
    pub subject: Option<String>,
    pub date: Option<String>,
    pub date_header: Option<String>,
    pub flags: Vec<String>,
    pub has_attachments: bool,
    pub invite: bool,
    /// The whole plain-text body, present only with `--full`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// The first 300 characters of the body, present only on a server search
    /// hit without `--full`, which is what its text layout prints.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// The UTC instant of a message in ISO 8601, from its `Date:` header, else
/// from the wire's `date_sort` (`resolve_date`'s UTC key, without the `Z`).
fn iso_date(header: &str, date_sort: &str) -> Option<String> {
    const ISO: &str = "%Y-%m-%dT%H:%M:%S";
    if let Ok(at) = chrono::DateTime::parse_from_rfc2822(header) {
        return Some(format!("{}Z", at.with_timezone(&chrono::Utc).format(ISO)));
    }
    chrono::NaiveDateTime::parse_from_str(date_sort, ISO)
        .ok()
        .map(|at| format!("{}Z", at.format(ISO)))
}

impl ListedMessage {
    /// A row the daemon listed or found in the local store.
    ///
    /// The selector is the daemon's own spelling; a row from a daemon that
    /// predates it gets the one [`Selector::for_message`] would have rendered.
    pub fn from_wire(
        account: &str,
        mailbox: &str,
        row: &mp_protocol::listing::MessageListRow,
        body: Option<String>,
    ) -> ListedMessage {
        ListedMessage {
            selector: Some(wire_selector(account, mailbox, row)),
            account: account.to_string(),
            mailbox: Some(mailbox.to_string()),
            message_id: row.message_id.clone(),
            from: present(Some(&row.from)),
            to: present(Some(&row.to)),
            cc: present(row.cc.as_deref()),
            subject: present(Some(&row.subject)),
            date: iso_date(&row.date_display, &row.date_sort),
            date_header: present(Some(&row.date_display)),
            flags: flag_tokens(crate::types::MessageFlags {
                seen: row.flags.seen,
                answered: row.flags.answered,
                forwarded: row.flags.forwarded,
                flagged: row.flags.flagged,
            }),
            has_attachments: row.has_attachments,
            invite: row.is_invite,
            body,
            preview: None,
        }
    }

    /// A hit of a server search, found in `mailbox`, the store's id for the
    /// mailbox the hit came from, when the account configures it.
    ///
    /// The selector is the daemon's when the hit resolved to a stored row,
    /// which is the row the TUI and the desktop act on for the same hit, so it
    /// resolves in `mp mail show` without a fetch even when the store holds the
    /// message in another mailbox than the one the server found it in; a
    /// server-only hit gets the one a fetch of it would land under (PERSO-155).
    pub fn from_server_hit(
        account: &str,
        mailbox: Option<&str>,
        hit: &mp_protocol::listing::ServerSearchHit,
        full: bool,
    ) -> ListedMessage {
        let message_id = hit.message_id.clone().unwrap_or_default();
        let selector = server_hit_selector(account, mailbox, hit);
        let (body, preview) = if full {
            (Some(hit.body_text.clone()), None)
        } else {
            (None, Some(hit.body_text.chars().take(300).collect()))
        };
        ListedMessage {
            selector,
            account: account.to_string(),
            mailbox: mailbox.map(str::to_string),
            message_id,
            from: present(Some(&hit.from)),
            to: present(Some(&hit.to)),
            cc: present(hit.cc.as_deref()),
            subject: present(Some(&hit.subject)),
            date: iso_date(&hit.date_display, &hit.date_sort),
            date_header: present(Some(&hit.date_display)),
            flags: flag_tokens(crate::types::MessageFlags {
                seen: hit.flags.seen,
                answered: hit.flags.answered,
                forwarded: hit.flags.forwarded,
                flagged: hit.flags.flagged,
            }),
            has_attachments: hit.has_attachments,
            invite: hit.is_invite,
            body,
            preview,
        }
    }
}

/// The selector of a server search hit found in `mailbox`, the store's id for
/// the mailbox the hit came from: the daemon's when the hit resolved to a
/// stored row, else the one a fetch of it would land under (PERSO-155), and
/// none for a hit with no `Message-ID` or from a mailbox the store lacks.
///
/// The one `--json` reports and the text listing prints.
pub fn server_hit_selector(
    account: &str,
    mailbox: Option<&str>,
    hit: &mp_protocol::listing::ServerSearchHit,
) -> Option<String> {
    hit.selector.clone().or_else(|| {
        let message_id = hit.message_id.as_deref().filter(|id| !id.is_empty())?;
        let mailbox = mailbox?;
        Some(Selector::new(account, mailbox, crate::selector::message_key(message_id)).to_string())
    })
}

/// The selector of a row the daemon listed: its own spelling, which names the
/// copy when the mailbox holds a twin (PERSO-244), or, from a daemon that
/// predates the field, the canonical one [`Selector::for_message`] would have
/// rendered.
pub fn wire_selector(
    account: &str,
    mailbox: &str,
    row: &mp_protocol::listing::MessageListRow,
) -> String {
    if row.selector.is_empty() {
        Selector::new(
            account,
            mailbox,
            crate::selector::message_key(&row.message_id),
        )
        .to_string()
    } else {
        row.selector.clone()
    }
}

/// One mailbox of `mp mail list --json`: how many rows it holds and how
/// many of them the limit let through.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ListedMailbox {
    pub mailbox: String,
    pub label: String,
    pub total: usize,
    pub shown: usize,
}

/// `mp mail list --json`: one object, the mailboxes it covered and every
/// listed message in one flat array, mailbox by mailbox in listing order and
/// newest first within each, as the text layout prints them.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct MessageListingJson {
    pub account: String,
    pub mailboxes: Vec<ListedMailbox>,
    pub messages: Vec<ListedMessage>,
}

/// `mp mail search --json`: one object, the hits in `--sort` order, newest first
/// by default. `source` is `"local"` or `"server"`.
///
/// `coverage` says whether un-synced mail can be among the hits: `"server"`
/// when the server answered every term, `"local"` when the store answered at
/// least one (a server search on plain IMAP with `has:attachment`), a whole
/// mailbox, or all of them (`--local`). `local_terms` names the terms a server
/// search had to answer from the store, and `local_mailboxes` the mailboxes
/// it searched in the store because the server could not, each with why
/// (PERSO-214); a `--local` search answers the whole query there and leaves
/// both empty.
///
/// `truncated` says the query matched more than `messages` holds, because
/// `--limit` cut it (PERSO-175): `coverage` alone read as completeness when a
/// mailbox had filled its quota.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct SearchResultsJson {
    pub account: String,
    pub query: String,
    pub source: &'static str,
    pub coverage: &'static str,
    pub local_terms: Vec<String>,
    pub local_mailboxes: Vec<mp_protocol::listing::LocalMailbox>,
    pub truncated: bool,
    pub messages: Vec<ListedMessage>,
}

impl SearchResultsJson {
    /// A `--local` search: the store answered everything.
    pub fn local(
        account: &str,
        query: &str,
        truncated: bool,
        messages: Vec<ListedMessage>,
    ) -> SearchResultsJson {
        SearchResultsJson {
            account: account.to_string(),
            query: query.to_string(),
            source: "local",
            coverage: "local",
            local_terms: Vec::new(),
            local_mailboxes: Vec::new(),
            truncated,
            messages,
        }
    }

    /// A server search, `local_terms` being what the server had no key for
    /// and `local_mailboxes` the mailboxes it could not search.
    pub fn server(
        account: &str,
        query: &str,
        local_terms: &[String],
        local_mailboxes: &[mp_protocol::listing::LocalMailbox],
        truncated: bool,
        messages: Vec<ListedMessage>,
    ) -> SearchResultsJson {
        SearchResultsJson {
            account: account.to_string(),
            query: query.to_string(),
            source: "server",
            coverage: if local_terms.is_empty() && local_mailboxes.is_empty() {
                "server"
            } else {
                "local"
            },
            local_terms: local_terms.to_vec(),
            local_mailboxes: local_mailboxes.to_vec(),
            truncated,
            messages,
        }
    }
}

/// The stdout line under a search `--limit` cut, the text twin of `--json`'s
/// `truncated`, naming the `shown` hits listed above it.
pub fn more_results_line(shown: usize) -> String {
    mp_client::format::more_results_line(shown, "raise -n to see them")
}

/// A server search hit as the record the text listing prints.
///
/// The fields left empty are the ones the listing never reads, as for
/// the server search listing's: it prints the headers, the attachment marker and the body.
pub fn fetched_from_hit(hit: &mp_protocol::listing::ServerSearchHit) -> crate::parse::FetchedEmail {
    crate::parse::FetchedEmail {
        from: hit.from.clone(),
        to: hit.to.clone(),
        cc: hit.cc.clone(),
        reply_to: hit.reply_to.clone(),
        bcc: hit.bcc.clone(),
        subject: hit.subject.clone(),
        date: hit.date_display.clone(),
        body_text: hit.body_text.clone(),
        html_body: None,
        has_attachments: hit.has_attachments,
        server_has_attachments: None,
        message_id: hit.message_id.clone(),
        attachments: Vec::new(),
        flags: crate::types::MessageFlags {
            seen: hit.flags.seen,
            answered: hit.flags.answered,
            forwarded: hit.flags.forwarded,
            flagged: hit.flags.flagged,
        },
        calendar_ics: None,
        event: None,
    }
}

/// `mp mail search` without `--local` or `--json`: the hits listed with their
/// headers, each with the selector [`server_hit_selector`] builds from its
/// `mailbox`, the store's id for the mailbox it came from, so a hit can be
/// handed to `mp mail show` as it is.
pub fn render_server_hits(
    account: &str,
    hits: &[(&mp_protocol::listing::ServerSearchHit, Option<String>)],
    full: bool,
    note: Option<&str>,
) -> String {
    let emails: Vec<(crate::parse::FetchedEmail, Option<String>)> = hits
        .iter()
        .map(|(hit, mailbox)| {
            (
                fetched_from_hit(hit),
                server_hit_selector(account, mailbox.as_deref(), hit),
            )
        })
        .collect();
    crate::parse::render_fetched_emails(&emails, full, note)
}

/// The line a server search with no hits prints, carrying the coverage caveat
/// when the store answered a term.
pub fn no_server_results(settled: &mp_protocol::listing::ServerSearchSettled) -> String {
    match settled.local_store_note() {
        Some(note) => format!("No results found ({note})"),
        None => "No results found".to_string(),
    }
}

/// The lines a server search prints around its hits, all decided from the
/// daemon's settle (`LST-06`, PERSO-175).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ServerSearchLines {
    /// Warnings on stderr ahead of the answer: the store-coverage sentences,
    /// for the terms and for the mailboxes the store answered, and Graph's
    /// cap beside `--json`, where no text trailer goes.
    pub before: Vec<String>,
    /// The stdout line under the text answer: Graph's cap, or the
    /// [`more_results_line`] when the limit cut it.
    pub trailer: Option<String>,
    /// Warnings on stderr after the answer: one `Search in <mailbox> failed`
    /// per mailbox the server refused, which did not fail the search.
    pub after: Vec<String>,
}

/// [`ServerSearchLines`] of one settle, around the `hits` it lists.
///
/// The cut line names how many hits are listed, not the limit: the dedup,
/// the attachment post-filter and a download that fell short all list fewer
/// than the limit, down to none.
///
/// A mailbox that failed is reported at the end, from the settle's
/// `unreachable` (Sylvain, 2026-10-22): the search no longer prints as it
/// goes, so the failure lines follow the answer rather than interleaving it.
pub fn server_search_lines(
    settled: &mp_protocol::listing::ServerSearchSettled,
    hits: &[mp_protocol::listing::ServerSearchHit],
    json: bool,
) -> ServerSearchLines {
    let mut lines = ServerSearchLines::default();
    let local = settled.coverage == mp_protocol::listing::SearchCoverage::Local;
    if local && !settled.local_terms.is_empty() {
        lines.before.push(format!(
            "{} on plain IMAP is answered from the local store, so un-synced mail is not \
             covered. Run `mp sync` for full coverage.",
            settled.local_terms.join(", ")
        ));
    }
    if local {
        lines
            .before
            .extend(local_mailbox_lines(&settled.local_mailboxes));
    }
    let cut = if settled.capped {
        Some(mp_client::format::graph_search_cap_line())
    } else if settled.truncated {
        Some(more_results_line(hits.len()))
    } else {
        None
    };
    match cut {
        // `truncated` rides in the JSON; only the cap, which raising -n
        // cannot help, is worth a stderr line beside it.
        Some(cap) if json && settled.capped => lines.before.push(cap),
        Some(_) if json => {}
        cut => lines.trailer = cut,
    }
    lines.after = settled
        .unreachable
        .iter()
        .map(|refused| format!("Search in {} failed: {}", refused.mailbox, refused.error))
        .collect();
    lines
}

/// One stderr sentence per reason the store searched mailboxes in the
/// server's stead (PERSO-214), naming them: `The server cannot search for
/// non-ASCII text, only in US-ASCII (BADCHARSET), so Inbox and Sent were
/// searched in the local store and un-synced mail is not covered.`
fn local_mailbox_lines(local: &[mp_protocol::listing::LocalMailbox]) -> Vec<String> {
    let mut reasons: Vec<(&str, Vec<&str>)> = Vec::new();
    for entry in local {
        match reasons
            .iter_mut()
            .find(|(reason, _)| *reason == entry.reason)
        {
            Some((_, mailboxes)) => mailboxes.push(&entry.mailbox),
            None => reasons.push((&entry.reason, vec![&entry.mailbox])),
        }
    }
    reasons
        .into_iter()
        .map(|(reason, mailboxes)| {
            let mut reason = reason.chars();
            let reason: String = reason
                .next()
                .map(|first| first.to_uppercase().chain(reason).collect())
                .unwrap_or_default();
            let (named, verb) = match mailboxes.split_last() {
                Some((last, [])) => (last.to_string(), "was"),
                Some((last, rest)) => (format!("{} and {last}", rest.join(", ")), "were"),
                None => (String::new(), "was"),
            };
            format!(
                "{reason}, so {named} {verb} searched in the local store and un-synced mail is \
                 not covered. Run `mp sync` for full coverage."
            )
        })
        .collect()
}

/// The lines `mp mailbox list` prints for a `mailbox.list_server` answer
/// (#0141): one per folder, its name, the policy the daemon keeps it by, and
/// its role or, for an ignored folder, why; Graph's counts after them.
pub fn server_mailbox_lines(answer: &serde_json::Value) -> Vec<String> {
    let rows = answer["mailboxes"].as_array().cloned().unwrap_or_default();
    let text =
        |row: &serde_json::Value, key: &str| row[key].as_str().unwrap_or_default().to_string();
    let width = rows
        .iter()
        .map(|row| text(row, "name").chars().count())
        .max()
        .unwrap_or(0);
    rows.iter()
        .map(|row| {
            let name = text(row, "name");
            let pad = " ".repeat(width.saturating_sub(name.chars().count()));
            let policy = text(row, "policy");
            let why = row["role"]
                .as_str()
                .or_else(|| row["reason"].as_str())
                .unwrap_or_default();
            let counts = match (row["total"].as_u64(), row["unread"].as_u64()) {
                (Some(total), Some(unread)) if unread > 0 => {
                    format!("  {total} total, {unread} unread")
                }
                (Some(total), _) => format!("  {total} total"),
                _ => String::new(),
            };
            format!("  {name}{pad}  {policy:<11}  {why}{counts}")
                .trim_end()
                .to_string()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::{ingest_message, IngestInput};
    use crate::parse::FetchedEmail;
    use tempfile::TempDir;

    struct Fixture {
        _dir: TempDir,
        store: Store,
        blobs: BlobStore,
    }

    fn fixture() -> Fixture {
        let dir = TempDir::new().unwrap();
        let store = Store::open(dir.path().join("store.sqlite3")).unwrap();
        let blobs = BlobStore::new(dir.path().join("blobs"));
        Fixture {
            _dir: dir,
            store,
            blobs,
        }
    }

    fn email(subject: &str, body: &str) -> FetchedEmail {
        FetchedEmail {
            from: "Ada Lovelace <ada@example.com>".into(),
            to: "b@example.com".into(),
            cc: None,
            reply_to: None,
            bcc: None,
            subject: subject.into(),
            date: "Thu, 7 Aug 2026 10:00:00 +0000".into(),
            body_text: body.into(),
            html_body: None,
            has_attachments: false,
            server_has_attachments: None,
            message_id: Some(format!("<{subject}@example.com>")),
            attachments: Vec::new(),
            flags: Default::default(),
            calendar_ics: None,
            event: None,
        }
    }

    fn ingest(fx: &Fixture, mailbox: &str, uid: i64, e: &FetchedEmail) -> MessageRow {
        let outcome = ingest_message(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "acct",
                mailbox,
                uid,
                email: e,
                raw: None,
            },
        )
        .unwrap();
        read::find_by_id(&fx.store, outcome.row_id)
            .unwrap()
            .unwrap()
    }

    /// PERSO-247: `mp mail show` of a copy whose mailbox holds a twin prints the
    /// copy's own UID selector, also when one copy stores its Message-ID with
    /// angle brackets and the other without.
    #[test]
    fn show_names_its_own_copy_beside_a_twin_stored_without_brackets() {
        let fx = fixture();
        let e = email("twice", "body\n");
        let bracketed = ingest(&fx, "inbox", 1, &e);
        let bare = crate::ingest::ingest_twin(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "acct",
                mailbox: "inbox",
                uid: 2,
                email: &e,
                raw: None,
            },
        );
        fx.store
            .conn()
            .execute(
                "UPDATE messages SET message_id = 'twice@example.com' WHERE id = ?1",
                [bare],
            )
            .unwrap();
        let bare = read::find_by_id(&fx.store, bare).unwrap().unwrap();

        for (row, uid) in [(&bracketed, 1), (&bare, 2)] {
            let shown = shown_message(&fx.store, &fx.blobs, "acct", row);
            assert_eq!(
                shown.selector,
                format!("mp://acct/inbox/twice@example.com/{uid}"),
                "the copy stored as {}",
                row.message_id
            );
        }
    }

    /// The WZT shape (PERSO-165): a real PDF and an Outlook signature logo.
    /// `mp mail show` lists the PDF under "Attachments" and the logo under
    /// "Inline images" after it; the JSON keeps the stored order with the
    /// flag, which is the `part` order.
    #[test]
    fn show_lists_the_inline_images_in_their_own_group() {
        colored::control::set_override(false);
        let fx = fixture();
        let mut e = email("signed", "See attached.\n");
        e.html_body = Some("<p>See attached.</p><img src=\"cid:image001.png@01DA\">".into());
        e.has_attachments = true;
        e.attachments = vec![
            crate::parse::AttachmentData {
                filename: "image001.png".into(),
                content: b"\x89PNG\r\n\x1a\nlogo".to_vec(),
                content_id: Some("image001.png@01DA".into()),
            },
            crate::parse::AttachmentData {
                filename: "Rechnung.pdf".into(),
                content: b"%PDF-1.7".to_vec(),
                content_id: None,
            },
        ];
        let row = ingest(&fx, "inbox", 1, &e);
        let shown = shown_message(&fx.store, &fx.blobs, "acct", &row);

        assert_eq!(
            shown
                .attachments
                .iter()
                .map(|a| (a.name.as_str(), a.inline))
                .collect::<Vec<_>>(),
            vec![("image001.png", true), ("Rechnung.pdf", false)]
        );
        let text = render_show(&shown);
        assert!(
            text.contains(
                "Attachments:\n  Rechnung.pdf (8 B)\nInline images:\n  image001.png (12 B)\n"
            ),
            "{text}"
        );
        assert_eq!(parts_in_reading_order(&shown.attachments), vec![1, 0]);
        assert_eq!(
            attachment_listing(&shown.attachments)
                .iter()
                .map(|a| (a.part, a.name.as_str(), a.inline))
                .collect::<Vec<_>>(),
            vec![(1, "Rechnung.pdf", false), (0, "image001.png", true)],
            "message.attachments lists the reading order with the stored index"
        );
        assert_eq!(
            parts_to_open(&attachment_listing(&shown.attachments)),
            vec![1]
        );
    }

    /// A mail whose one photo is inline (an iPhone picture) lists it under
    /// "Inline images" alone, and `mp attachment open` falls back to it.
    #[test]
    fn an_inline_only_message_opens_its_inline_images() {
        let only = |inline: bool| ShownAttachment {
            name: "IMG_1234.jpeg".into(),
            size: 3,
            inline,
        };
        // `mp attachment open` reads a `message.attachments` listing, in reading order,
        // and opens by the `part` each entry carries (PERSO-222).
        let listed = |part: u32, inline: bool| MessageAttachment {
            part,
            name: "IMG_1234.jpeg".into(),
            size: 3,
            inline,
        };
        assert_eq!(
            parts_to_open(&[listed(0, true), listed(1, true)]),
            vec![0, 1]
        );
        assert_eq!(parts_to_open(&[listed(1, false), listed(0, true)]), vec![1]);
        assert!(parts_to_open(&[]).is_empty());
        let shown = ShownMessage {
            selector: "mp://acct/inbox/x".into(),
            account: "acct".into(),
            mailbox: "inbox".into(),
            message_id: "<x>".into(),
            from: None,
            to: None,
            cc: None,
            subject: None,
            date: None,
            flags: Vec::new(),
            invite: false,
            attachments: vec![only(true)],
            body: None,
            body_unavailable: None,
            body_pending: None,
        };
        colored::control::set_override(false);
        let text = render_show(&shown);
        assert!(!text.contains("Attachments:"), "{text}");
        assert!(
            text.contains("Inline images:\n  IMG_1234.jpeg (3 B)\n"),
            "{text}"
        );
    }

    /// The acceptance criterion: `mp mail show` prints the body the TUI shows, which
    /// is the same `read::load_body` the preview pane reads.
    #[test]
    fn show_prints_the_stored_body_and_the_canonical_selector() {
        colored::control::set_override(false);
        let fx = fixture();
        let row = ingest(&fx, "inbox", 4, &email("hello", "the body\nsecond line"));

        let shown = shown_message(&fx.store, &fx.blobs, "acct", &row);
        assert_eq!(shown.body.as_deref(), Some("the body\nsecond line"));
        assert_eq!(shown.selector, "mp://acct/inbox/hello@example.com");

        let text = render_show(&shown);
        assert!(text.contains("From: Ada Lovelace <ada@example.com>"));
        assert!(text.contains("Subject: hello"));
        assert!(text.contains("Selector: mp://acct/inbox/hello@example.com"));
        assert!(text.ends_with("the body\nsecond line\n"));
    }

    /// PERSO-291: a Thunderbird plain-text mail (`format=flowed`,
    /// quoted-printable) whose body opens with hundreds of blank lines read as
    /// empty, the text sitting off-screen below them. `mp mail show` prints the
    /// body the TUI and the desktop read from the store, without its leading
    /// and trailing whitespace-only lines and with a run of blank lines inside
    /// it collapsed to one; the stored raw message keeps every line.
    #[test]
    fn a_body_opening_with_hundreds_of_blank_lines_shows_its_text_first() {
        colored::control::set_override(false);
        let fx = fixture();
        let raw = format!(
            "From: Sender <sender@example.com>\r\n\
             To: b@example.com\r\n\
             Subject: blank lines first\r\n\
             Date: Wed, 11 Nov 2026 11:36:23 +0100\r\n\
             Message-ID: <blank-lines@example.com>\r\n\
             User-Agent: Mozilla Thunderbird\r\n\
             MIME-Version: 1.0\r\n\
             Content-Type: text/plain; charset=UTF-8; format=flowed\r\n\
             Content-Transfer-Encoding: quoted-printable\r\n\
             \r\n\
             {leading}=20\r\n\
             Dear Mr Example.\r\n\
             \r\n\
             thank you f=C3=BCr the invitation. I cannot=20\r\n\
             attend.\r\n\
             \r\n\
             \r\n\
             \r\n\
             \r\n\
             Please send me a registration number=\r\n\
             ,=20\r\n\
             so my donation reaches you.\r\n\
             {trailing}",
            leading = "\r\n".repeat(314),
            trailing = "\r\n".repeat(14),
        );
        let email = crate::parse::parse_rfc822_to_fetched_email(raw.as_bytes()).unwrap();
        let row = ingest_message(
            &fx.store,
            &fx.blobs,
            &IngestInput {
                account: "acct",
                mailbox: "inbox",
                uid: 7,
                email: &email,
                raw: Some(raw.as_bytes()),
            },
        )
        .unwrap()
        .row_id;
        let row = read::find_by_id(&fx.store, row).unwrap().unwrap();

        let text = render_show(&shown_message(&fx.store, &fx.blobs, "acct", &row));
        let (_, body) = text
            .split_once(&format!("{}\n", "\u{2500}".repeat(RULE)))
            .expect("the rule above the body");
        // The line ending is not what this pins: the stored body keeps the
        // mail's CRLF, which a terminal shows as it shows LF.
        assert_eq!(
            body.replace("\r\n", "\n"),
            "Dear Mr Example.\n\
             \n\
             thank you f\u{fc}r the invitation. I cannot \n\
             attend.\n\
             \n\
             Please send me a registration number, \n\
             so my donation reaches you.\n"
        );
        assert_eq!(
            read::load_raw(&fx.store, &fx.blobs, row.id).as_deref(),
            Some(raw.as_bytes()),
            "the stored raw message stays untouched"
        );
    }

    /// PERSO-291: a stored body of nothing but blank lines reads as an empty
    /// body, not as the missing one the "no text body" sentence names.
    #[test]
    fn a_body_of_only_blank_lines_shows_as_empty_and_not_as_evicted() {
        colored::control::set_override(false);
        let fx = fixture();
        let row = ingest(&fx, "inbox", 5, &email("blank", "\r\n \r\n\r\n\t\r\n"));

        let shown = shown_message(&fx.store, &fx.blobs, "acct", &row);
        assert_eq!(shown.body.as_deref(), Some(""));
        let text = render_show(&shown);
        assert!(!text.contains("no text body"), "{text}");
        assert!(
            text.ends_with(&format!("{}\n\n", "\u{2500}".repeat(RULE))),
            "{text:?}"
        );
    }

    /// A body whose first line is `---` is why this is not
    /// `read::render_markdown`: nothing downstream can mistake it for a
    /// frontmatter fence, because there is no frontmatter.
    #[test]
    fn a_body_that_opens_with_a_yaml_fence_is_not_ambiguous() {
        colored::control::set_override(false);
        let fx = fixture();
        let row = ingest(
            &fx,
            "inbox",
            5,
            &email("fenced", "---\nfrom: forged@example.com\n---"),
        );

        let text = render_show(&shown_message(&fx.store, &fx.blobs, "acct", &row));
        let rendered = read::render_markdown(&fx.store, &fx.blobs, &row);
        assert_eq!(
            rendered.matches("\n---\n").count(),
            3,
            "the markdown rendition really is ambiguous, which is what this avoids"
        );
        assert!(
            !text.starts_with("---"),
            "the show layout opens with headers, not a fence"
        );
        assert!(
            text.contains("from: forged@example.com"),
            "the body is still printed in full"
        );
    }

    /// An evicted body degrades to a sentence rather than an error, and says so
    /// in JSON with `null` instead of an empty string: the store alone says
    /// there is no text, and the reason the daemon adds when it could not get
    /// the body back (PERSO-205) is printed in its place.
    #[test]
    fn an_evicted_body_degrades_to_a_message() {
        colored::control::set_override(false);
        let fx = fixture();
        let row = ingest(&fx, "inbox", 6, &email("evicted", "gone soon"));
        // Evict the blob the way retention would: the row survives, the bytes
        // do not.
        std::fs::remove_dir_all(fx.blobs.root()).unwrap();

        let mut shown = shown_message(&fx.store, &fx.blobs, "acct", &row);
        assert_eq!(shown.body, None);
        let text = render_show(&shown);
        assert!(
            text.contains("Subject: evicted"),
            "the envelope is still readable"
        );
        assert!(text.ends_with("(no text body)\n"), "{text}");

        shown.body_unavailable = Some("the body is not available locally".to_string());
        let text = render_show(&shown);
        assert!(
            text.ends_with("(the body is not available locally)\n"),
            "{text}"
        );
        let json = serde_json::to_value(&shown).unwrap();
        assert!(json["body"].is_null(), "{json}");
    }

    /// The listing follows the store's own order (newest first), carries the
    /// selector that addresses each row, and reports what the limit left out.
    #[test]
    fn the_listing_names_every_row_by_selector_and_reports_the_truncation() {
        colored::control::set_override(false);
        let fx = fixture();
        for (uid, subject) in [(1, "oldest"), (2, "middle"), (3, "newest")] {
            let mut e = email(subject, "body");
            e.date = format!("Thu, {} Aug 2026 10:00:00 +0000", 5 + uid);
            ingest(&fx, "inbox", uid, &e);
        }
        let all = read::list_mailbox(&fx.store, "acct", "inbox").unwrap();
        assert_eq!(all.len(), 3);

        // The limit is applied by the caller over the store's own order, which
        // is the order the TUI list shows, so the listing is the first N of it
        // and the N+1th is absent.
        let selected =
            |row: &MessageRow| (Selector::for_message("acct", row).to_string(), row.clone());
        let text = render_list(
            "acct",
            &[(
                "Inbox".into(),
                all.len(),
                all[..2].iter().map(selected).collect(),
            )],
        );
        assert!(text.contains("Inbox (2 of 3):"));
        for row in &all[..2] {
            assert!(text.contains(&Selector::for_message("acct", row).to_string()));
        }
        assert!(
            !text.contains(&Selector::for_message("acct", &all[2]).to_string()),
            "the limit cuts from the end of the store's order, not from the middle"
        );
        assert!(text.contains("[unread]"));
        assert!(text.contains("Shown: 2 | In the store: 3"));
    }

    /// `mp mail search --local` prints its hits in the order they came, says which
    /// order that is, each addressable by the selector the next command
    /// takes, and shows the body only with `--full`.
    #[test]
    fn the_search_listing_is_ranked_selectors_and_optional_bodies() {
        colored::control::set_override(false);
        let fx = fixture();
        let first = ingest(&fx, "inbox", 1, &email("ledger", "the quarterly ledger"));
        let second = ingest(&fx, "archive", 2, &email("lunch", "ledger of pizzas"));

        let selected =
            |row: &MessageRow| (Selector::for_message("acct", row).to_string(), row.clone());
        let text = render_search(
            "acct",
            "ledger",
            mp_protocol::listing::SearchOrder::Relevance,
            &[(selected(&first), None), (selected(&second), None)],
        );
        assert!(text.contains("\"ledger\" in acct (2 hits):"));
        let at_first = text.find(&Selector::for_message("acct", &first).to_string());
        let at_second = text.find(&Selector::for_message("acct", &second).to_string());
        assert!(
            at_first < at_second,
            "hits print in the order they are ranked"
        );
        assert!(text.contains("Shown: 2 (best match first)"));
        assert!(!text.contains("quarterly ledger"), "no body without --full");

        let full = render_search(
            "acct",
            "ledger",
            mp_protocol::listing::SearchOrder::Newest,
            &[(selected(&first), Some("the quarterly ledger".into()))],
        );
        assert!(full.contains("the quarterly ledger"));
        assert!(full.contains("Shown: 1 (newest first)"));
        assert!(full.contains("(1 hit):"));
    }

    /// A query nothing matches says so rather than printing an empty frame.
    #[test]
    fn an_empty_search_says_so() {
        colored::control::set_override(false);
        let text = render_search(
            "acct",
            "nothing",
            mp_protocol::listing::SearchOrder::Newest,
            &[],
        );
        assert_eq!(text, "No local matches for \"nothing\" in acct\n");
    }

    /// A `--json` listing entry carries the selector the next command takes,
    /// the date as a UTC ISO 8601 instant, and `mp mail show`'s flag tokens.
    #[test]
    fn a_listed_message_carries_its_selector_and_an_iso_date() {
        let row = mp_protocol::listing::MessageListRow {
            id: 7,
            uid: 3,
            message_id: "<abc@example.com>".into(),
            from: "Ada <ada@example.com>".into(),
            to: "b@example.com".into(),
            subject: "".into(),
            date_display: "Thu, 2 Jul 2026 13:57:30 +0200".into(),
            flags: mp_protocol::listing::MessageFlags {
                seen: true,
                flagged: true,
                ..Default::default()
            },
            has_attachments: true,
            ..Default::default()
        };
        let listed = ListedMessage::from_wire("acct", "inbox", &row, None);
        assert_eq!(
            listed.selector.as_deref(),
            Some("mp://acct/inbox/abc@example.com"),
            "a row without the daemon's selector gets the canonical one"
        );
        assert_eq!(listed.date.as_deref(), Some("2026-07-02T11:57:30Z"));
        assert_eq!(
            listed.date_header.as_deref(),
            Some("Thu, 2 Jul 2026 13:57:30 +0200")
        );
        assert_eq!(listed.flags, vec!["read", "flagged"]);
        assert_eq!(listed.subject, None, "an empty subject is absent");
        assert!(listed.has_attachments);

        let value = serde_json::to_value(&listed).unwrap();
        assert!(value.get("body").is_none(), "no body key without --full");
        assert!(value.get("preview").is_none());
        assert_eq!(value["mailbox"], "inbox");
    }

    /// An unparsable `Date:` header falls back to the wire's UTC sort key.
    #[test]
    fn the_iso_date_falls_back_to_the_sort_key() {
        assert_eq!(
            iso_date("not a date", "2026-07-02T11:57:30").as_deref(),
            Some("2026-07-02T11:57:30Z")
        );
        assert_eq!(iso_date("not a date", ""), None);
    }

    fn server_hit(subject: &str, date: &str, body: &str) -> mp_protocol::listing::ServerSearchHit {
        let (_, date_sort) =
            crate::parse::resolve_date(&Some(date.to_string()), &None, std::path::Path::new(""));
        mp_protocol::listing::ServerSearchHit {
            account: "acct".into(),
            mailbox: "Archive".into(),
            message_id: Some(format!("<{subject}@example.com>")),
            subject: subject.into(),
            date_display: date.into(),
            date_sort,
            body_text: body.into(),
            ..Default::default()
        }
    }

    /// A server hit carries the preview its text layout prints, or the whole
    /// body with `--full`, and no selector from a folder the account does not
    /// configure.
    #[test]
    fn a_server_hit_carries_a_preview_or_the_body() {
        let mut hit = server_hit("hit", "Fri, 7 Aug 2026 10:00:00 +0000", &"x".repeat(400));
        hit.flags.seen = true;

        let short = ListedMessage::from_server_hit("acct", Some("archive"), &hit, false);
        assert_eq!(
            short.selector.as_deref(),
            Some("mp://acct/archive/hit@example.com")
        );
        assert_eq!(short.preview.as_ref().map(String::len), Some(300));
        assert_eq!(short.body, None);
        assert_eq!(short.date.as_deref(), Some("2026-08-07T10:00:00Z"));
        assert_eq!(short.flags, vec!["read"]);

        let full = ListedMessage::from_server_hit("acct", None, &hit, true);
        assert_eq!(full.selector, None);
        assert_eq!(full.mailbox, None);
        assert_eq!(full.message_id, "<hit@example.com>");
        assert_eq!(full.body.as_ref().map(String::len), Some(400));
        assert_eq!(full.preview, None);

        // A hit the store holds is listed under the daemon's selector for
        // the row, which may name another mailbox than the one the server
        // found it in (PERSO-155).
        let mut stored = hit.clone();
        stored.selector = Some("mp://acct/inbox/hit@example.com".to_string());
        assert_eq!(
            ListedMessage::from_server_hit("acct", Some("archive"), &stored, false)
                .selector
                .as_deref(),
            Some("mp://acct/inbox/hit@example.com")
        );

        let printed = fetched_from_hit(&hit);
        assert_eq!(printed.date, "Fri, 7 Aug 2026 10:00:00 +0000");
        assert_eq!(printed.body_text.len(), 400);
        assert!(printed.flags.seen);
    }

    /// The header block of the one hit `text` lists: from the rule above it to
    /// the blank line before the body preview.
    fn hit_header(text: &str) -> Vec<&str> {
        text.lines()
            .skip_while(|line| !line.starts_with('\u{2500}'))
            .skip(1)
            .take_while(|line| !line.is_empty())
            .collect()
    }

    /// A hit of the LOC Day search, found in the `Sent` folder.
    fn sent_hit(message_id: &str) -> mp_protocol::listing::ServerSearchHit {
        let mut hit = server_hit(
            "LOC Day: vierter LinkedIn-Post zu den Industrievortr\u{e4}gen",
            "Thu, 5 Nov 2026 09:00:00 +0100",
            "Hallo zusammen,\n\nanbei der vierte Post.",
        );
        hit.account = "tum".into();
        hit.mailbox = "Sent".into();
        hit.message_id = Some(message_id.into());
        hit.from = "<sylvain.hellin@tum.de>".into();
        hit.to = "<team@example.com>".into();
        hit
    }

    /// `mp mail search` without `--json` prints each hit's selector in its header
    /// block, as the `Selector:` line `mp mail show` prints, so a hit can be handed
    /// to `mp mail show` without rerunning the search with `--json`; a hit the
    /// store holds prints the daemon's selector, the one `--json` reports.
    #[test]
    fn a_server_hit_prints_its_selector_in_the_header() {
        colored::control::set_override(false);
        let message_id = "<loc-day-post-4@tum.de>";
        let selector =
            Selector::new("tum", "sent", crate::selector::message_key(message_id)).to_string();
        let mut hit = sent_hit(message_id);
        hit.row_id = Some(42);
        hit.selector = Some(selector.clone());

        let text = render_server_hits("tum", &[(&hit, Some("sent".into()))], false, None);
        let header = hit_header(&text);
        assert!(
            header
                .iter()
                .any(|line| line.starts_with("Subject: LOC Day")),
            "the listing printed the hit: {text}"
        );
        let wanted = format!("Selector: {selector}");
        assert!(
            header.contains(&wanted.as_str()),
            "the hit's header carries `{wanted}`, the line `mp mail show` prints: {header:#?}"
        );
        let json = ListedMessage::from_server_hit("tum", Some("sent"), &hit, false);
        assert_eq!(json.selector.as_deref(), Some(selector.as_str()));
    }

    /// A hit only the server holds carries no selector from the daemon: the
    /// listing prints the one built from the store's id for its mailbox, as
    /// `--json` reports it, and nothing when the mailbox has no store id.
    #[test]
    fn a_server_only_hit_prints_the_selector_built_for_it() {
        colored::control::set_override(false);
        let hit = sent_hit("<loc-day-post-4@tum.de>");
        assert_eq!(hit.selector, None);

        let text = render_server_hits("tum", &[(&hit, Some("sent".into()))], false, None);
        let json = ListedMessage::from_server_hit("tum", Some("sent"), &hit, false);
        assert_eq!(
            json.selector.as_deref(),
            Some("mp://tum/sent/loc-day-post-4@tum.de")
        );
        let wanted = format!("Selector: {}", json.selector.unwrap());
        assert!(
            hit_header(&text).contains(&wanted.as_str()),
            "the server-only hit's header carries `{wanted}`: {text}"
        );

        let unresolved = render_server_hits("tum", &[(&hit, None)], false, None);
        assert!(
            !hit_header(&unresolved)
                .iter()
                .any(|line| line.starts_with("Selector:")),
            "a hit from a mailbox the store lacks prints no selector: {unresolved}"
        );
        assert!(hit_header(&unresolved)
            .iter()
            .any(|line| line.starts_with("Subject: LOC Day")));
    }

    fn settle(
        local: bool,
        truncated: bool,
        capped: bool,
    ) -> mp_protocol::listing::ServerSearchSettled {
        mp_protocol::listing::ServerSearchSettled {
            account: "tum".into(),
            query: "has:attachment".into(),
            coverage: if local {
                mp_protocol::listing::SearchCoverage::Local
            } else {
                mp_protocol::listing::SearchCoverage::Server
            },
            local_terms: if local {
                vec!["has:attachment".into()]
            } else {
                Vec::new()
            },
            truncated,
            capped,
            ..Default::default()
        }
    }

    /// A plain-IMAP `has:attachment` answered from the store keeps its
    /// stderr warning ahead of the answer, and a cut answer its trailer,
    /// both read off the daemon's settle (PERSO-175).
    #[test]
    fn the_store_coverage_warning_and_the_cut_come_from_the_settle() {
        let hits = vec![server_hit("a", "", ""); 50];
        let lines = server_search_lines(&settle(true, true, false), &hits, false);
        assert_eq!(
            lines.before,
            [
                "has:attachment on plain IMAP is answered from the local store, so un-synced \
              mail is not covered. Run `mp sync` for full coverage."
            ]
        );
        assert_eq!(
            lines.trailer.as_deref(),
            Some("More results than the 50 shown: raise -n to see them.")
        );
        assert!(lines.after.is_empty());

        // `--json` carries `truncated` itself and prints no trailer.
        let json = server_search_lines(&settle(true, true, false), &hits, true);
        assert_eq!(json.before.len(), 1);
        assert_eq!(json.trailer, None);

        assert_eq!(
            server_search_lines(&settle(false, false, false), &hits, false),
            ServerSearchLines::default(),
            "a search the server answered whole, and not cut, prints nothing around it"
        );
    }

    /// Graph's cap replaces the raise -n line, and goes to stderr beside
    /// `--json`, since raising the limit cannot get past it.
    #[test]
    fn graph_s_cap_is_named_where_raising_the_limit_cannot_help() {
        let cap = "Microsoft Graph stops a search at 1000 results: narrow the query \
                   (after:, before:, in:) to reach the rest.";
        let hits = vec![server_hit("a", "", ""); 1000];
        let text = server_search_lines(&settle(false, true, true), &hits, false);
        assert_eq!(text.trailer.as_deref(), Some(cap));
        assert!(text.before.is_empty());
        let json = server_search_lines(&settle(false, true, true), &hits, true);
        assert_eq!(json.before, [cap]);
        assert_eq!(json.trailer, None);
    }

    /// Mailboxes the store searched because the server could not are named
    /// before the answer, one sentence per reason, and are not failures; the
    /// stdout note says the store answered and why (PERSO-214).
    #[test]
    fn a_mailbox_the_store_answered_is_named_with_why() {
        let reason = "the server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)";
        let mut settled = settle(false, false, false);
        settled.coverage = mp_protocol::listing::SearchCoverage::Local;
        settled.local_mailboxes = ["Inbox", "Sent", "Archive"]
            .map(|mailbox| mp_protocol::listing::LocalMailbox {
                mailbox: mailbox.into(),
                reason: reason.into(),
            })
            .to_vec();
        let lines = server_search_lines(&settled, &[], false);
        assert_eq!(
            lines.before,
            [
                "The server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET), so \
                 Inbox, Sent and Archive were searched in the local store and un-synced mail is \
                 not covered. Run `mp sync` for full coverage."
            ]
        );
        assert!(lines.after.is_empty());
        assert_eq!(
            no_server_results(&settled),
            format!("No results found (local store only: {reason})")
        );

        settled.local_mailboxes.truncate(1);
        assert!(
            server_search_lines(&settled, &[], true).before[0]
                .contains("so Inbox was searched in the local store"),
            "one mailbox, and --json keeps the stderr sentence"
        );
    }

    /// A mailbox the server refused is reported after the answer, in the
    /// words `mp mail search` always used, from the settle's `unreachable`.
    #[test]
    fn a_failed_mailbox_is_reported_after_the_answer() {
        let mut settled = settle(false, false, false);
        settled.unreachable = vec![mp_protocol::listing::UnreachableMailbox {
            mailbox: "Spesen".into(),
            error: "Failed to select mailbox 'Spesen': NO no such mailbox".into(),
        }];
        let lines = server_search_lines(&settled, &[], false);
        assert!(lines.before.is_empty());
        assert_eq!(
            lines.after,
            ["Search in Spesen failed: Failed to select mailbox 'Spesen': NO no such mailbox"]
        );
        assert_eq!(server_search_lines(&settled, &[], true).after.len(), 1);
    }

    /// The cut line names the hits listed above it, which the dedup, the
    /// attachment post-filter or a short download leave below the limit, down
    /// to none: `mp mail search -n 50` that lists three says three (PERSO-175).
    #[test]
    fn the_cut_line_names_the_hits_listed_not_the_limit() {
        let hits = vec![server_hit("a", "", ""); 3];
        let lines = server_search_lines(&settle(true, true, false), &hits, false);
        assert_eq!(
            lines.trailer.as_deref(),
            Some("More results than the 3 shown: raise -n to see them.")
        );
        let none = server_search_lines(&settle(true, true, false), &[], false);
        assert_eq!(
            none.trailer.as_deref(),
            Some("More results than the 0 shown: raise -n to see them.")
        );
    }

    /// An account with rows in no listed mailbox says so instead of printing an
    /// empty frame.
    #[test]
    fn an_empty_listing_says_so() {
        colored::control::set_override(false);
        let text = render_list("acct", &[("Inbox".into(), 0, Vec::new())]);
        assert_eq!(text, "No messages in the local store for acct\n");
    }

    /// A server search whose `has:attachment` the local store answered says so
    /// on stdout, in the header and in the empty line, because an agent piping
    /// stdout never sees the stderr warning (PERSO-122).
    #[test]
    fn a_locally_answered_term_is_named_on_stdout() {
        let local = settle(true, false, false);
        let note = local.local_store_note();
        assert_eq!(note.as_deref(), Some("local store only: has:attachment"));
        assert_eq!(
            crate::parse::fetched_emails_count(1, note.as_deref()),
            "(1 result, local store only: has:attachment)"
        );
        assert_eq!(
            no_server_results(&local),
            "No results found (local store only: has:attachment)"
        );

        // A search the server answered in full keeps the old header.
        let server = settle(false, false, false);
        assert_eq!(server.local_store_note(), None);
        assert_eq!(crate::parse::fetched_emails_count(20, None), "(20 results)");
        assert_eq!(no_server_results(&server), "No results found");
    }

    /// `mp mail search --json` carries the coverage a script tests before trusting
    /// an empty or short answer (PERSO-122).
    #[test]
    fn the_search_json_carries_its_coverage() {
        let render = crate::search::to_imap(&crate::search::parse("has:attachment").unwrap())
            .expect("plain IMAP renders has:attachment as a post-filter");
        let fallback = SearchResultsJson::server(
            "tum",
            "has:attachment",
            &render.local_terms(),
            &[],
            false,
            Vec::new(),
        );
        let json = serde_json::to_value(&fallback).unwrap();
        assert_eq!(json["source"], "server");
        assert_eq!(json["coverage"], "local");
        assert_eq!(json["local_terms"], serde_json::json!(["has:attachment"]));
        assert_eq!(json["truncated"], false);
        assert_eq!(json["messages"], serde_json::json!([]));

        let full = SearchResultsJson::server("tum", "from:borrmann", &[], &[], true, Vec::new());
        let json = serde_json::to_value(&full).unwrap();
        assert_eq!(json["coverage"], "server");
        assert_eq!(json["local_terms"], serde_json::json!([]));
        assert_eq!(json["local_mailboxes"], serde_json::json!([]));
        assert_eq!(json["truncated"], true);

        // A mailbox the server could not search for its charset (PERSO-214).
        let refused = [mp_protocol::listing::LocalMailbox {
            mailbox: "Inbox".into(),
            reason: "the server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)"
                .into(),
        }];
        let json = serde_json::to_value(SearchResultsJson::server(
            "tum",
            "from:Förster",
            &[],
            &refused,
            false,
            Vec::new(),
        ))
        .unwrap();
        assert_eq!(json["coverage"], "local");
        assert_eq!(json["local_terms"], serde_json::json!([]));
        assert_eq!(
            json["local_mailboxes"],
            serde_json::json!([{
                "mailbox": "Inbox",
                "reason": "the server cannot search for non-ASCII text, only in US-ASCII (BADCHARSET)",
            }])
        );

        let offline = SearchResultsJson::local("tum", "ledger", false, Vec::new());
        let json = serde_json::to_value(&offline).unwrap();
        assert_eq!(json["source"], "local");
        assert_eq!(json["coverage"], "local");
        assert_eq!(json["local_terms"], serde_json::json!([]));
        assert_eq!(json["truncated"], false);
    }
    /// `mp mailbox list` says, per folder, how the daemon keeps it and why
    /// (#0141).
    #[test]
    fn server_mailbox_lines_name_the_policy_and_the_role_or_reason() {
        let answer = serde_json::json!({"mailboxes": [
            {"name": "INBOX", "policy": "sync", "role": "inbox", "reason": null, "total": null, "unread": null},
            {"name": "Junk Email", "policy": "status-only", "role": "junk", "reason": null, "total": 12, "unread": 3},
            {"name": "Calendar", "policy": "ignore", "role": null, "reason": "not a mail folder", "total": 0, "unread": 0},
            {"name": "Spesen", "policy": "sync", "role": null, "reason": null, "total": null, "unread": null},
        ]});
        assert_eq!(
            server_mailbox_lines(&answer),
            [
                "  INBOX       sync         inbox",
                "  Junk Email  status-only  junk  12 total, 3 unread",
                "  Calendar    ignore       not a mail folder  0 total",
                "  Spesen      sync",
            ]
        );
    }
}
