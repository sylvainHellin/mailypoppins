//! Every glyph the TUI draws besides frame lines, each with the plain form a
//! terminal without a Nerd Font can show instead (PERSO-429).
//!
//! The renderers draw [`Glyph::get`], the form of the process-wide
//! [`GlyphSet`] that `glyphs = "plain"` in `config.toml` selects at startup
//! ([`init`]). The plain forms are the cards design's fallbacks
//! (`.sync/tui-redesign/designs/cards/NOTES.md`, "Glyphs"). A glyph with no
//! plain form (`None`) is left out there, together with the space after it,
//! because the label beside it stands alone.

use std::sync::OnceLock;

/// Which form of each glyph the TUI draws.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GlyphSet {
    /// The Nerd Font icons, the default.
    #[default]
    Nerd,
    /// The plain fallbacks, for a terminal font without Nerd icons.
    Plain,
}

/// The values `glyphs` takes in `config.toml`, the default first.
pub const GLYPH_SET_NAMES: [&str; 2] = ["nerd", "plain"];

impl GlyphSet {
    /// The set `name` selects; an empty name (the key left out) is the
    /// default, an unknown one `None`.
    pub fn by_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "" | "nerd" => Some(Self::Nerd),
            "plain" => Some(Self::Plain),
            _ => None,
        }
    }
}

static ACTIVE: OnceLock<GlyphSet> = OnceLock::new();

/// Select the process-wide glyph set by its `config.toml` name. Only the
/// first call takes effect (the TUI calls this once at startup, before the
/// first frame, beside `theme::init`). Returns a warning message when the
/// name is unknown; the Nerd Font icons are drawn instead of failing.
pub fn init(name: &str) -> Option<String> {
    match GlyphSet::by_name(name) {
        Some(set) => {
            let _ = ACTIVE.set(set);
            None
        }
        None => {
            let _ = ACTIVE.set(GlyphSet::Nerd);
            Some(format!(
                "Unknown glyphs '{}' in config.toml; using '{}'. Available: {}",
                name,
                GLYPH_SET_NAMES[0],
                GLYPH_SET_NAMES.join(", ")
            ))
        }
    }
}

/// The active glyph set: the Nerd Font icons when [`init`] was never
/// called (e.g. in tests).
pub fn active() -> GlyphSet {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(set) = test_glyphs::pinned() {
        return set;
    }
    ACTIVE.get().copied().unwrap_or_default()
}

/// A glyph set pinned on one test thread over the process-wide one, so a
/// test draws a frame with plain glyphs without touching the `OnceLock`
/// every other test reads.
#[cfg(any(test, feature = "test-support"))]
pub mod test_glyphs {
    use std::cell::Cell;

    use super::GlyphSet;

    thread_local! {
        static PINNED: Cell<Option<GlyphSet>> = const { Cell::new(None) };
    }

    /// The set pinned on this thread, `None` while nothing holds one.
    pub fn pinned() -> Option<GlyphSet> {
        PINNED.with(Cell::get)
    }

    /// Holds [`super::active`] at one set on this thread, restoring the
    /// previous pin on drop.
    pub struct PinnedGlyphs {
        previous: Option<GlyphSet>,
    }

    impl PinnedGlyphs {
        pub fn set(set: GlyphSet) -> Self {
            Self {
                previous: PINNED.with(|c| c.replace(Some(set))),
            }
        }
    }

