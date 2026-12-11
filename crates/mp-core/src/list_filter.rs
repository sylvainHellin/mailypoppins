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
/// form built only when the ones before it did not match, the names borrowed
/// from the fields where they can be, the date's parse last and only when
/// the needle could be in it ([`date_can_hold`]).
pub fn row_matches(
    subject: &str,
    from: &str,
    to: &str,
    date_display: &str,
    needle_lower: &str,
) -> bool {
    contains(shown_subject(subject), needle_lower)
        || contains(
            &crate::parse::sender_display_name_borrowed(from),
            needle_lower,
        )
        || crate::addresses::first_address(to).map_or(needle_lower.is_empty(), |first| {
            contains(
                &crate::parse::sender_display_name_borrowed(first),
                needle_lower,
            )
        })
        || (date_can_hold(needle_lower) && contains(&shown_date(date_display), needle_lower))
}

/// Whether `needle_lower` could be in a [`shown_date`]: that is empty or
/// chrono's `%Y-%m-%d`, digits and `-`, with a `+` before a year past 9999,
/// so a needle holding any other character is in none and the date's parse
/// can be skipped. The empty needle is in every text.
fn date_can_hold(needle_lower: &str) -> bool {
    needle_lower
        .bytes()
        .all(|b| b.is_ascii_digit() || b == b'-' || b == b'+')
}

