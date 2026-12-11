//! The in-list filter: which rows of a mailbox list a typed text keeps.
//!
//! One rule for every client (the windowed-lists design, open question 3):
//! the TUI's, which matches the texts a list row shows, the subject, the
//! sender's name, the first recipient's name and the date, plus a
//! conversation's participants. The contact a list draws is the sender or
//! the first recipient, by mailbox kind, and both are matched whatever the
//! kind, so the rule needs no mailbox kind.
//!
//! A row matches when one of its texts, lowercased with Rust's Unicode rules,
//! contains the needle, which is the typed text lowercased the same way
//! ([`needle`]). The texts are the shown forms of the stored fields
//! ([`ShownText`]), not the fields: the daemon holds `Ada <ada@x>` and a raw
//! `Date:` header where the TUI shows `Ada` and `2024-01-01`, so a filter run
//! on the stored fields would keep rows the TUI's would not, and miss a
//! typed date.

use std::path::Path;

/// What an empty subject is shown as, and matched as.
pub const NO_SUBJECT: &str = "(no subject)";

/// The texts of one list row a filter tests, in their shown forms.
#[derive(Clone, Copy, Debug)]
pub struct ListText<'a> {
    /// The subject, [`NO_SUBJECT`] for an empty one.
    pub subject: &'a str,
    /// The sender as the list shows it ([`shown_sender`]).
    pub from: &'a str,
    /// The first recipient as the list shows it ([`shown_recipient`]).
    pub to: &'a str,
    /// The date as the list shows it ([`shown_date`]).
    pub date: &'a str,
    /// A conversation's participants as the list shows them, empty for a
    /// message row.
    pub participants: &'a [String],
}

/// The needle a typed text is matched as: the text lowercased.
pub fn needle(text: &str) -> String {
    text.to_lowercase()
}

/// Whether `text` matches `needle_lower`, a [`needle`].
pub fn text_matches(text: &ListText<'_>, needle_lower: &str) -> bool {
    text.participants.iter().any(|p| contains(p, needle_lower))
        || contains(text.subject, needle_lower)
        || contains(text.from, needle_lower)
        || contains(text.to, needle_lower)
        || contains(text.date, needle_lower)
}

/// Whether a stored row, its fields as `message.list` spells them, matches
/// `needle_lower`: [`text_matches`] on the row's [`ShownText`], each shown
/// form built only when the ones before it did not match, the date's parse
/// last.
pub fn row_matches(
    subject: &str,
    from: &str,
    to: &str,
    date_display: &str,
    needle_lower: &str,
) -> bool {
    contains(shown_subject(subject), needle_lower)
        || contains(&shown_sender(from), needle_lower)
        || contains(&shown_recipient(to), needle_lower)
        || contains(&shown_date(date_display), needle_lower)
}

/// Whether `haystack`, lowercased, contains `needle_lower`.
fn contains(haystack: &str, needle_lower: &str) -> bool {
    haystack.to_lowercase().contains(needle_lower)
}

/// The shown forms of a stored row's texts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShownText {
    pub subject: String,
    pub from: String,
    pub to: String,
    pub date: String,
}

impl ShownText {
    /// The shown forms of the fields `message.list` spells.
    pub fn of_row(subject: &str, from: &str, to: &str, date_display: &str) -> ShownText {
        ShownText {
            subject: shown_subject(subject).to_string(),
            from: shown_sender(from),
            to: shown_recipient(to),
            date: shown_date(date_display),
        }
    }

    /// These texts as a message row's [`ListText`].
    pub fn text(&self) -> ListText<'_> {
        ListText {
            subject: &self.subject,
            from: &self.from,
            to: &self.to,
            date: &self.date,
            participants: &[],
        }
    }
}

/// A subject as the list shows it.
pub fn shown_subject(subject: &str) -> &str {
    if subject.is_empty() {
        NO_SUBJECT
    } else {
        subject
    }
}

/// A `From` as the list shows it: the display name, else the address.
pub fn shown_sender(from: &str) -> String {
    crate::parse::sender_display_name(from)
}

/// A `To` list as the list shows it: the first recipient, as
/// [`shown_sender`] shows a sender; empty for an empty list.
pub fn shown_recipient(to: &str) -> String {
    crate::addresses::split_addresses(to)
        .first()
        .map(|first| shown_sender(first))
        .unwrap_or_default()
}