    impl Drop for PinnedGlyphs {
        fn drop(&mut self) {
            PINNED.with(|c| c.set(self.previous));
        }
    }
}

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

    /// What the [`active`] set draws: the glyph, its plain form, or `""`
    /// for a glyph the plain set leaves out.
    pub fn get(self) -> &'static str {
        match active() {
            GlyphSet::Nerd => self.rich,
            GlyphSet::Plain => self.plain.unwrap_or(""),
        }
    }

    /// [`Self::get`] and the space after it, for a glyph before its label;
    /// nothing at all for a glyph the plain set leaves out, so the label
    /// takes its place.
    pub fn lead(self) -> String {
        match self.get() {
            "" => String::new(),
            glyph => format!("{glyph} "),
        }
    }

    /// [`Self::get`] as the one char of a glyph drawn cell by cell; a
    /// space for a glyph the plain set leaves out.
    pub fn cell(self) -> char {
        self.get().chars().next().unwrap_or(' ')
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
/// A draft approved for sending (PERSO-442).
pub const APPROVED: Glyph = Glyph::nerd("\u{f05e0}", "\u{2714}");
/// A draft being sent: its undo hold counting down, or its send under way
/// (PERSO-442).
pub const SENDING: Glyph = Glyph::nerd("\u{f1163}", "\u{BB}");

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

/// The narrow status line's pill of activity-log warnings and errors not
/// yet seen (PERSO-429); the plain form is the sidebar's alert sign.
pub const ACTIVITY_ALERT: Glyph = Glyph::nerd("\u{f071}", "\u{26A0}");

// Check boxes: the list's selection column and the calendars card, and the
// save picker's rows.

/// A selected row of the list; a shown calendar in the cards design.
pub const CHECKBOX_CHECKED_OUTLINE: Glyph = Glyph::nerd("\u{f0134}", "\u{2611}");
/// A checked row of the save picker.
pub const CHECKBOX_CHECKED: Glyph = Glyph::nerd("\u{f0132}", "\u{2611}");
/// An unselected row of the list or the save picker.
pub const CHECKBOX_BLANK: Glyph = Glyph::nerd("\u{f0131}", "\u{2610}");
/// A hidden calendar in the cards design, the round blank beside
/// [`CHECKBOX_CHECKED_OUTLINE`].
pub const CHECKBOX_BLANK_CIRCLE: Glyph = Glyph::nerd("\u{f0130}", "\u{2610}");

// Mailboxes in the sidebar: the folder name stands alone without them.

pub const MAILBOX_INBOX: Glyph = Glyph::nerd_only("\u{f0687}");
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
/// The mark between the items of one line (`Inbox · 3 unread`).
pub const SEPARATOR: Glyph = Glyph::unicode("\u{B7}");
/// An event that runs past the last row of the week grid.
pub const RUNS_ON: Glyph = Glyph::unicode("\u{2193}");
/// The waiting calendar reminders of the status line (PERSO-255).
pub const REMINDER: Glyph = Glyph::unicode("\u{25F7}");
/// An account alert in the sidebar: a rejected login, messages not downloaded.
pub const WARNING: Glyph = Glyph::unicode("\u{26A0}");
/// The default signature in the signatures overlay.
pub const DEFAULT_MARK: Glyph = Glyph::unicode("\u{2605}");
/// The chosen answer in the RSVP overlay.
pub const CHOSEN: Glyph = Glyph::unicode("\u{25B6}");
/// The open message in the thread overlay.
pub const CURRENT: Glyph = Glyph::unicode("\u{25B8}");
/// The caret at the end of a typed value: the jump-to-date prompt and the
/// overlays' input fields.
pub const INPUT_CARET: Glyph = Glyph::unicode("\u{258F}");
/// The cursor of the compose body, a multi-line editor.
pub const BLOCK_CURSOR: Glyph = Glyph::unicode("\u{2588}");
/// Text cut short.
pub const ELLIPSIS: Glyph = Glyph::unicode("\u{2026}");
/// A bullet: a list item of a message, the chosen option of a radio pair.
pub const BULLET: Glyph = Glyph::unicode("\u{2022}");
/// The account picker's mark of an account with unseen mail.
pub const UNSEEN: Glyph = Glyph::unicode("\u{25CF}");
/// The key that clears a note.
pub const BACKSPACE: Glyph = Glyph::unicode("\u{232B}");
/// The Shift of a preset's capital, which saves a note and sends it.
pub const SHIFT: Glyph = Glyph::unicode("\u{21E7}");
/// Beside a focused toggle of the search form.
pub const TOGGLE_FOCUS: Glyph = Glyph::unicode("\u{25C0}");
/// Before the command palette's query.
pub const PROMPT: Glyph = Glyph::unicode("\u{203A}");
/// Around a value the arrow keys cycle through.
pub const CHOICE_LEFT: Glyph = Glyph::unicode("\u{2039}");
pub const CHOICE_RIGHT: Glyph = Glyph::unicode("\u{203A}");

// Arrows: the arrow keys in hints, the fields hidden above or below a form,
// an event's start to its end.

pub const ARROW_UP: Glyph = Glyph::unicode("\u{2191}");
pub const ARROW_DOWN: Glyph = Glyph::unicode("\u{2193}");
pub const ARROW_UP_DOWN: Glyph = Glyph::unicode("\u{2195}");
pub const ARROW_LEFT: Glyph = Glyph::unicode("\u{2190}");
pub const ARROW_RIGHT: Glyph = Glyph::unicode("\u{2192}");

// Lines drawn inside the panels: rules, the week grid's separators, the
// branches of an expanded conversation, the bars of a quote.

/// A horizontal rule.
pub const RULE: Glyph = Glyph::unicode("\u{2500}");
/// A vertical rule: a day separator, a quote's bar.
pub const VERTICAL_RULE: Glyph = Glyph::unicode("\u{2502}");
/// A rule meeting a frame's left edge; a conversation member with another
/// below it.
pub const JOIN_LEFT: Glyph = Glyph::unicode("\u{251C}");
/// A rule meeting a frame's right edge.
pub const JOIN_RIGHT: Glyph = Glyph::unicode("\u{2524}");
/// Two rules crossing.
pub const JOIN_CROSS: Glyph = Glyph::unicode("\u{253C}");
/// The last member of an expanded conversation.
pub const TREE_LAST: Glyph = Glyph::unicode("\u{2514}");

// The availability grid of the event form, one cell per slot.

/// A busy slot: seven eighths of the cell, so the busy blocks of two rows
/// read as two rather than one tall block.
pub const AVAILABILITY_BUSY: Glyph = Glyph::unicode("\u{2587}");
pub const AVAILABILITY_TENTATIVE: Glyph = Glyph::unicode("\u{2592}");
pub const AVAILABILITY_AWAY: Glyph = Glyph::unicode("\u{2593}");
pub const AVAILABILITY_ELSEWHERE: Glyph = Glyph::unicode("\u{2591}");
/// A free cell on an hour gridline.
pub const AVAILABILITY_GRIDLINE: Glyph = Glyph::unicode("\u{258F}");
/// A slot nobody knows: off the answer's view, a row the server cannot
/// read, or a refused query.
pub const AVAILABILITY_UNKNOWN: Glyph = Glyph::unicode("\u{2571}");
/// A row still on its way.
pub const AVAILABILITY_PENDING: Glyph = Glyph::unicode("\u{2508}");
/// The slots of the event being edited.
pub const AVAILABILITY_THIS_EVENT: Glyph = Glyph::unicode("\u{2504}");
/// The slots picked for the event.
pub const AVAILABILITY_PICKED: Glyph = Glyph::unicode("\u{2501}");
/// Picked slots the edited event already holds.
pub const AVAILABILITY_PICKED_THIS_EVENT: Glyph = Glyph::unicode("\u{254D}");
/// Before a room's name.
pub const ROOM: Glyph = Glyph::unicode("\u{2302}");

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
    ("APPROVED", APPROVED),
    ("SENDING", SENDING),
    ("NOTE_OPEN", NOTE_OPEN),
    ("NOTE_HANDED_OFF", NOTE_HANDED_OFF),
    ("NOTE_DONE", NOTE_DONE),
    ("SYNC_DONE", SYNC_DONE),
    ("SYNC_PENDING", SYNC_PENDING),
    ("SYNC_CONFLICT", SYNC_CONFLICT),
    ("SYNC_FAILED", SYNC_FAILED),
    ("ACTIVITY_ALERT", ACTIVITY_ALERT),
    ("CHECKBOX_CHECKED_OUTLINE", CHECKBOX_CHECKED_OUTLINE),
    ("CHECKBOX_CHECKED", CHECKBOX_CHECKED),
    ("CHECKBOX_BLANK", CHECKBOX_BLANK),
    ("CHECKBOX_BLANK_CIRCLE", CHECKBOX_BLANK_CIRCLE),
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
    ("WARNING", WARNING),
    ("DEFAULT_MARK", DEFAULT_MARK),
    ("CHOSEN", CHOSEN),
    ("CURRENT", CURRENT),
    ("INPUT_CARET", INPUT_CARET),
    ("BLOCK_CURSOR", BLOCK_CURSOR),
    ("ELLIPSIS", ELLIPSIS),
    ("BULLET", BULLET),
    ("UNSEEN", UNSEEN),
    ("BACKSPACE", BACKSPACE),
    ("SHIFT", SHIFT),
    ("TOGGLE_FOCUS", TOGGLE_FOCUS),
    ("PROMPT", PROMPT),
    ("CHOICE_LEFT", CHOICE_LEFT),
    ("CHOICE_RIGHT", CHOICE_RIGHT),
    ("ARROW_UP", ARROW_UP),
    ("ARROW_DOWN", ARROW_DOWN),
    ("ARROW_UP_DOWN", ARROW_UP_DOWN),
    ("ARROW_LEFT", ARROW_LEFT),
    ("ARROW_RIGHT", ARROW_RIGHT),
    ("RULE", RULE),
    ("VERTICAL_RULE", VERTICAL_RULE),
    ("JOIN_LEFT", JOIN_LEFT),
    ("JOIN_RIGHT", JOIN_RIGHT),
    ("JOIN_CROSS", JOIN_CROSS),
    ("TREE_LAST", TREE_LAST),
    ("AVAILABILITY_BUSY", AVAILABILITY_BUSY),
    ("AVAILABILITY_TENTATIVE", AVAILABILITY_TENTATIVE),
    ("AVAILABILITY_AWAY", AVAILABILITY_AWAY),
    ("AVAILABILITY_ELSEWHERE", AVAILABILITY_ELSEWHERE),
    ("AVAILABILITY_GRIDLINE", AVAILABILITY_GRIDLINE),
    ("AVAILABILITY_UNKNOWN", AVAILABILITY_UNKNOWN),
    ("AVAILABILITY_PENDING", AVAILABILITY_PENDING),
    ("AVAILABILITY_THIS_EVENT", AVAILABILITY_THIS_EVENT),
    ("AVAILABILITY_PICKED", AVAILABILITY_PICKED),
    (
        "AVAILABILITY_PICKED_THIS_EVENT",
        AVAILABILITY_PICKED_THIS_EVENT,
    ),
    ("ROOM", ROOM),
];

