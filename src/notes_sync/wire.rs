//! One note as one message of the notes folder (PERSO-373): what a machine
//! appends for a version of a note, and what it reads back from the other
//! machine's.
//!
//! The body is the whole version, JSON in a base64 `text/plain` part, so it
//! crosses any server byte for byte. The `Message-ID` names the version's
//! [`Stamp`], `<mp-note.<id>.<ms>.<n>.<n|c>.<fingerprint>@<domain>>`, the
//! [`Clock`](crate::daemon::notes::Clock) `ms` and `n` and whether it is a
//! note or a clear: the
//! folder is scanned by it alone, as it is the one header every server keeps
//! (Proton Bridge drops the others at the APPEND, as the drafts mirror
//! found). The `X-Mailypoppins-Note-*` headers spell the id, what the note is
//! on, its state and its time for a person who opens the folder in another
//! mail app; nothing reads them.

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine;

use crate::daemon::notes::{Clock, NoteKey, Stamp, Version};

/// The prefix of the local part of every note's `Message-ID`.
const PREFIX: &str = "mp-note.";

/// What the folder's scan reads of one message: the note it is a version of
/// and the version's stamp, from its `Message-ID` alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Head {
    pub id: String,
    pub stamp: Stamp,
}

/// The `Message-ID` of `version`'s message, under the domain of `from`.
pub fn message_id(version: &Version, from: &str) -> String {
    let domain = from
        .rsplit_once('@')
        .map(|(_, domain)| domain.trim_end_matches('>').trim())
        .filter(|domain| !domain.is_empty() && domain.is_ascii())
        .unwrap_or("mailypoppins.invalid");
    let stamp = version.stamp();
    let kind = if stamp.cleared { 'c' } else { 'n' };
    format!(
        "<{PREFIX}{}.{}.{}.{kind}.{}@{domain}>",
        version.id(),
        stamp.clock.ms,
        stamp.clock.n,
        stamp.fingerprint
    )
}

/// Whether `message_id` is a note's, well formed or not: what keeps a
/// message of the notes folder out of the drafts mirror and of a search.
pub fn is_note(message_id: &str) -> bool {
    crate::draft_mirror::folder::bare_message_id(message_id).starts_with(PREFIX)
}

/// What `message_id` says of the version it names; `None` for a
/// `Message-ID` that names no note's version.
pub fn head(message_id: &str) -> Option<Head> {
    let bare = crate::draft_mirror::folder::bare_message_id(message_id);
    let (local, _domain) = bare.rsplit_once('@')?;
    let parts: Vec<&str> = local.strip_prefix(PREFIX)?.split('.').collect();
    let [id, ms, n, kind, fingerprint] = parts[..] else {
        return None;
    };
    let plain = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    };
    let hex = fingerprint.len() == 16 && fingerprint.bytes().all(|b| b.is_ascii_hexdigit());
    let cleared = match kind {
        "n" => false,
        "c" => true,
        _ => return None,
    };
    if !plain(id) || !hex {
        return None;
    }
    Some(Head {
        id: id.to_string(),
        stamp: Stamp {
            clock: Clock {
                ms: ms.parse().ok()?,
                n: n.parse().ok()?,
            },
            cleared,
            fingerprint: fingerprint.to_string(),
        },
    })
}

/// The message that carries `version`, from `from`, the account's address.
pub fn message(version: &Version, from: &str) -> Vec<u8> {
    let (subject, on, state) = match version {
        Version::Note(note) => (
            match note.subject.trim() {
                "" => format!("Note {}", note.id),
                subject => format!("Note: {subject}"),
            },
            match &note.on {
                Some(NoteKey::Message { message_id, .. }) => format!("message <{message_id}>"),
                Some(NoteKey::Draft { id, .. }) => format!("draft {id}"),
                None => "new email".to_string(),
            },
            note.state.as_str(),
        ),
        Version::Cleared(tomb) => (
            format!("Note {}, cleared", tomb.id),
            String::new(),
            "cleared",
        ),
    };
    let date = chrono::DateTime::parse_from_rfc3339(version.at())
        .map(|at| at.to_rfc2822())
        .unwrap_or_else(|_| chrono::Utc::now().to_rfc2822());
    let json = serde_json::to_string_pretty(version).expect("a note serialises");
    let body = base64::engine::general_purpose::STANDARD.encode(json);
    let mut headers = vec![
        ("From", from_header(from)),
        ("Date", date),
        ("Subject", encoded(&subject)),
        ("Message-ID", message_id(version, from)),
        ("MIME-Version", "1.0".to_string()),
        ("Content-Type", "text/plain; charset=utf-8".to_string()),
        ("Content-Transfer-Encoding", "base64".to_string()),
        ("X-Mailypoppins-Note-Id", encoded(version.id())),
    ];
    if !on.is_empty() {
        headers.push(("X-Mailypoppins-Note-On", encoded(&on)));
    }
    headers.push(("X-Mailypoppins-Note-State", state.to_string()));
    headers.push(("X-Mailypoppins-Note-Updated", encoded(version.at())));
    let mut out = String::new();
    for (name, value) in headers {
        out.push_str(&format!("{name}: {value}\r\n"));
    }
    out.push_str("\r\n");
    for line in body.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(line).expect("base64 is ASCII"));
        out.push_str("\r\n");
    }
    out.into_bytes()
}