/// A stored `date_display` (the `Date:` header) as the list shows it, by
/// [`crate::parse::resolve_date`]: the sender's local day, `YYYY-MM-DD`,
/// empty when it does not parse.
pub fn shown_date(date_display: &str) -> String {
    let date = Some(date_display.to_string()).filter(|d| !d.is_empty());
    crate::parse::resolve_date(&date, &None, Path::new("")).0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text<'a>(subject: &'a str, from: &'a str, to: &'a str) -> ListText<'a> {
        ListText {
            subject,
            from,
            to,
            date: "2026-07-01",
            participants: &[],
        }
    }

    /// Moved from the TUI (`filter_matches_subject_case_insensitively`).
    #[test]
    fn window_filter_matches_the_subject_case_insensitively() {
        let needle = needle("INVOICE");
        assert!(text_matches(&text("Invoice March", "Alice", "me"), &needle));
        assert!(!text_matches(
            &text("Weekly report", "Alice", "me"),
            &needle
        ));
    }

    /// Moved from the TUI (`filter_matches_contact_field`): the sender a
    /// received mailbox shows.
    #[test]
    fn window_filter_matches_the_sender() {
        let needle = needle("alice");
        assert!(text_matches(&text("Weekly report", "Alice", "me"), &needle));
        assert!(!text_matches(
            &text("Holiday plans", "Carol", "me"),
            &needle
        ));
    }

    /// Moved from the TUI (`filter_matches_the_sender_even_when_the_recipient_is_shown`,
    /// #0088): a Sent mailbox shows the recipient, yet the sender matches,
    /// and the recipient matches in a received mailbox.
    #[test]
    fn window_filter_matches_sender_and_recipient_whatever_the_mailbox_shows() {
        let row = text(
            "Quarterly numbers",
            "cfo@acme.example",
            "board@acme.example",
        );
        assert!(text_matches(&row, &needle("cfo")));
        assert!(text_matches(&row, &needle("BOARD")));
        assert!(!text_matches(&row, &needle("ceo")));
    }

    #[test]
    fn window_filter_matches_the_shown_date_and_participants() {
        let participants = vec!["Dora".to_string()];
        let row = ListText {
            participants: &participants,
            ..text("Lunch", "Bob", "me")
        };
        assert!(text_matches(&row, &needle("2026-07")));
        assert!(text_matches(&row, &needle("dORA")));
        assert!(!text_matches(&row, &needle("2026-08")));
    }

    /// Lowercasing is Unicode's, not ASCII's, and context-sensitive for a
    /// Greek capital sigma: `ΘΕΟΣ` lowers to `θεος` (final ς), which is not
    /// in `θεοσφανια`, while `ΘΕΟΣΦ` lowers to `θεοσφ`, which is.
    #[test]
    fn window_filter_folds_case_with_unicode_rules() {
        let row = text("θεοσφανια", "Dora", "me");
        assert!(!text_matches(&row, &needle("ΘΕΟΣ")));
        assert!(text_matches(&row, &needle("ΘΕΟΣΦ")));
        assert!(text_matches(&text("Ärger", "x", "y"), &needle("äRGER")));
        assert!(text_matches(&text("x", "ÉLODIE", "y"), &needle("élodie")));
    }

    #[test]
    fn window_filter_empty_needle_matches_every_row() {
        assert!(text_matches(&text("", "", ""), &needle("")));
    }

    /// The shown forms are the TUI's: the display name rather than the
    /// address, the first recipient only, `(no subject)`, the local day.
    #[test]
    fn window_filter_shows_stored_fields_as_the_list_does() {
        let shown = ShownText::of_row(
            "",
            "\"Doe, Jane\" <jane@x.example>",
            "Bob <bob@y.example>, Carol <carol@z.example>",
            "Tue, 31 Dec 2024 23:30:00 -0500",
        );
        assert_eq!(
            shown,
            ShownText {
                subject: NO_SUBJECT.to_string(),
                from: "Doe, Jane".to_string(),
                to: "Bob".to_string(),
                date: "2024-12-31".to_string(),
            }
        );
        assert_eq!(shown_sender("<bare@x.example>"), "bare@x.example");
        assert_eq!(shown_recipient(""), "");
        assert_eq!(shown_date("not a date"), "");
        assert_eq!(shown_date(""), "");
    }

    /// A stored row matches on what the list shows, not on what it stores:
    /// an address behind a display name, a second recipient and the raw
    /// header's words do not match; the shown day and `(no subject)` do.
    #[test]
    fn window_filter_matches_a_stored_row_on_its_shown_text() {
        let matches = |needle_text: &str| {
            row_matches(
                "",
                "Jane <jane@x.example>",
                "Bob <bob@y.example>, Carol <carol@z.example>",
                "Tue, 31 Dec 2024 23:30:00 -0500",
                &needle(needle_text),
            )
        };
        for hit in ["jane", "bob", "2024-12-31", "no subj"] {
            assert!(matches(hit), "{hit}");
        }
        for miss in ["x.example", "carol", "dec", "2025-01-01"] {
            assert!(!matches(miss), "{miss}");
        }
    }
}
