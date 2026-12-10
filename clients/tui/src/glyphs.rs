//! Every glyph the TUI draws besides frame lines, each with the plain form a
//! terminal without a Nerd Font can show instead (PERSO-429).
//!
//! The renderers draw [`Glyph::rich`] today; the plain forms are the cards
//! design's fallbacks (`.sync/tui-redesign/designs/cards/NOTES.md`,
//! "Glyphs"), where a later switch picks them. A glyph with no plain form
//! (`None`) is dropped there, because the label beside it stands alone.

/// One glyph and its plain fallback.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyph {
    /// What is drawn: a Nerd Font icon or a plain Unicode glyph.
    pub rich: &'static str,
    /// What a font without Nerd icons draws instead, never wider than
    /// `rich`; `None` where the label beside the glyph stands alone.
    pub plain: Option<&'static str>,
}

impl Glyph {
    /// A Nerd Font icon with a plain fallback.
    const fn nerd(rich: &'static str, plain: &'static str) -> Self {
        Self {
            rich,
            plain: Some(plain),
        }
    }

    /// A Nerd Font icon dropped where Nerd icons are not drawn.
    const fn nerd_only(rich: &'static str) -> Self {
        Self { rich, plain: None }
    }

    /// A Unicode glyph every terminal font has, its own fallback.
    const fn unicode(rich: &'static str) -> Self {
        Self {
            rich,
            plain: Some(rich),
        }
    }
}

// Message state, in the list, the conversation overlay and the headers.

/// A message the server has not marked `\Seen`.
pub const UNREAD: Glyph = Glyph::nerd("\u{f444}", "\u{25CF}");
/// A reply to this message has gone out (#TKT-0051).
pub const ANSWERED: Glyph = Glyph::nerd("\u{f045a}", "\u{21A9}");
/// This message has been forwarded (#TKT-0051).
pub const FORWARDED: Glyph = Glyph::nerd("\u{f028d}", "\u{2192}");
/// The message carries an iMIP invite (`event:` frontmatter); also the
/// title of the invitation box in the preview.
pub const INVITE: Glyph = Glyph::nerd("\u{f00ed}", "\u{25C7}");
/// A starred message (`\Flagged`, #0007).
pub const FLAG: Glyph = Glyph::nerd("\u{f024}", "\u{2691}");
/// The message has attachments (#0096).
pub const ATTACHMENT: Glyph = Glyph::nerd("\u{f0c6}", "+");
/// A draft answers or forwards this conversation (#0142).
pub const DRAFTS: Glyph = Glyph::nerd_only("\u{f03eb}");
/// A draft the index could not parse (#0080).
pub const PARSE_SKIP: Glyph = Glyph::nerd("\u{f071}", "!");

// The row's agent note (PERSO-315): open, handed to the agent, closed.

pub const NOTE_OPEN: Glyph = Glyph::nerd("\u{f249}", "\u{25A1}");
pub const NOTE_HANDED_OFF: Glyph = Glyph::nerd("\u{f1d8}", "\u{25B7}");
pub const NOTE_DONE: Glyph = Glyph::nerd("\u{f14a}", "\u{25A3}");

// Sync state: a mirrored draft's copy on the server (#0143), and the sync
// pill of the cards status line.

pub const SYNC_DONE: Glyph = Glyph::nerd("\u{f0c2}", "\u{2713}");
pub const SYNC_PENDING: Glyph = Glyph::nerd("\u{f0ee}", "\u{2026}");
/// The draft and the server both changed.
pub const SYNC_CONFLICT: Glyph = Glyph::nerd("\u{f126}", "\u{2260}");
pub const SYNC_FAILED: Glyph = Glyph::nerd("\u{f0e7}", "!");

// Check boxes: the list's selection column and the calendars card, and the
// save picker's rows.

/// A selected row of the list; a shown calendar in the cards design.
pub const CHECKBOX_CHECKED_OUTLINE: Glyph = Glyph::nerd("\u{f0134}", "\u{2611}");
/// A checked row of the save picker.
pub const CHECKBOX_CHECKED: Glyph = Glyph::nerd("\u{f0132}", "\u{2611}");
/// An unselected row of the list or the save picker.
pub const CHECKBOX_BLANK: Glyph = Glyph::nerd("\u{f0131}", "\u{2610}");

// Mailboxes in the sidebar: the folder name stands alone without them.

pub const MAILBOX_INBOX: Glyph = Glyph::nerd_only("\u{f0172}");
pub const MAILBOX_SENT: Glyph = Glyph::nerd_only("\u{f046b}");
pub const MAILBOX_ARCHIVE: Glyph = Glyph::nerd_only("\u{f013c}");
pub const MAILBOX_TRASH: Glyph = Glyph::nerd_only("\u{f0a7a}");
pub const MAILBOX_JUNK: Glyph = Glyph::nerd_only("\u{f0029}");
/// A folder synced for its status only.
pub const MAILBOX_STATUS_ONLY: Glyph = Glyph::nerd_only("\u{f0315}");
/// Any other folder.
pub const MAILBOX_OTHER: Glyph = Glyph::nerd_only("\u{f0247}");
/// A directory in the save picker.
pub const DIRECTORY: Glyph = Glyph::nerd_only("\u{f024b}");