/// Whether `haystack`, lowercased, contains `needle_lower`. An ASCII
/// haystack lowercases byte for byte to ASCII, so it is searched in place:
/// a needle holding any other character is in none of it, and an ASCII one
/// is compared with each window lowercased. Any other haystack is lowercased
/// whole, Unicode's lowercase being able to change a text's length and to
/// depend on context (a final `Σ`).
fn contains(haystack: &str, needle_lower: &str) -> bool {
    if !haystack.is_ascii() {
        return haystack.to_lowercase().contains(needle_lower);
    }
    let (haystack, needle) = (haystack.as_bytes(), needle_lower.as_bytes());
    needle.is_empty()
        || (needle_lower.is_ascii()
            && haystack.windows(needle.len()).any(|window| {
                window
                    .iter()
                    .zip(needle)
                    .all(|(h, n)| h.to_ascii_lowercase() == *n)
            }))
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

    /// The rule as it is defined: every shown form built whole, lowercased
    /// whole and searched. [`row_matches`] must keep exactly the rows this
    /// keeps.
    fn reference_row_matches(
        subject: &str,
        from: &str,
        to: &str,
        date_display: &str,
        needle_lower: &str,
    ) -> bool {
        let contains = |haystack: &str| haystack.to_lowercase().contains(needle_lower);
        contains(shown_subject(subject))
            || contains(&shown_sender(from))
            || contains(&shown_recipient(to))
            || contains(&shown_date(date_display))
    }

    /// A fixed-seed generator (Knuth's MMIX LCG), so the differential test
    /// draws the same rows on every run and needs no dependency.
    struct Draw(u64);

    impl Draw {
        fn next(&mut self) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (self.0 >> 33) as usize
        }

        fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
            from[self.next() % from.len()]
        }

        /// A piece of `text` between two char boundaries, at most 6 chars.
        fn slice(&mut self, text: &str) -> String {
            let chars: Vec<char> = text.chars().collect();
            if chars.is_empty() {
                return String::new();
            }
            let start = self.next() % chars.len();
            let len = 1 + self.next() % 6;
            chars[start..(start + len).min(chars.len())]
                .iter()
                .collect()
        }

        fn mailbox(&mut self) -> String {
            const NAMES: &[&str] = &[
                "Ada",
                "Ada Lovelace",
                "\"Doe, Jane\"",
                "\"ACME \\\"Billing\\\"\"",
                "Élodie Müller",
                "Μαρία ΘΕΟΣ",
                "İnci",
                "\"a@x.example\"",
                "",
                "  ",
                "Bob (Team, B)",
                "\"Unclosed",
                "Team:",
                "ẞtraße",
                "\"<odd>; x\"",
                "Al\\ice",
                "Zoë)",
                "ADA",
                "\"a\\\" <b@x>\"",
            ];
            const ADDRESSES: &[&str] = &[
                "ada@x.example",
                "ADA@X.EXAMPLE",
                "jane@y.example",
                "\"john doe\"@z.example",
                "",
                " ",
                "bad",
                "a@b@c",
                "élodie@exemple.fr",
                "Ada",
                "\"x>y\"@z.example",
            ];
            let name = self.pick(NAMES);
            let address = self.pick(ADDRESSES);
            match self.next() % 10 {
                0 => address.to_string(),
                1 => format!("<{address}>"),
                2 => name.to_string(),
                3 => format!("{name} <{address}"),
                4 => format!("{address} (comment, \"x)"),
                5 => format!("(c) {name} <{address}>"),
                6 => format!("{name} <{address}> <{}>", self.pick(ADDRESSES)),
                7 => format!("{} <{address}>", address.to_uppercase()),
                _ => format!("{name} <{address}>"),
            }
        }

        fn mailboxes(&mut self) -> String {
            match self.next() % 7 {
                0 => String::new(),
                1 => "undisclosed-recipients:;".to_string(),
                2 => format!("Team: {}, {};", self.mailbox(), self.mailbox()),
                3 => format!("{}; {}", self.mailbox(), self.mailbox()),
                4 => format!(", {},, {}", self.mailbox(), self.mailbox()),
                5 => format!("{}, {}, {}", self.mailbox(), self.mailbox(), self.mailbox()),
                _ => self.mailbox(),
            }
        }
    }

    /// The fast [`row_matches`] keeps exactly what [`reference_row_matches`]
    /// keeps, over a few thousand drawn rows and needles: quoted, commented
    /// and non-ASCII names, groups, malformed and empty fields, needles with
    /// spaces, date characters and letters whose lowercase changes length.
    #[test]
    fn window_filter_fast_rule_agrees_with_the_reference() {
        const SUBJECTS: &[&str] = &[
            "Invoice March",
            "weekly REPORT",
            "Θέμα ΘΕΟΣ",
            "",
            "re: x",
            "Straße",
            "İstanbul",
            "2024-12-31 call",
            "(no subject)",
            "  spaced  out ",
        ];
        const DATES: &[&str] = &[
            "Tue, 31 Dec 2024 23:30:00 -0500",
            "Mon, 1 Jan 2024 00:30:00 +0200",
            "",
            "not a date",
            "Sat, 29 Feb 2025 10:00:00 +0000",
            "1 Jan 2024 10:00 GMT",
            "Wed, 02 Oct 2002 08:00:00 EST",
            "Fri, 13 Mar 2026 25:00:00 +0000",
            "1 Jan 99999 00:00:00 GMT",
        ];
        const NEEDLES: &[&str] = &[
            "",
            " ",
            "a",
            "ada",
            "ADA L",
            "doe, j",
            "\"",
            ",",
            ";",
            "<",
            ">",
            "@",
            "(",
            ")",
            "\\",
            "team",
            "x.example",
            "élodie",
            "ÉLO",
            "μαρία",
            "θεος",
            "ς",
            "σ",
            "İ",
            "i̇",
            "ß",
            "ss",
            "ẞ",
            "straße",
            "istanbul",
            "no subject",
            "(no",
            "2024",
            "2024-12",
            "2024-12-31",
            "2025-01-01",
            "2023-12-31",
            "-",
            "+",
            "0",
            "12-3",
            "1-0",
            "02",
            "zqxv",
            "bad",
            "undisclosed",
            "billing\"",
            "john doe",
            "+9",
            "x>y",
        ];
        let mut draw = Draw(0x0D3C);
        let (mut hits, mut tests) = (0, 0);
        for _ in 0..3000 {
            let subject = draw.pick(SUBJECTS);
            let from = draw.mailboxes();
            let to = draw.mailboxes();
            let date = draw.pick(DATES);
            for field in [from.as_str(), to.as_str()] {
                assert_eq!(
                    crate::parse::sender_display_name_borrowed(field),
                    shown_sender(field),
                    "{field:?}"
                );
                assert_eq!(
                    crate::addresses::first_address(field),
                    crate::addresses::split_addresses(field)
                        .first()
                        .map(String::as_str),
                    "{field:?}"
                );
            }
            let mut texts: Vec<String> = (0..8).map(|_| draw.pick(NEEDLES).to_string()).collect();
            for field in [subject, from.as_str(), to.as_str(), date] {
                let piece = draw.slice(field);
                texts.push(piece.to_uppercase());
                texts.push(piece);
            }
            for text in texts {
                let needle = needle(&text);
                let expected = reference_row_matches(subject, &from, &to, date, &needle);
                assert_eq!(
                    row_matches(subject, &from, &to, date, &needle),
                    expected,
                    "{subject:?} / {from:?} / {to:?} / {date:?} on {text:?}"
                );
                hits += usize::from(expected);
                tests += 1;
            }
        }
        assert!(
            hits > tests / 10 && hits < tests * 9 / 10,
            "{hits} of {tests}"
        );
    }

    /// One fixed row for each branch of the fast rule that a slip could
    /// break unseen: a `+` in a date past year 9999, two `<...>` in one
    /// mailbox, a name repeating its address in another case, an escaped
    /// quote inside the quoted name (the second such row holds an even
    /// number of `"`, so it reaches the byte scan), and a `>` inside a
    /// quoted local part (the second such row has no name, so its address
    /// is shown).
    /// Each field is asserted as sender and as recipient, against the given
    /// needle and every piece of up to four chars of its shown forms.
    #[test]
    fn window_filter_fast_rule_agrees_on_the_branch_edges() {
        const DATE: &str = "Tue, 31 Dec 2024 23:30:00 -0500";
        const ROWS: &[(&str, &str, &str)] = &[
            ("Ada <ada@x.example>", "1 Jan 99999 00:00:00 GMT", "+9"),
            ("A <a@x> <b@y>", DATE, "b@y"),
            ("ADA <Ada>", DATE, "ada"),
            ("\"a\\\" <b@x>\" <c@y>", DATE, "c@y"),
            ("\"x\\\" <b@y> \\\"z\"", DATE, "z"),
            ("N <\"x>y\"@z>", DATE, "x>y"),
            ("<\"x>y\"@z>", DATE, "x>y"),
        ];
        let pieces = |text: &str| -> Vec<String> {
            let chars: Vec<char> = text.chars().collect();
            let mut out = Vec::new();
            for start in 0..chars.len() {
                for end in start + 1..=(start + 4).min(chars.len()) {
                    let piece: String = chars[start..end].iter().collect();
                    out.push(piece.to_uppercase());
                    out.push(piece);
                }
            }
            out
        };
        for &(field, date, given) in ROWS {
            assert_eq!(
                crate::parse::sender_display_name_borrowed(field),
                shown_sender(field),
                "{field:?}"
            );
            assert_eq!(
                crate::addresses::first_address(field),
                crate::addresses::split_addresses(field)
                    .first()
                    .map(String::as_str),
                "{field:?}"
            );
            let mut texts = vec![given.to_string()];
            for shown in [
                shown_sender(field),
                shown_recipient(field),
                shown_date(date),
            ] {
                texts.extend(pieces(&shown));
            }
            for (from, to) in [(field, ""), ("", field)] {
                for text in &texts {
                    let needle = needle(text);
                    assert_eq!(
                        row_matches("", from, to, date, &needle),
                        reference_row_matches("", from, to, date, &needle),
                        "{from:?} / {to:?} / {date:?} on {text:?}"
                    );
                }
            }
        }
    }
}