#[cfg(test)]
mod tests {
    use super::*;
    use unicode_width::UnicodeWidthStr;

    /// `glyphs = "plain"` selects the plain set, a missing key (an empty
    /// name) the Nerd Font icons, and an unknown value falls back to them
    /// with a warning that names the value and the choices.
    #[test]
    fn the_config_name_selects_the_set() {
        assert_eq!(GlyphSet::by_name("plain"), Some(GlyphSet::Plain));
        assert_eq!(GlyphSet::by_name("nerd"), Some(GlyphSet::Nerd));
        assert_eq!(GlyphSet::by_name(""), Some(GlyphSet::Nerd));
        assert_eq!(GlyphSet::by_name("ascii"), None);
        // `init` is a `OnceLock` every test of this binary reads, so it is
        // only called with names that keep the default, and only its warning
        // is read.
        assert_eq!(init(""), None);
        assert_eq!(init("nerd"), None);
        let warning = init("ascii").expect("an unknown value warns");
        assert!(
            warning.contains("'ascii'") && warning.contains("'nerd'") && warning.contains("plain"),
            "{warning}"
        );
    }

    /// The plain set draws each glyph's fallback and leaves out one with
    /// none together with its space; the Nerd set draws the icon.
    #[test]
    fn get_and_lead_follow_the_pinned_set() {
        let _plain = test_glyphs::PinnedGlyphs::set(GlyphSet::Plain);
        assert_eq!(UNREAD.get(), "\u{25CF}");
        assert_eq!(PILL_LEFT.get(), " ");
        assert_eq!(CHECK.get(), "v");
        assert_eq!(MAILBOX_INBOX.get(), "");
        assert_eq!(ATTACHMENT.lead(), "+ ");
        assert_eq!(ACCOUNT.lead(), "");
        {
            let _nerd = test_glyphs::PinnedGlyphs::set(GlyphSet::Nerd);
            assert_eq!(MAILBOX_INBOX.get(), "\u{f0687}");
            assert_eq!(ACCOUNT.lead(), "\u{f0012} ");
        }
        assert_eq!(
            active(),
            GlyphSet::Plain,
            "the inner pin restores the outer"
        );
    }

