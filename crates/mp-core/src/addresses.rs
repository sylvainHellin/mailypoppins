//! RFC 5322 address-string handling: the split, the quoting and the two
//! formatters, none of which needs a transport (#0126, P5-U10b).
//!
//! These lived in `send` because that is where the first caller was, exactly
//! as the three IMAP string helpers of [`crate::imap_query`] did. They are
//! pure string functions, and `draft`'s validation and its reply/forward
//! builders read them without wanting a single line of SMTP, so they moved
//! here rather than being duplicated. `send` re-exports all three, so
//! `crate::send::split_addresses` and every other old path resolves unchanged.

/// Normalize a single address so lettre's strict RFC 5322 `Mailbox` parser
/// accepts it.
///
/// Many real-world senders ship `Display Name <user@host>` headers where the
/// display name contains characters that are not RFC 5322 `atext` (e.g.
/// `[`, `]`, `:`, `;`, `(`, `)`, `,`). The fix is to wrap such display names
/// in a quoted-string. We only touch the display name; the address part is
/// left as-is.
///
/// Examples:
/// - `CCBE_Researchers [TUBVCMS] <r@x>` → `"CCBE_Researchers [TUBVCMS]" <r@x>`
/// - `"Doe, Jane" <j@x>` → unchanged (already quoted)
/// - `Alice <a@x>` → unchanged (atext-only display name)
/// - `bob@x.com` → unchanged (no display name)
pub fn normalize_address_for_smtp(addr: &str) -> String {
    let trimmed = addr.trim();
    let (open, close) = match (trimmed.rfind('<'), trimmed.rfind('>')) {
        (Some(o), Some(c)) if o < c => (o, c),
        _ => return trimmed.to_string(),
    };

    let name_part = trimmed[..open].trim();
    let email_part = trimmed[open + 1..close].trim();

    if name_part.is_empty() {
        return format!("<{}>", email_part);
    }

    // Already a single quoted-string spanning the whole display name -- keep.
    if name_part.len() >= 2 && name_part.starts_with('"') && name_part.ends_with('"') {
        return format!("{} <{}>", name_part, email_part);
    }

    format!("{} <{}>", quote_display_name(name_part), email_part)
}

/// RFC 5322 atext, plus FWS (space/tab) and `.` (allowed in dot-atom phrases).
fn is_atext_or_fws(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || matches!(
            c,
            '!' | '#'
                | '$'
                | '%'
                | '&'
                | '\''
                | '*'
                | '+'
                | '-'
                | '/'
                | '='
                | '?'
                | '^'
                | '_'
                | '`'
                | '{'
                | '|'
                | '}'
                | '~'
                | '.'
                | ' '
                | '\t'
        )
}

/// `name` bare when every character is `bare`, otherwise wrapped in a
/// quoted-string with `"` and `\` escaped.
fn quoted_unless(name: &str, bare: impl Fn(char) -> bool) -> String {
    if name.chars().all(bare) {
        return name.to_string();
    }
    // Escape backslashes and double quotes per RFC 5322 quoted-string.
    let escaped = name.replace('\\', "\\\\").replace('"', "\\\"");
    format!("\"{}\"", escaped)
}

/// Return an RFC 5322 `display-name` for `name`: the bare name if it is made
/// entirely of atext + FWS, otherwise wrapped in a quoted-string with `"` and
/// `\` escaped. Shared by [`normalize_address_for_smtp`] and
/// [`format_recipient`] so the quoting rule lives in exactly one place.
fn quote_display_name(name: &str) -> String {
    quoted_unless(name, is_atext_or_fws)
}

/// A display name as the store keeps one ([`stored_mailbox`]): its control
/// characters (a decoded encoded-word may hold a line break) turned to
/// spaces, trimmed, and quoted unless every character is atext, FWS, `.` or
/// non-ASCII, which RFC 6532 lets stand in atext. A name holding any other
/// ASCII character (`(`, `"`, `<`, `,`, `@`, `\`) is so always quoted, and no
/// reader takes a character of it for syntax.
pub fn stored_display_name(name: &str) -> String {
    quoted_unless(&plain_name(name), |c| !c.is_ascii() || is_atext_or_fws(c))
}