/// The version `raw`, a message of the notes folder, carries.
pub fn version(raw: &[u8]) -> Result<Version> {
    let mail = mailparse::parse_mail(raw).context("parsing a note's message")?;
    let part = std::iter::once(&mail)
        .chain(mail.subparts.iter())
        .find(|part| part.ctype.mimetype.eq_ignore_ascii_case("text/plain"))
        .ok_or_else(|| anyhow!("a note's message has no text part"))?;
    let body = part.get_body().context("decoding a note's message")?;
    match serde_json::from_str(body.trim()) {
        Ok(version) => Ok(version),
        Err(e) => bail!("the message carries no note: {e}"),
    }
}

/// `from` as a `From` value: as it is when it is printable ASCII, else its
/// bare address, which an encoded word may not hold.
fn from_header(from: &str) -> String {
    if printable(from) {
        return from.to_string();
    }
    match from.rsplit_once('<') {
        Some((_, rest)) => format!("<{}", rest.trim()),
        None => from.trim().to_string(),
    }
}

fn printable(value: &str) -> bool {
    value.bytes().all(|b| (0x20..0x7f).contains(&b))
}

/// `value` as a header value: as it is when it is printable ASCII, else as
/// RFC 2047 encoded words of at most 45 bytes of UTF-8 each, folded.
fn encoded(value: &str) -> String {
    if printable(value) {
        return value.to_string();
    }
    let mut words = Vec::new();
    let mut chunk = String::new();
    for c in value.chars() {
        if chunk.len() + c.len_utf8() > 45 {
            words.push(std::mem::take(&mut chunk));
        }
        chunk.push(c);
    }
    words.push(chunk);
    words
        .iter()
        .map(|word| {
            format!(
                "=?utf-8?b?{}?=",
                base64::engine::general_purpose::STANDARD.encode(word)
            )
        })
        .collect::<Vec<_>>()
        .join("\r\n ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::notes::{Stored, Tombstone};
    use mp_protocol::note::NoteState;

    const FROM: &str = "Sylvain Hellin <sylvain.hellin@tum.de>";

    fn note() -> Stored {
        Stored {
            id: "c1a2b3c4".to_string(),
            on: Some(NoteKey::message("tum", "abc.123@mail.tum.de")),
            mailbox: Some("inbox".to_string()),
            account: "tum".to_string(),
            preset: Some("reply".to_string()),
            text: "Antwort: gerne, Donnerstag 14 Uhr.\nZweite Zeile, «Grüße» ✓".to_string(),
            state: NoteState::Done,
            result: Some("Draft written:\n> quoted\r\nline".to_string()),
            created: "2026-11-16T09:30:00Z".to_string(),
            updated: "2026-11-16T10:05:00Z".to_string(),
            clock: Clock {
                ms: 1_763_287_500_000,
                n: 3,
            },
            from: "Stefan Fuchs <stefan.fuchs@tum.de>".to_string(),
            to: "sylvain@tum.de".to_string(),
            subject: "Termin – Übergabe".to_string(),
        }
    }

    fn tombstone() -> Version {
        Version::Cleared(Tombstone {
            id: "c1a2b3c4".to_string(),
            account: "tum".to_string(),
            cleared: "2026-11-17T08:00:00Z".to_string(),
            clock: Clock {
                ms: 1_763_366_400_000,
                n: 0,
            },
        })
    }

    /// A note, with non-ASCII text and a multi-line result, and a tombstone
    /// come back from their messages as they went in, and the message's
    /// `Message-ID` names the version's stamp.
    #[test]
    fn a_version_survives_its_message() {
        for sent in [Version::Note(Box::new(note())), tombstone()] {
            let raw = message(&sent, FROM);
            assert!(raw.is_ascii(), "a message is 7-bit");
            assert_eq!(version(&raw).unwrap(), sent);
            let id = crate::draft_mirror::folder::header_value(&raw, "Message-ID").unwrap();
            assert_eq!(id, message_id(&sent, FROM));
            assert!(id.ends_with("@tum.de>"), "{id}");
            let head = head(&id).unwrap();
            assert_eq!(head.id, "c1a2b3c4");
            assert_eq!(head.stamp, sent.stamp());
        }
    }

    /// A note on a draft, with no preset and no result, and a new-email
    /// note, both survive.
    #[test]
    fn notes_on_a_draft_and_on_nothing_survive() {
        let mut on_draft = note();
        on_draft.on = Some(NoteKey::draft("tum", "d-2026-11-16"));
        on_draft.mailbox = None;
        on_draft.preset = None;
        on_draft.result = None;
        on_draft.state = NoteState::Open;
        let mut new_email = on_draft.clone();
        new_email.on = None;
        for sent in [on_draft, new_email] {
            let sent = Version::Note(Box::new(sent));
            assert_eq!(version(&message(&sent, FROM)).unwrap(), sent);
        }
    }

    /// Proton Bridge keeps the `Message-ID` and the body and drops the
    /// `X-` headers: the version still reads back whole.
    #[test]
    fn a_message_stripped_of_its_x_headers_still_reads() {
        let sent = Version::Note(Box::new(note()));
        let raw = String::from_utf8(message(&sent, FROM)).unwrap();
        let stripped: String = raw
            .split_inclusive("\r\n")
            .filter(|line| !line.starts_with("X-Mailypoppins"))
            .collect();
        assert_ne!(stripped, raw);
        assert_eq!(version(stripped.as_bytes()).unwrap(), sent);
    }

    /// The headers a person sees spell the note out.
    #[test]
    fn the_headers_spell_the_note_out() {
        let raw = message(&Version::Note(Box::new(note())), FROM);
        let value = |name| crate::draft_mirror::folder::header_value(&raw, name);
        assert_eq!(value("X-Mailypoppins-Note-Id").as_deref(), Some("c1a2b3c4"));
        assert_eq!(
            value("X-Mailypoppins-Note-On").as_deref(),
            Some("message <abc.123@mail.tum.de>")
        );
        assert_eq!(value("X-Mailypoppins-Note-State").as_deref(), Some("done"));
        assert_eq!(
            value("X-Mailypoppins-Note-Updated").as_deref(),
            Some("2026-11-16T10:05:00Z")
        );
        assert_eq!(value("Subject").as_deref(), Some("Note: Termin – Übergabe"));
        assert_eq!(value("From").as_deref(), Some(FROM));
        let tomb = message(&tombstone(), FROM);
        assert_eq!(
            crate::draft_mirror::folder::header_value(&tomb, "X-Mailypoppins-Note-State")
                .as_deref(),
            Some("cleared")
        );
    }

    /// A `Message-ID` that is not a note version's names none, and a message
    /// that does not carry a version is an error rather than a note.
    #[test]
    fn other_messages_name_no_note() {
        for other in [
            "<CAH1x@mail.gmail.com>",
            "<mp-draft.0123456789abcdef01234567.d1@tum.de>",
            "<mp-note.c1a2b3c4.notatime.0.n.0011223344556677@tum.de>",
            "<mp-note.c1a2b3c4.1763287500000.x.n.0011223344556677@tum.de>",
            "<mp-note.c1a2b3c4.1763287500000.0.x.0011223344556677@tum.de>",
            "<mp-note.c1a2b3c4.1763287500000.0.n.short@tum.de>",
            "<mp-note.c1a2b3c4.1763287500000.n.0011223344556677@tum.de>",
            "<mp-note.c1.a2.1763287500000.0.n.0011223344556677@tum.de>",
        ] {
            assert_eq!(head(other), None, "{other}");
        }
        assert!(version(b"Subject: hi\r\n\r\nhello").is_err());
    }
}