    /// A Nerd Font icon: a code point in a private use area.
    fn is_private_use(c: char) -> bool {
        matches!(c as u32, 0xE000..=0xF8FF | 0xF0000..=0xFFFFD | 0x100000..=0x10FFFD)
    }

    /// The private-use code points of `line`: the chars written as they are
    /// and the `\u{...}` escapes.
    fn private_use_in(line: &str) -> Vec<char> {
        let mut found: Vec<char> = line.chars().filter(|c| is_private_use(*c)).collect();
        let mut rest = line;
        while let Some(at) = rest.find("\\u{") {
            rest = &rest[at + 3..];
            let hex = rest.split('}').next().unwrap_or_default();
            if let Some(c) = u32::from_str_radix(hex, 16).ok().and_then(char::from_u32) {
                found.extend(Some(c).filter(|c| is_private_use(*c)));
            }
        }
        found
    }

    /// The lines of `source` outside its `#[cfg(test)]` modules, blanked
    /// in place so the line numbers stay the file's.
    fn outside_test_modules(source: &str) -> Vec<&str> {
        let lines: Vec<&str> = source.lines().collect();
        let mut kept = Vec::with_capacity(lines.len());
        let mut at = 0;
        while at < lines.len() {
            let opens_test_module = lines[at].trim() == "#[cfg(test)]"
                && lines.get(at + 1).is_some_and(|next| {
                    let next = next.trim_start();
                    next.split_whitespace().any(|word| word == "mod") && next.ends_with('{')
                });
            if !opens_test_module {
                kept.push(lines[at]);
                at += 1;
                continue;
            }
            kept.push("");
            at += 1;
            let mut depth = 0i64;
            while at < lines.len() {
                depth += lines[at].matches('{').count() as i64;
                depth -= lines[at].matches('}').count() as i64;
                kept.push("");
                at += 1;
                if depth <= 0 {
                    break;
                }
            }
        }
        kept
    }