// Recipient suggestions in compose, by how well the address is known.

/// A contact the user has written to.
pub const RECIPIENT_KNOWN: Glyph = Glyph::nerd_only("\u{f0012}");
/// A contact the user has only received mail from.
pub const RECIPIENT_SEEN: Glyph = Glyph::nerd_only("\u{f0016}");
/// An address with no history.
pub const RECIPIENT_ADDRESS: Glyph = Glyph::nerd_only("\u{f01f0}");

// The top line of the cards design: the view pills and the account.

pub const VIEW_MAIL: Glyph = Glyph::nerd_only("\u{f01f0}");
pub const VIEW_CONTACTS: Glyph = Glyph::nerd_only("\u{f0016}");
pub const VIEW_CALENDAR: Glyph = Glyph::nerd_only("\u{f00ed}");
/// Before the active account's name.
pub const ACCOUNT: Glyph = Glyph::nerd_only("\u{f0012}");

// The cards design's chrome and marks.

/// The rounded caps of a pill; the plain pill is padded with a space.
pub const PILL_LEFT: Glyph = Glyph::nerd("\u{e0b6}", " ");
pub const PILL_RIGHT: Glyph = Glyph::nerd("\u{e0b4}", " ");
/// Accepted, done; `v` for a font without it.
pub const CHECK: Glyph = Glyph {
    rich: "\u{2713}",
    plain: Some("v"),
};
/// Declined, removed; `x` for a font without it.
pub const CROSS: Glyph = Glyph {
    rich: "\u{2715}",
    plain: Some("x"),
};
/// The left edge of the cursor row.
pub const CURSOR_BAR: Glyph = Glyph::unicode("\u{258E}");
/// The left edge of a tentative event.
pub const TENTATIVE_EDGE: Glyph = Glyph::unicode("\u{254F}");
/// A folded quote or section.
pub const FOLDED: Glyph = Glyph::unicode("\u{25B8}");
/// An open section.
pub const UNFOLDED: Glyph = Glyph::unicode("\u{25BE}");
/// The head of the now line.
pub const NOW: Glyph = Glyph::unicode("\u{25CF}");
pub const SEPARATOR: Glyph = Glyph::unicode("\u{B7}");
/// An event that runs past the last row of the week grid.
pub const RUNS_ON: Glyph = Glyph::unicode("\u{2193}");
/// The waiting calendar reminders of the status line (PERSO-255).
pub const REMINDER: Glyph = Glyph::unicode("\u{25F7}");