/// A comment's text as the store writes it inside `(...)`: its control
/// characters turned to spaces, trimmed, and `\`, `(` and `)` escaped, so no
/// character of it closes the comment or opens another.
pub fn stored_comment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in plain_name(text).chars() {
        if matches!(c, '\\' | '(' | ')') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// `name` with its control characters turned to spaces, trimmed.
fn plain_name(name: &str) -> String {
    let name: String = name
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    name.trim().to_string()
}

/// One mailbox as the store keeps it, from an RFC 822 address header holding
/// an encoded-word (`crate::parse::address_headers`) or from Graph's
/// recipients (`graph::format_recipient`): `Name <address>` with the name as
/// [`stored_display_name`] writes it, so `"Doe, Jane" <j@x>` and
/// `Jürgen Müller <j@x>` read as they always did, and the bare address when
/// there is no name or the name only repeats the address, as
/// [`format_recipient`] writes one.
pub fn stored_mailbox(display_name: &str, address: &str) -> String {
    let name = plain_name(display_name);
    if name.is_empty() || name.to_lowercase() == address.trim().to_lowercase() {
        return address.to_string();
    }
    format!("{} <{address}>", stored_display_name(&name))
}

/// Build a single RFC 5322 recipient string from a display name and address.
///
/// Emits `Name <addr>` with the display name wrapped in a quoted-string when it
/// contains characters outside atext + FWS (e.g. the `,` in a `"Last, First"`
/// contact name), so the result survives [`split_addresses`] as ONE recipient
/// and parses cleanly. The bare address when `display_name` is empty or only
/// repeats the address (trimmed, in any case), as a contact harvested from a
/// Graph `"a@x" <a@x>` often does.
pub fn format_recipient(display_name: &str, address: &str) -> String {
    let name = display_name.trim();
    if name.is_empty() || name.to_lowercase() == address.trim().to_lowercase() {
        return address.to_string();
    }
    format!("{} <{}>", quote_display_name(name), address)
}

/// Split a comma-separated address list at every `,` outside a quoted
/// display name and a comment, each part trimmed and kept whole, its
/// comments included: `"Doe, Jane" <jane@x.com>, bob@x.com (Bob, "B)` is
/// two entries, not four. A `\` inside a quoted name or a comment escapes the
/// character after it, so the `\"` [`format_recipient`] writes for a `"` in a
/// name never ends the quote, and a `"` inside a comment opens no quote
/// (PERSO-261). Comments and quotes are read as
/// [`crate::parse::mailbox_addresses`] reads them: a `(` or a `"` never
/// closed is a literal, and a quoted string closed before such a `"` still
/// holds its `,` (`"Doe, Jane" <j@x>, Bo"b <b@x>` is two entries).
pub fn split_addresses(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut push = |part: &str| {
        let trimmed = part.trim();
        if !trimmed.is_empty() {
            parts.push(trimmed.to_string());
        }
    };
    let mut start = 0;
    for (at, c, quoted) in crate::parse::uncommented_chars(s) {
        if c == ',' && !quoted {
            push(&s[start..at]);
            start = at + 1;
        }
    }
    push(&s[start..]);
    parts
}

/// The first entry [`split_addresses`] answers, borrowed from `s`; `None`
/// when it answers none. A plain list ([`crate::parse::plain_mailboxes`]) is
/// cut by a scan of `s` itself, any other on the same characters
/// [`split_addresses`] reads.
pub fn first_address(s: &str) -> Option<&str> {
    let mut start = 0;
    let mut cut = |at: usize| {
        let part = s[start..at].trim();
        start = at + 1;
        (!part.is_empty()).then_some(part)
    };
    if crate::parse::plain_mailboxes(s) {
        let mut quoted = false;
        for (at, b) in s.bytes().enumerate() {
            quoted ^= b == b'"';
            if b == b',' && !quoted {
                if let Some(part) = cut(at) {
                    return Some(part);
                }
            }
        }
    } else {
        for (at, c, quoted) in crate::parse::uncommented_chars(s) {
            if c == ',' && !quoted {
                if let Some(part) = cut(at) {
                    return Some(part);
                }
            }
        }
    }
    cut(s.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // split_addresses
    // -----------------------------------------------------------------------

    #[test]
    fn split_addresses_simple() {
        let r = split_addresses("alice@x.com, bob@x.com");
        assert_eq!(r, vec!["alice@x.com", "bob@x.com"]);
    }

    #[test]
    fn split_addresses_quoted_comma_in_display_name() {
        let r = split_addresses("\"Doe, Jane\" <jane@example.com>, bob@x.com");
        assert_eq!(r, vec!["\"Doe, Jane\" <jane@example.com>", "bob@x.com"]);
    }

    #[test]
    fn split_addresses_single_quoted_name() {
        let r = split_addresses("\"Doe, Jane\" <jane@x.com>");
        assert_eq!(r, vec!["\"Doe, Jane\" <jane@x.com>"]);
    }

    /// An escaped `"` inside a quoted name leaves the quote open, so the
    /// comma after it stays in the name.
    #[test]
    fn split_addresses_escaped_quote_in_display_name() {
        let one = format_recipient("Jane \"JJ\", Doe \\", "jane@x.com");
        assert_eq!(one, r#""Jane \"JJ\", Doe \\" <jane@x.com>"#);
        let r = split_addresses(&format!("{one}, bob@x.com"));
        assert_eq!(r, vec![one.as_str(), "bob@x.com"]);
    }

    /// A comment is never cut: a `,` or a `"` inside one is the comment's,
    /// as the store writes one back (`x@y (")`, an encoded-word decoded to
    /// a `"`). A `(` or a `"` never closed is a literal, and a quoted name
    /// closed before such a `"` still holds its `,` (PERSO-261).
    #[test]
    fn split_addresses_keeps_a_comment_whole() {
        for (list, parts) in [
            (
                r#"x@blocked.example ("), alice@ok.example"#,
                vec![r#"x@blocked.example (")"#, "alice@ok.example"],
            ),
            (
                "a@x.com (Team, eng), b@y.com",
                vec!["a@x.com (Team, eng)", "b@y.com"],
            ),
            (
                r"a@x.com (\), b), b@y.com",
                vec![r"a@x.com (\), b)", "b@y.com"],
            ),
            (
                "bob@x.com ( , <alice@y.com>",
                vec!["bob@x.com (", "<alice@y.com>"],
            ),
            (
                r#"Bo"b <b@x.com>, c@y.com"#,
                vec![r#"Bo"b <b@x.com>"#, "c@y.com"],
            ),
            (
                r#""Doe, Jane" <jane@x.com>, Bo"b <b@x.com>, c@y.com"#,
                vec![
                    r#""Doe, Jane" <jane@x.com>"#,
                    r#"Bo"b <b@x.com>"#,
                    "c@y.com",
                ],
            ),
            (
                r#""Smith (Ops), A" <a@x.com>, Bo"b (c, d) <b@x.com>, c@y.com"#,
                vec![
                    r#""Smith (Ops), A" <a@x.com>"#,
                    r#"Bo"b (c, d) <b@x.com>"#,
                    "c@y.com",
                ],
            ),
        ] {
            assert_eq!(split_addresses(list), parts, "{list}");
        }
    }

    #[test]
    fn split_addresses_empty() {
        let r = split_addresses("");
        assert!(r.is_empty());
    }

    #[test]
    fn split_addresses_whitespace_only() {
        let r = split_addresses("   ");
        assert!(r.is_empty());
    }

    // -----------------------------------------------------------------------
    // normalize_address_for_smtp
    // -----------------------------------------------------------------------

    #[test]
    fn normalize_leaves_already_quoted_name_untouched() {
        let raw = "\"Doe, Jane\" <jane@x.com>";
        assert_eq!(normalize_address_for_smtp(raw), raw);
    }

    #[test]
    fn normalize_leaves_atext_only_name_untouched() {
        let raw = "Alice Smith <alice@x.com>";
        assert_eq!(normalize_address_for_smtp(raw), raw);
    }

    #[test]
    fn normalize_leaves_bare_address_untouched() {
        assert_eq!(normalize_address_for_smtp("bob@x.com"), "bob@x.com");
    }

    // -----------------------------------------------------------------------
    // format_recipient (Contacts view seed sites, #0033)
    // -----------------------------------------------------------------------

    #[test]
    fn format_recipient_plain_name_passthrough() {
        assert_eq!(
            format_recipient("Alice Smith", "alice@x.com"),
            "Alice Smith <alice@x.com>"
        );
    }

    #[test]
    fn format_recipient_quotes_comma_name() {
        assert_eq!(
            format_recipient("Doe, John", "john@x.com"),
            "\"Doe, John\" <john@x.com>"
        );
    }

    #[test]
    fn format_recipient_escapes_quote_and_backslash() {
        assert_eq!(
            format_recipient("Weird \\ \"name\"", "w@x.com"),
            "\"Weird \\\\ \\\"name\\\"\" <w@x.com>"
        );
    }

    #[test]
    fn format_recipient_empty_name_is_bare_address() {
        assert_eq!(format_recipient("", "bob@x.com"), "bob@x.com");
        // Whitespace-only display name is treated as empty.
        assert_eq!(format_recipient("   ", "bob@x.com"), "bob@x.com");
    }

    /// A name that only repeats the address, in any case and padding, adds
    /// nothing to it: the recipient is the bare address, not `"a@x" <a@x>`.
    #[test]
    fn format_recipient_name_repeating_the_address_is_bare_address() {
        assert_eq!(format_recipient("bob@x.com", "bob@x.com"), "bob@x.com");
        assert_eq!(format_recipient(" Bob@X.com ", "bob@x.com"), "bob@x.com");
        assert_eq!(
            format_recipient("bob@x.com", "alice@x.com"),
            "\"bob@x.com\" <alice@x.com>"
        );
    }

    /// The store's mailbox quotes every name holding ASCII syntax, never one
    /// that is only non-ASCII, and keeps no control character.
    #[test]
    fn stored_mailbox_quotes_a_name_holding_syntax_only() {
        for (name, address, stored) in [
            ("Jürgen Müller", "j@x.com", "Jürgen Müller <j@x.com>"),
            ("(", "x@y.com", r#""(" <x@y.com>"#),
            (r#"""#, "x@y.com", r#""\"" <x@y.com>"#),
            (r"CORP\robin", "r@x.com", r#""CORP\\robin" <r@x.com>"#),
            (
                "Bob\r\n <b@y.com>",
                "a@x.com",
                r#""Bob   <b@y.com>" <a@x.com>"#,
            ),
            ("", "a@x.com", "a@x.com"),
            ("\t", "a@x.com", "a@x.com"),
            ("A@X.com", "a@x.com", "a@x.com"),
        ] {
            assert_eq!(stored_mailbox(name, address), stored, "{name:?}");
        }
    }

    /// A comment written back closes where it should: its own parentheses
    /// and backslashes escaped, its line breaks turned to spaces.
    #[test]
    fn stored_comment_escapes_what_would_close_it() {
        assert_eq!(stored_comment("Cron Dæmon"), "Cron Dæmon");
        assert_eq!(stored_comment(r" ) <a@x> (\ "), r"\) <a@x> \(\\");
        assert_eq!(stored_comment("a\r\nb"), "a  b");
    }
}