    /// The source files of the modules a `#[cfg(...test...)]` attribute
    /// declares (`mod golden_frames;`), which only a test build compiles.
    fn test_only_files(files: &[(std::path::PathBuf, String)]) -> Vec<std::path::PathBuf> {
        let mut test_only = Vec::new();
        for (path, source) in files {
            let dir = match path.file_name().and_then(|n| n.to_str()) {
                Some("lib.rs" | "mod.rs") => path.parent().map(std::path::Path::to_path_buf),
                _ => Some(path.with_extension("")),
            };
            let Some(dir) = dir else { continue };
            let lines: Vec<&str> = source.lines().collect();
            for pair in lines.windows(2) {
                let attribute = pair[0].trim();
                if !(attribute.starts_with("#[cfg(") && attribute.contains("test")) {
                    continue;
                }
                let declaration = pair[1].trim().trim_start_matches("pub ");
                if let Some(name) = declaration
                    .strip_prefix("mod ")
                    .and_then(|rest| rest.strip_suffix(';'))
                {
                    test_only.push(dir.join(format!("{name}.rs")));
                    test_only.push(dir.join(name).join("mod.rs"));
                }
            }
        }
        test_only
    }

    /// The `src/` directory of this crate and every `.rs` file under it,
    /// with its source.
    fn source_files() -> (std::path::PathBuf, Vec<(std::path::PathBuf, String)>) {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![root.clone()];
        let mut files = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("the source tree reads") {
                let path = entry.expect("a directory entry").path();
                if path.is_dir() {
                    stack.push(path);
                } else if path.extension().is_some_and(|ext| ext == "rs") {
                    let source = std::fs::read_to_string(&path).expect("a source file reads");
                    files.push((path, source));
                }
            }
        }
        (root, files)
    }

    /// An em dash or an en dash, which the house style keeps out of text.
    fn is_dash(c: char) -> bool {
        matches!(c, '\u{2014}' | '\u{2013}')
    }

    /// The dash a `\u{...}` escape at the head of `chars` spells, if any.
    fn escaped_dash(chars: &[char]) -> Option<char> {
        let hex: String = chars
            .strip_prefix(&['\\', 'u', '{'])?
            .iter()
            .take_while(|c| **c != '}')
            .collect();
        u32::from_str_radix(&hex, 16)
            .ok()
            .and_then(char::from_u32)
            .filter(|c| is_dash(*c))
    }

    /// The dashes in the string literals of `lines`, written as they are or
    /// as `\u{...}` escapes, with the 1-based line each sits on. Comments
    /// are skipped; a string literal may span lines.
    fn dashes_in_literals(lines: &[&str]) -> Vec<(usize, char)> {
        let mut found = Vec::new();
        let mut in_string = false;
        for (n, line) in lines.iter().enumerate() {
            let chars: Vec<char> = line.chars().collect();
            let mut at = 0;
            while at < chars.len() {
                let c = chars[at];
                if in_string {
                    match c {
                        '\\' if chars.get(at + 1) == Some(&'u') => {
                            found.extend(escaped_dash(&chars[at..]).map(|c| (n + 1, c)));
                            at += 2;
                        }
                        '\\' => at += 2,
                        '"' => {
                            in_string = false;
                            at += 1;
                        }
                        _ => {
                            if is_dash(c) {
                                found.push((n + 1, c));
                            }
                            at += 1;
                        }
                    }
                    continue;
                }
                match c {
                    '/' if chars.get(at + 1) == Some(&'/') => break,
                    '"' => {
                        in_string = true;
                        at += 1;
                    }
                    '\'' if chars.get(at + 1) == Some(&'\\') => {
                        found.extend(escaped_dash(&chars[at + 1..]).map(|c| (n + 1, c)));
                        let close = chars[at + 2..].iter().position(|c| *c == '\'');
                        at = close.map_or(chars.len(), |close| at + 3 + close);
                    }
                    '\'' if chars.get(at + 2) == Some(&'\'') => {
                        if is_dash(chars[at + 1]) {
                            found.push((n + 1, chars[at + 1]));
                        }
                        at += 3;
                    }
                    _ => at += 1,
                }
            }
        }
        found
    }

    /// No text the client shows carries an em or en dash (PERSO-429): a
    /// U+2014 or U+2013, written as it is or as a `\u{...}` escape, in a
    /// string or char literal of a source file under `src/` fails here,
    /// comments and test code aside.
    #[test]
    fn no_source_string_holds_an_em_or_en_dash() {
        let (root, files) = source_files();
        let test_only = test_only_files(&files);
        let mut failures = Vec::new();
        for (path, source) in &files {
            if test_only.contains(path) {
                continue;
            }
            for (line, dash) in dashes_in_literals(&outside_test_modules(source)) {
                failures.push(format!(
                    "{}:{line}: U+{:04X}",
                    path.strip_prefix(&root).unwrap_or(path).display(),
                    dash as u32
                ));
            }
        }
        assert!(files.len() > 40, "the walk found {} files", files.len());
        assert!(
            test_only.iter().any(|p| p.ends_with("preview_tests.rs")),
            "the test-only modules are found"
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The dash scan reads written and escaped dashes in literals, and
    /// leaves comments and other text alone.
    #[test]
    fn the_dash_scan_finds_literals_and_skips_comments() {
        let source = "let a = \"x \u{2014} y\"; // a \u{2014} comment\n\
                      /// doc \u{2013} line\n\
                      let b = \"x \\u{2013} y\"; let f = '\\u{2014}';\n\
                      let c = '\u{2014}';\n\
                      let d = \"a \\\" \u{2014}\n\
                      still a string\";\n\
                      let e: &'static str = \"\u{B7}\";\n";
        let lines: Vec<&str> = source.lines().collect();
        assert_eq!(
            dashes_in_literals(&lines),
            vec![
                (1, '\u{2014}'),
                (3, '\u{2013}'),
                (3, '\u{2014}'),
                (4, '\u{2014}'),
                (5, '\u{2014}')
            ]
        );
    }

    /// No code outside this table holds a Nerd Font icon, so `glyphs =
    /// "plain"` reaches every mark the client draws: a private-use code
    /// point, written as it is or as a `\u{...}` escape, in a source file
    /// under `src/` other than this one fails here, test code aside.
    #[test]
    fn no_source_outside_the_table_holds_a_private_use_glyph() {
        let (root, files) = source_files();
        let test_only = test_only_files(&files);
        let table = root.join("glyphs.rs");
        let mut failures = Vec::new();
        for (path, source) in &files {
            if *path == table || test_only.contains(path) {
                continue;
            }
            for (n, line) in outside_test_modules(source).iter().enumerate() {
                let found = private_use_in(line);
                if !found.is_empty() {
                    failures.push(format!(
                        "{}:{}: {found:?}",
                        path.strip_prefix(&root).unwrap_or(path).display(),
                        n + 1
                    ));
                }
            }
        }
        assert!(files.len() > 40, "the walk found {} files", files.len());
        assert!(
            test_only.iter().any(|p| p.ends_with("ui/golden_frames.rs")),
            "the test-only modules are found"
        );
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// The scan reads both spellings of a Nerd icon and skips test modules.
    #[test]
    fn the_source_scan_finds_written_and_escaped_icons() {
        assert_eq!(private_use_in("let a = \"\u{f0687}\";"), vec!['\u{f0687}']);
        assert_eq!(
            private_use_in(r#"let a = "\u{e0b6} \u{2026}";"#),
            vec!['\u{e0b6}']
        );
        assert!(private_use_in(r#"let a = "\u{25CF}";"#).is_empty());
        let source =
            "fn a() {}\n#[cfg(test)]\nmod tests {\n    fn b() { \"\u{f0687}\"; }\n}\nfn c() {}\n";
        assert_eq!(
            outside_test_modules(source),
            vec!["fn a() {}", "", "", "", "", "fn c() {}"]
        );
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