/// Every glyph by name, for the tests and the plain-glyph switch.
pub const ALL: &[(&str, Glyph)] = &[
    ("UNREAD", UNREAD),
    ("ANSWERED", ANSWERED),
    ("FORWARDED", FORWARDED),
    ("INVITE", INVITE),
    ("FLAG", FLAG),
    ("ATTACHMENT", ATTACHMENT),
    ("DRAFTS", DRAFTS),
    ("PARSE_SKIP", PARSE_SKIP),
    ("NOTE_OPEN", NOTE_OPEN),
    ("NOTE_HANDED_OFF", NOTE_HANDED_OFF),
    ("NOTE_DONE", NOTE_DONE),
    ("SYNC_DONE", SYNC_DONE),
    ("SYNC_PENDING", SYNC_PENDING),
    ("SYNC_CONFLICT", SYNC_CONFLICT),
    ("SYNC_FAILED", SYNC_FAILED),
    ("CHECKBOX_CHECKED_OUTLINE", CHECKBOX_CHECKED_OUTLINE),
    ("CHECKBOX_CHECKED", CHECKBOX_CHECKED),
    ("CHECKBOX_BLANK", CHECKBOX_BLANK),
    ("MAILBOX_INBOX", MAILBOX_INBOX),
    ("MAILBOX_SENT", MAILBOX_SENT),
    ("MAILBOX_ARCHIVE", MAILBOX_ARCHIVE),
    ("MAILBOX_TRASH", MAILBOX_TRASH),
    ("MAILBOX_JUNK", MAILBOX_JUNK),
    ("MAILBOX_STATUS_ONLY", MAILBOX_STATUS_ONLY),
    ("MAILBOX_OTHER", MAILBOX_OTHER),
    ("DIRECTORY", DIRECTORY),
    ("RECIPIENT_KNOWN", RECIPIENT_KNOWN),
    ("RECIPIENT_SEEN", RECIPIENT_SEEN),
    ("RECIPIENT_ADDRESS", RECIPIENT_ADDRESS),
    ("VIEW_MAIL", VIEW_MAIL),
    ("VIEW_CONTACTS", VIEW_CONTACTS),
    ("VIEW_CALENDAR", VIEW_CALENDAR),
    ("ACCOUNT", ACCOUNT),
    ("PILL_LEFT", PILL_LEFT),
    ("PILL_RIGHT", PILL_RIGHT),
    ("CHECK", CHECK),
    ("CROSS", CROSS),
    ("CURSOR_BAR", CURSOR_BAR),
    ("TENTATIVE_EDGE", TENTATIVE_EDGE),
    ("FOLDED", FOLDED),
    ("UNFOLDED", UNFOLDED),
    ("NOW", NOW),
    ("SEPARATOR", SEPARATOR),
    ("RUNS_ON", RUNS_ON),
    ("REMINDER", REMINDER),
];

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    /// A Nerd Font icon: a code point in a private use area.
    fn is_private_use(c: char) -> bool {
        matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
    }

    /// Every glyph has a plain fallback a font without Nerd icons can draw,
    /// or is marked as having none; a Unicode glyph that needs no fallback
    /// names itself as its plain form, or an ASCII stand-in.
    #[test]
    fn every_glyph_has_a_drawable_fallback_or_none() {
        let mut failures = Vec::new();
        for (name, glyph) in ALL {
            let nerd = glyph.rich.chars().any(is_private_use);
            match glyph.plain {
                Some("") => failures.push(format!("{name}: empty fallback")),
                Some(plain) if plain.chars().any(is_private_use) => {
                    failures.push(format!("{name}: fallback {plain:?} is a Nerd icon"))
                }
                Some(plain) if !nerd && plain != glyph.rich && !plain.is_ascii() => {
                    failures.push(format!("{name}: a Unicode glyph falls back to {plain:?}"))
                }
                None if !nerd => failures.push(format!("{name}: a Unicode glyph marked as none")),
                _ => {}
            }
        }
        assert!(!ALL.is_empty());
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// No fallback takes more cells than its glyph, so switching to plain
    /// glyphs never pushes a column out of line.
    #[test]
    fn no_fallback_is_wider_than_its_glyph() {
        let mut failures = Vec::new();
        for (name, glyph) in ALL {
            if let Some(plain) = glyph.plain {
                let (rich, plain_w) = (glyph.rich.width(), plain.width());
                if plain_w > rich {
                    failures.push(format!(
                        "{name}: {plain:?} is {plain_w} cells, the glyph {rich}"
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The fallbacks the cards design gives (its NOTES.md, "Glyphs"),
    /// written out from there: `None` where it says the label stands alone.
    #[test]
    fn the_fallbacks_are_the_designs() {
        let expected: &[(&str, Option<&str>)] = &[
            ("UNREAD", Some("\u{25CF}")),
            ("ANSWERED", Some("\u{21A9}")),
            ("FORWARDED", Some("\u{2192}")),
            ("INVITE", Some("\u{25C7}")),
            ("FLAG", Some("\u{2691}")),
            ("ATTACHMENT", Some("+")),
            ("NOTE_OPEN", Some("\u{25A1}")),
            ("NOTE_HANDED_OFF", Some("\u{25B7}")),
            ("NOTE_DONE", Some("\u{25A3}")),
            ("SYNC_DONE", Some("\u{2713}")),
            ("SYNC_PENDING", Some("\u{2026}")),
            ("SYNC_FAILED", Some("!")),
            ("CHECKBOX_CHECKED_OUTLINE", Some("\u{2611}")),
            ("MAILBOX_INBOX", None),
            ("DRAFTS", None),
            ("MAILBOX_SENT", None),
            ("RECIPIENT_KNOWN", None),
            ("RECIPIENT_SEEN", None),
            ("RECIPIENT_ADDRESS", None),
            ("ACCOUNT", None),
            ("PILL_LEFT", Some(" ")),
            ("PILL_RIGHT", Some(" ")),
            ("CHECK", Some("v")),
            ("CROSS", Some("x")),
            ("CURSOR_BAR", Some("\u{258E}")),
            ("TENTATIVE_EDGE", Some("\u{254F}")),
            ("FOLDED", Some("\u{25B8}")),
            ("UNFOLDED", Some("\u{25BE}")),
            ("NOW", Some("\u{25CF}")),
            ("SEPARATOR", Some("\u{B7}")),
            ("RUNS_ON", Some("\u{2193}")),
        ];
        let mut failures = Vec::new();
        for (name, plain) in expected {
            match ALL.iter().find(|(n, _)| n == name) {
                Some((_, glyph)) if glyph.plain != *plain => failures.push(format!(
                    "{name}: {:?}, the design has {plain:?}",
                    glyph.plain
                )),
                Some(_) => {}
                None => failures.push(format!("{name}: missing")),
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }
}
