//! Keymap-as-data (#0032, subsumes #0019).
//!
//! A single static `KEYMAP` table is the source of truth for *which* key
//! bindings exist, *where* they are live (context model), how they group in
//! the help overlay, their human description, and — for the Normal-mode
//! surface — *what* they do (via [`KeyAction`]). Three former hand-kept copies
//! now derive from it:
//!
//! 1. the in-TUI help overlay (`ui/overlays.rs::help_sections`),
//! 2. the mode/hint bar (`ui/status.rs::render_hint_bar`),
//! 3. the website key table (`mp util dump-keys` -> `website/src/pages/*`).
//!
//! ## What the table owns
//!
//! The table owns the *catalogue* of user-facing bindings: pattern, context,
//! group, description, guard, and (for leader chords) the prefix. For the
//! Normal-mode surface (no overlay active) it also owns *dispatch*: `keys.rs`
//! resolves the pressed key through [`resolve`] into a [`KeyAction`] that a
//! single executor runs. See "(B)-lite runtime dispatch" below.
//!
//! It deliberately does **not** own the *execution* of deeply stateful,
//! context-sensitive overlay input (selection-vs-single confirmation dialogs,
//! compose-wizard field editing, dir-picker navigation, incremental search
//! input, confirm y/n, activity filter/scroll, help filter/scroll). Those stay
//! hand-coded in `keys.rs` — expressing them as flat table rows would force a
//! redesign of overlay input handling (the ticket's stop rule). They still get
//! catalogue rows ([`KeyAction::Manual`]) so help/hint/website document them.
//!
//! Every binding that appears in the help overlay is listed here; the
//! `keymap_covers_help` / no-duplicate tests guard that invariant.
//!
//! ## Leader / prefix model
//!
//! A binding may declare a single-key `prefix`. The leaders are the `Space`
//! view switcher (`Space m/c/a`, #0033), the Vim `g` motion prefix, and the
//! five mnemonic family leaders `f`/`c`/`g`/`t`/`s` (#0092: find, compose, go,
//! thread, system). The chord matcher only fires a prefixed binding when the
//! matching prefix is pending; `handle_key` sets `App::pending_prefix` to the
//! armed leader when a bare prefix key is seen (the hint bar and the which-key
//! popup then show the pending continuations). Strict prefix mode (see
//! [`resolve`]): while a prefix is pending only that family's continuations are
//! eligible, so a key that is not a continuation cancels the chord instead of
//! firing a flat binding (which-key semantics), and the leaders never
//! cross-arm.
//!
//! ## (B)-lite runtime dispatch
//!
//! For the Normal-mode surface `keys.rs` calls [`resolve`] with the active
//! [`KeyCtx`] (Global is always tried first, then the focused pane's context)
//! and the pending-prefix state. `resolve` returns the first matching row's
//! [`KeyAction`]; a single `execute` match in `keys.rs` runs it. The live
//! dispatch reads the same catalogue that drives help/hint/website, so they
//! cannot drift.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

/// The context in which a binding is live. Mirrors the help-overlay groups and
/// the input dispatch surfaces in `keys.rs`. A single logical binding can be
/// live in several contexts (e.g. `V` in both `List` and `Preview`); those are
/// separate table rows so the hint bar can show the right set per context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum KeyCtx {
    /// Always-live top-level bindings (quit, help, account/mailbox jump, ...).
    Global,
    /// Actions on the current message, live in every reading pane (List,
    /// Headers, Body). Promoted from the old List-only set (#0092) so a
    /// message action resolves identically whichever reading pane has focus.
    Message,
    /// Email list pane has focus and is non-empty.
    List,
    /// Mailbox sidebar pane has focus.
    Sidebar,
    /// Headers pane has focus.
    Headers,
    /// Body/preview pane has focus.
    Preview,
    /// Server (IMAP) search overlay result list.
    ServerSearch,
    /// Contacts view list (#0033): read-only list + fuzzy search + detail.
    Contacts,
    /// Calendar view agenda (#0034): local-first event list + detail card.
    Calendar,
    /// The event card overlay (PERSO-255), hand-dispatched by
    /// `handle_event_card_key`: every key the card takes, worded for the
    /// card, the `V`, `E`, `D` and `e` it shares with CALENDAR included.
    EventCard,
    /// Activity-log overlay.
    Activity,
    /// The notes list overlay (`N`, PERSO-315), hand-dispatched by
    /// `handle_notes_key`.
    Notes,
    /// Help overlay.
    Help,
}

impl KeyCtx {
    /// The uppercase section title used by the help overlay, in table order.
    pub fn group_title(self) -> &'static str {
        match self {
            KeyCtx::Global => "GLOBAL",
            KeyCtx::Message => "MESSAGE (list, headers, body)",
            KeyCtx::Sidebar => "SIDEBAR",
            KeyCtx::List => "EMAIL LIST",
            KeyCtx::ServerSearch => "SERVER SEARCH",
            KeyCtx::Contacts => "CONTACTS",
            KeyCtx::Calendar => "CALENDAR",
            KeyCtx::EventCard => "EVENT CARD",
            KeyCtx::Headers => "HEADERS",
            KeyCtx::Preview => "BODY",
            KeyCtx::Activity => "ACTIVITY LOG",
            KeyCtx::Notes => "NOTES",
            KeyCtx::Help => "HELP",
        }
    }

    /// The heading the command palette lists this section's actions under
    /// (PERSO-429): [`Self::group_title`] in lowercase without its
    /// parenthesis, `message` for `MESSAGE (list, headers, body)`.
    pub fn palette_heading(self) -> String {
        let title = self.group_title();
        title
            .split_once(" (")
            .map_or(title, |(name, _)| name)
            .to_lowercase()
    }

    /// Help-overlay section order (also the hint-bar precedence).
    pub const HELP_ORDER: &'static [KeyCtx] = &[
        KeyCtx::Global,
        KeyCtx::Message,
        KeyCtx::Sidebar,
        KeyCtx::List,
        KeyCtx::ServerSearch,
        KeyCtx::Notes,
        KeyCtx::Contacts,
        KeyCtx::Calendar,
        KeyCtx::EventCard,
        KeyCtx::Headers,
        KeyCtx::Preview,
        KeyCtx::Activity,
    ];
}

/// An extra live-guard on a binding beyond its context. Keeps context-sensitive
/// rules (e.g. `c` only in Drafts) in the data model rather than as ad-hoc code
/// in the middle of the dispatcher. `keys.rs` evaluates the guard at resolve
/// time (and, for `DraftsOnly`, still shows the old status hint on a miss).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Guard {
    /// No additional guard.
    None,
    /// Only meaningful in the Drafts mailbox.
    DraftsOnly,
    /// Only shown / relevant when the account count is > 1.
    MultiAccount,
    /// Only live when the email list is non-empty (List pane).
    NonEmptyList,
}

/// The physical chord a binding matches, used by the runtime resolver. This is
/// the machine-matchable counterpart to `KeyBinding::keys` (the display form).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Chord {
    /// A bare character with no modifiers, e.g. `q`, `a`, `G`.
    Char(char),
    /// Either of two bare characters (e.g. `Enter`/`e` share an action). Only
    /// the `Char` variant is expressed; special keys use [`Chord::Or`].
    /// A character OR a special code (e.g. Enter or `e`, `j` or Down).
    CharOrCode(char, SpecialCode),
    /// One of two bare characters (e.g. `r`/`R` are distinct actions so they
    /// get their own rows; this is for `k`-or-Up style synonyms only).
    CharOrChar(char, char),
    /// A `Char` with the Control modifier held.
    CtrlChar(char),
    /// A bare special key.
    Code(SpecialCode),
    /// A bare digit `1..=9` (mailbox jump).
    Digit,
    /// The prefix key itself pressed bare (starts / continues a leader chord).
    /// Matched only when no prefix is pending.
    PrefixLeader(char),
    /// Matched via hand-coded dispatch; the resolver never returns it.
    Manual,
}

/// Special (non-character) keys the resolver can match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpecialCode {
    Enter,
    Esc,
    Tab,
    BackTab,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

impl SpecialCode {
    fn matches(self, code: KeyCode) -> bool {
        matches!(
            (self, code),
            (SpecialCode::Enter, KeyCode::Enter)
                | (SpecialCode::Esc, KeyCode::Esc)
                | (SpecialCode::Tab, KeyCode::Tab)
                | (SpecialCode::BackTab, KeyCode::BackTab)
                | (SpecialCode::Up, KeyCode::Up)
                | (SpecialCode::Down, KeyCode::Down)
                | (SpecialCode::PageUp, KeyCode::PageUp)
                | (SpecialCode::PageDown, KeyCode::PageDown)
                | (SpecialCode::Home, KeyCode::Home)
                | (SpecialCode::End, KeyCode::End)
        )
    }
}

impl Chord {
    /// Whether this chord matches `key` given the current pending prefix.
    ///
    /// Prefix handling: a chord with `prefix.is_some()` on its binding is only
    /// reached by [`resolve`] when that prefix is pending; the `Char`/`Code`
    /// match here is the *continuation* key. A [`Chord::PrefixLeader`] matches
    /// the bare prefix key only when *no* prefix is pending.
    fn matches(self, key: KeyEvent, prefix_pending: Option<char>) -> bool {
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match self {
            Chord::Char(c) => !ctrl && key.code == KeyCode::Char(c),
            Chord::CharOrChar(a, b) => {
                !ctrl && (key.code == KeyCode::Char(a) || key.code == KeyCode::Char(b))
            }
            Chord::CharOrCode(c, code) => {
                !ctrl && (key.code == KeyCode::Char(c) || code.matches(key.code))
            }
            Chord::CtrlChar(c) => ctrl && key.code == KeyCode::Char(c),
            Chord::Code(code) => code.matches(key.code),
            Chord::Digit => !ctrl && matches!(key.code, KeyCode::Char('1'..='9')),
            Chord::PrefixLeader(p) => {
                prefix_pending.is_none() && !ctrl && key.code == KeyCode::Char(p)
            }
            Chord::Manual => false,
        }
    }
}

/// What a Normal-mode binding does. The single executor in `keys.rs` matches on
/// this. Overlay-internal bindings use [`KeyAction::Manual`] (documented but
/// hand-dispatched). Variants that carry no data can be executed generically;
/// a few need the live `KeyEvent` (digit jumps) and read it in the executor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyAction {
    // -- Global -----------------------------------------------------------
    Quit,
    ToggleHelp,
    /// Open the command palette (`:` / `Ctrl+p`, #0100): a fuzzy finder over
    /// the runnable `KeyAction` catalogue, so an action can be run by name
    /// without recalling its chord.
    OpenPalette,
    ToggleActivityLog,
    OpenActivityOverlay,
    /// `R` from any view: the calendar reminders that fired, to snooze,
    /// dismiss or open one (PERSO-255).
    OpenReminders,
    /// Open the signature management overlay (`cs`, #0107): the account's
    /// signature files, with create / rename / edit / delete and the default
    /// selection.
    OpenSignatures,
    OpenLogFile,
    OpenConfigFile,
    FilterMetadata,
    /// `ga`: open the account picker (#0147).
    SwitchAccount,
    JumpMailbox,
    /// `gm`: focus the mailbox sidebar (go to mailboxes).
    GoMailbox,
    /// `gl`: focus the message list, the desktop's `gl`.
    GoList,
    /// `gr`: focus the body pane (go to the reader), the desktop's `gr`;
    /// landing there marks the message read, as Tab into it does (#0110).
    GoReader,
    FocusForward,
    FocusBackward,
    /// Arm one of the mnemonic family leaders (`f`/`c`/`g`/`t`/`s`, #0092).
    /// Unlike [`KeyAction::Manual`] (the view-agnostic Space leader), this is
    /// Mail-only, so it is swallowed in the Contacts/Calendar views unless the
    /// active pane rebinds the letter.
    ArmPrefix,
    /// Zoom the focused pane to the whole content area, or restore the split
    /// (#TKT-0044). Mail view only, which is why it is deliberately absent
    /// from [`KeyAction::is_view_agnostic`].
    ToggleZoom,
    /// Leader `Space m` / `Space c` / `Space a`: switch the top-level view. The
    /// executor reads the continuation key to pick the target view (#0033).
    SwitchView,
    // -- Sidebar ----------------------------------------------------------
    SidebarDown,
    SidebarUp,
    SidebarSelect,
    // -- List / shared navigation ----------------------------------------
    ListDown,
    ListUp,
    ListTop,
    ListBottom,
    /// `Ctrl+d` / `Ctrl+u`: move the list cursor by half the rows the list
    /// pane showed on the last paint.
    ListHalfDown,
    ListHalfUp,
    /// `PgDn` / `PgUp`: move the list cursor by a whole visible page.
    ListPageDown,
    ListPageUp,
    /// Leader `g d`: arm the jump-to-date prompt on the mail list (#0017).
    JumpToDate,
    ToggleSelect,
    SelectAllVisible,
    ClearSelection,
    /// `l`: draw the members of the conversation under the cursor (#0142).
    ExpandConversation,
    /// `h`: fold the conversation under the cursor, from its header or any
    /// of its members (#0142).
    CollapseConversation,
    /// Leader `t c`: switch the active account between the conversation list
    /// and the flat list, remembered in `tui.json` (#0142).
    ToggleConversationMode,
    /// Leader `t a`: prompt for a file path and append it to the cursor
    /// draft's `attachments:` frontmatter (#0098). Drafts-only.
    AttachFile,
    OpenEditor,
    Reply,
    ReplyAll,
    Forward,
    /// Leader `c F`: the forward wizard, the message carried as its `.eml`
    /// (`mp draft forward --as-attachment`, PERSO-174).
    ForwardAsAttachment,
    EditRecipients,
    Archive,
    Delete,
    ToggleRead,
    ToggleFlag,
    /// Narrow the list to flagged messages, or widen it back (#0079).
    ToggleFlaggedFilter,
    /// Narrow the list to the messages with a note, or widen it back
    /// (PERSO-315).
    ToggleNotedFilter,
    /// `n`: the note prompt on the cursor row or the selection (PERSO-315):
    /// a preset letter, Space for free text, a line of text, Enter.
    NoteMessage,
    /// `N`: the notes of every account, to edit, drop, copy or send to the
    /// coding agent (PERSO-315).
    OpenNotes,
    /// Advance the list cursor to the next / previous message from any reading
    /// pane (`J`/`K`, `gj`/`gk`), so triage does not need a focus hop (#0092).
    NextMessage,
    PrevMessage,
    /// Esc in any reading pane: clear a live selection, else return to the
    /// list (#0092, symmetric across List / Headers / Body).
    EscMessage,
    /// `Enter` in any reading pane: move the keyboard into the body pane, the
    /// explicit open that marks the message read (#0110, PERSO-92).
    FocusBody,
    MovePicker,
    /// `gf`: the fuzzy picker over every mailbox, to open one by name (#0141).
    FolderPicker,
    Rsvp,
    /// Open the conversation (threading) overlay for the cursor message (#0008).
    OpenThread,
    Approve,
    MarkDraft,
    /// `cL` / `cS` on a Drafts row in conflict: settle it for the local or
    /// the server's text, behind a confirm naming what goes (PERSO-395).
    ResolveKeepLocal,
    ResolveKeepServer,
    Send,
    SendAll,
    CopyMessageRef,
    /// `B`: the chooser between the cursor message's sender address and its
    /// `@domain`, whose Enter blocks the one picked (PERSO-261).
    BlockSender,
    /// `sb`: the blocked senders, to unblock one (PERSO-261).
    OpenBlockedSenders,
    OpenAttachment,
    SaveAttachment,
    /// Leader `t e`: save the message itself as `<date>_<subject>.eml` into a
    /// picked directory (`mp mail export`, PERSO-174).
    ExportMessage,
    OpenInBrowser,
    NewDraft,
    QuickSync,
    FullSync,
    /// `sx`: cancel the sync this window started (PERSO-321).
    CancelSync,
    ServerSearch,
    // -- Contacts view (#0033) -------------------------------------------
    ContactsDown,
    ContactsUp,
    ContactsTop,
    ContactsBottom,
    ContactsSearch,
    ContactsCompose,
    ContactsVcard,
    ContactsCopyEmail,
    ContactsRefresh,
    // -- Calendar view (#0034) -------------------------------------------
    CalendarDown,
    CalendarUp,
    CalendarTop,
    CalendarBottom,
    /// `Enter`: the event card (PERSO-200).
    CalendarOpenCard,
    /// `e`: the invitation's `.ics` in `$EDITOR`.
    CalendarOpenSource,
    CalendarRsvp,
    CalendarNewEvent,
    /// `E`: the event form on the event under the cursor (PERSO-255).
    CalendarEditEvent,
    /// `D`: cancel the meeting or delete the event under the cursor.
    CalendarRemoveEvent,
    /// `h` / `[` and `l` / `]`: the previous or next day or week.
    CalendarPrev,
    CalendarNext,
    /// `t`: back to today.
    CalendarToday,
    /// Leader `g t`: the jump-to-date prompt, moving the view.
    CalendarJumpToDate,
    /// `a` / `d` / `w`: the agenda, day and week layouts.
    CalendarAgenda,
    CalendarDay,
    CalendarWeek,
    /// `c`: the calendars overlay, to show or hide one.
    CalendarCalendars,
    CalendarRefresh,
    // -- Headers / Preview scroll ----------------------------------------
    HeadersDown,
    HeadersUp,
    PreviewDown,
    PreviewUp,
    PreviewHalfDown,
    PreviewHalfUp,
    PreviewToList,
    /// `T`: fold or unfold every quoted run of the open message (PERSO-429).
    ToggleQuotes,
    /// Hand-dispatched (overlay-internal input). The resolver never returns it.
    Manual,
}

impl KeyAction {
    /// Whether this action is meaningful outside the Mail view (#0033).
    ///
    /// The non-Mail views only expose the view-agnostic Global surface: view
    /// switching (the Space leader + `Space m/c/a`), quit, help, and the
    /// activity log. Mail-specific Global actions (mailbox jump, account picker,
    /// metadata/content search, focus cycling) are gated off so they cannot
    /// fire outside Mail — unless the active view's pane context rebinds that
    /// key, in which case the pane binding wins (see `dispatch_normal_mode`).
    /// `Manual` stays live because it backs the Space leader toggle.
    pub fn is_view_agnostic(self) -> bool {
        matches!(
            self,
            KeyAction::Quit
                | KeyAction::ToggleHelp
                | KeyAction::ToggleActivityLog
                | KeyAction::OpenActivityOverlay
                | KeyAction::OpenReminders
                | KeyAction::OpenBlockedSenders
                | KeyAction::OpenLogFile
                | KeyAction::OpenConfigFile
                | KeyAction::SwitchView
                | KeyAction::Manual
        )
    }

    /// Whether this action can be run straight from the command palette (#0100).
    ///
    /// The palette runs an action against the current context by handing it to
    /// the same executor a keypress would. Most actions run cleanly, but a few
    /// are meaningless without the physical key that armed them or would just
    /// re-open the palette, so they are held back:
    ///
    /// - [`KeyAction::Manual`] is hand-dispatched overlay-internal input, not a
    ///   runnable Normal-mode action at all.
    /// - [`KeyAction::ArmPrefix`] only arms a leader; there is nothing to run.
    /// - [`KeyAction::SwitchView`] and [`KeyAction::JumpMailbox`] read the
    ///   continuation / digit key off the live event, which the palette
    ///   cannot supply.
    /// - [`KeyAction::OpenPalette`] would just reopen the palette.
    pub fn palette_runnable(self) -> bool {
        !matches!(
            self,
            KeyAction::Manual
                | KeyAction::ArmPrefix
                | KeyAction::SwitchView
                | KeyAction::JumpMailbox
                | KeyAction::OpenPalette
        )
    }
}

/// One catalogued key binding.
#[derive(Debug, Clone, Copy)]
pub struct KeyBinding {
    /// The keys the user presses, e.g. `"?"`, `"gg"`, `"Ctrl+l"`, `"1-9"`.
    /// This is the display form used by help/hint/website.
    pub keys: &'static str,
    /// The physical chord the runtime resolver matches (continuation key for
    /// prefixed bindings). `Chord::Manual` for hand-dispatched rows.
    pub chord: Chord,
    /// Optional leader prefix that must be pressed first (`' '` for the Space
    /// view switcher, `'g'` for the List `gg`/`G` jumps).
    pub prefix: Option<char>,
    /// The context the binding is live in.
    pub ctx: KeyCtx,
    /// Additional live guard.
    pub guard: Guard,
    /// The action the executor runs. [`KeyAction::Manual`] for hand-dispatched.
    pub action: KeyAction,
    /// Human description for the help overlay / website.
    pub desc: &'static str,
    /// Short label for the hint bar only, `""` to reuse [`Self::desc`] (#0078).
    ///
    /// The hint bar is one line that lays every hinted binding of the context
    /// out end to end, so one long description silently costs the bindings to
    /// its right. The help overlay and `mp util dump-keys` (hence the website
    /// table) have a column each and always show `desc`, so the short form
    /// never becomes the only wording a user can find.
    pub short: &'static str,
    /// Whether to surface this binding in the hint bar's "next keys" row.
    pub hint: bool,
}

impl KeyBinding {
    /// What the hint bar prints: the short label when there is one, else the
    /// full description.
    pub fn hint_label(&self) -> &'static str {
        if self.short.is_empty() {
            self.desc
        } else {
            self.short
        }
    }
}

/// Full constructor.
#[allow(clippy::too_many_arguments)]
const fn row(
    keys: &'static str,
    chord: Chord,
    prefix: Option<char>,
    ctx: KeyCtx,
    guard: Guard,
    action: KeyAction,
    desc: &'static str,
    hint: bool,
) -> KeyBinding {
    KeyBinding {
        keys,
        chord,
        prefix,
        ctx,
        guard,
        action,
        desc,
        short: "",
        hint,
    }
}

/// Give a binding a hint-bar-only short label (#0078). Wraps any of the
/// constructors below, so only the rows that need one carry one.
const fn short(kb: KeyBinding, short: &'static str) -> KeyBinding {
    KeyBinding { short, ..kb }
}

/// Plain live binding.
const fn b(
    keys: &'static str,
    chord: Chord,
    ctx: KeyCtx,
    action: KeyAction,
    desc: &'static str,
    hint: bool,
) -> KeyBinding {
    row(keys, chord, None, ctx, Guard::None, action, desc, hint)
}

/// Guarded live binding.
const fn bg(
    keys: &'static str,
    chord: Chord,
    ctx: KeyCtx,
    guard: Guard,
    action: KeyAction,
    desc: &'static str,
    hint: bool,
) -> KeyBinding {
    row(keys, chord, None, ctx, guard, action, desc, hint)
}

/// Prefixed (leader-continuation) live binding, e.g. `ff`, `cr`, `ss`.
const fn p(
    keys: &'static str,
    chord: Chord,
    prefix: char,
    ctx: KeyCtx,
    action: KeyAction,
    desc: &'static str,
    hint: bool,
) -> KeyBinding {
    row(
        keys,
        chord,
        Some(prefix),
        ctx,
        Guard::None,
        action,
        desc,
        hint,
    )
}

/// Prefixed guarded live binding.
#[allow(clippy::too_many_arguments)]
const fn pg(
    keys: &'static str,
    chord: Chord,
    prefix: char,
    ctx: KeyCtx,
    guard: Guard,
    action: KeyAction,
    desc: &'static str,
    hint: bool,
) -> KeyBinding {
    row(keys, chord, Some(prefix), ctx, guard, action, desc, hint)
}

/// A bare leader key that arms a family/prefix (`f`/`c`/`g`/`t`/`s`, Space).
const fn leader(prefix: char, ctx: KeyCtx, action: KeyAction) -> KeyBinding {
    row(
        "",
        Chord::PrefixLeader(prefix),
        None,
        ctx,
        Guard::None,
        action,
        "",
        false,
    )
}

/// Whether a family leader stays live outside the Mail view: true iff the
/// family carries at least one view-agnostic continuation (today only `s`,
/// whose `sc`/`sf`/`sl` open the config, the log and the activity overlay
/// from any view). Derived from [`KEYMAP`] so it cannot drift from the data.
pub fn leader_is_view_agnostic(leader: char) -> bool {
    KEYMAP
        .iter()
        .any(|b| b.prefix == Some(leader) && b.action.is_view_agnostic())
}

/// Hand-dispatched (documented-only) binding.
const fn manual(keys: &'static str, ctx: KeyCtx, desc: &'static str, hint: bool) -> KeyBinding {
    row(
        keys,
        Chord::Manual,
        None,
        ctx,
        Guard::None,
        KeyAction::Manual,
        desc,
        hint,
    )
}

/// The single source of truth for TUI key bindings.
///
/// Order within a context is preserved verbatim in the help overlay and used
/// as the resolver's precedence. Adding a live binding here (with a matching
/// `KeyAction` arm in `keys.rs`) automatically updates help, the hint bar,
/// dispatch, and — after `mp util dump-keys` + regeneration — the website.
pub static KEYMAP: &[KeyBinding] = &[
    // -- GLOBAL -----------------------------------------------------------
    // The flat escape hatches plus the five mnemonic family leaders (#0092):
    // `f` find, `c` compose, `g` go, `t` thread/attach, `s` system/sync. A
    // leader arms a pending prefix; the which-key popup and hint bar then show
    // that family's continuations. Leaders are Mail-only (ArmPrefix is not
    // view-agnostic), so a family letter that a non-Mail view binds flat (the
    // Contacts `c`, the Calendar `t`) still reaches that view's pane action.
    // Exception: a family whose continuations include view-agnostic actions
    // (`s`, see `leader_is_view_agnostic`) arms in every view, so the config/
    // log/activity utilities stay reachable outside Mail.
    b(
        "q",
        Chord::Char('q'),
        KeyCtx::Global,
        KeyAction::Quit,
        "Quit",
        true,
    ),
    b(
        "1-9",
        Chord::Digit,
        KeyCtx::Global,
        KeyAction::JumpMailbox,
        "Jump to mailbox",
        true,
    ),
    b(
        "Tab",
        Chord::Code(SpecialCode::Tab),
        KeyCtx::Global,
        KeyAction::FocusForward,
        "Cycle focus forward",
        false,
    ),
    b(
        "Shift+Tab",
        Chord::Code(SpecialCode::BackTab),
        KeyCtx::Global,
        KeyAction::FocusBackward,
        "Cycle focus backward",
        false,
    ),
    b(
        "?",
        Chord::Char('?'),
        KeyCtx::Global,
        KeyAction::ToggleHelp,
        "Toggle this help",
        true,
    ),
    // Command palette (#0100): `:` or `Ctrl+p` opens a fuzzy finder over the
    // runnable KeyAction catalogue, the recall path for a forgotten chord.
    short(
        b(
            ":",
            Chord::Char(':'),
            KeyCtx::Global,
            KeyAction::OpenPalette,
            "Command palette (actions and themes by name)",
            true,
        ),
        "Palette",
    ),
    b(
        "Ctrl+p",
        Chord::CtrlChar('p'),
        KeyCtx::Global,
        KeyAction::OpenPalette,
        "Command palette (actions and themes by name)",
        false,
    ),
    // Zoom is Global by context but Mail-only by action: `is_view_agnostic`
    // leaves it out, so the dispatcher swallows `z` in Contacts and Calendar,
    // where a two-pane split the user can zoom does not exist (#TKT-0044).
    short(
        b(
            "z",
            Chord::Char('z'),
            KeyCtx::Global,
            KeyAction::ToggleZoom,
            "Zoom / unzoom the focused pane",
            true,
        ),
        "Zoom pane",
    ),
    b(
        "!",
        Chord::Char('!'),
        KeyCtx::Global,
        KeyAction::ToggleActivityLog,
        "Toggle activity log",
        false,
    ),
    // The calendar reminders from every view (PERSO-255); the overlay takes
    // `s` snooze, `d` dismiss and `Enter` open, shown in its own footer.
    b(
        "R",
        Chord::Char('R'),
        KeyCtx::Global,
        KeyAction::OpenReminders,
        "Calendar reminders (snooze, dismiss, open)",
        false,
    ),
    // Send the current draft from any focus: one confirm, and an unapproved
    // draft is approved as part of the send (#0092, merges the old `A` + `x`).
    short(
        b(
            "x",
            Chord::Char('x'),
            KeyCtx::Global,
            KeyAction::Send,
            "Send current draft (approve + send)",
            true,
        ),
        "Send",
    ),
    // The notes of every account (PERSO-315): Mail-only, like the list it
    // jumps back into; the overlay's own keys are the NOTES section.
    b(
        "N",
        Chord::Char('N'),
        KeyCtx::Global,
        KeyAction::OpenNotes,
        "Notes for the agent (every account)",
        false,
    ),
    // Family leaders.
    leader('f', KeyCtx::Global, KeyAction::ArmPrefix),
    leader('c', KeyCtx::Global, KeyAction::ArmPrefix),
    leader('g', KeyCtx::Global, KeyAction::ArmPrefix),
    leader('t', KeyCtx::Global, KeyAction::ArmPrefix),
    leader('s', KeyCtx::Global, KeyAction::ArmPrefix),
    // `f` find family (global entry): one FTS-backed search over all mail.
    p(
        "ff",
        Chord::Char('f'),
        'f',
        KeyCtx::Global,
        KeyAction::ServerSearch,
        "Search all mail (sender, subject, body)",
        true,
    ),
    // `c` compose family (global entry).
    p(
        "cn",
        Chord::Char('n'),
        'c',
        KeyCtx::Global,
        KeyAction::NewDraft,
        "New draft",
        true,
    ),
    // Signature management (#0107): the compose family is where the user is
    // already thinking about what goes under their mail. `s` is free in the
    // family (`ss` is the sync leader's, a different prefix), so this collides
    // with nothing.
    p(
        "cs",
        Chord::Char('s'),
        'c',
        KeyCtx::Global,
        KeyAction::OpenSignatures,
        "Manage signatures",
        false,
    ),
    // `g` go family (global jumps).
    p(
        "gm",
        Chord::Char('m'),
        'g',
        KeyCtx::Global,
        KeyAction::GoMailbox,
        "Go to mailboxes (sidebar)",
        false,
    ),
    p(
        "gl",
        Chord::Char('l'),
        'g',
        KeyCtx::Global,
        KeyAction::GoList,
        "Go to message list",
        false,
    ),
    p(
        "gr",
        Chord::Char('r'),
        'g',
        KeyCtx::Global,
        KeyAction::GoReader,
        "Go to reader (body)",
        false,
    ),
    // `gf` ("go to folder", #0141): every mailbox by name, which is how a
    // folder past the nine number keys is reached.
    p(
        "gf",
        Chord::Char('f'),
        'g',
        KeyCtx::Global,
        KeyAction::FolderPicker,
        "Go to mailbox (fuzzy picker)",
        false,
    ),
    pg(
        "ga",
        Chord::Char('a'),
        'g',
        KeyCtx::Global,
        Guard::MultiAccount,
        KeyAction::SwitchAccount,
        "Switch account",
        false,
    ),
    // `s` system / sync / accounts family.
    p(
        "ss",
        Chord::Char('s'),
        's',
        KeyCtx::Global,
        KeyAction::QuickSync,
        "Quick sync",
        true,
    ),
    p(
        "sS",
        Chord::Char('S'),
        's',
        KeyCtx::Global,
        KeyAction::FullSync,
        "Full sync",
        false,
    ),
    p(
        "sx",
        Chord::Char('x'),
        's',
        KeyCtx::Global,
        KeyAction::CancelSync,
        "Cancel the running sync",
        false,
    ),
    p(
        "sl",
        Chord::Char('l'),
        's',
        KeyCtx::Global,
        KeyAction::OpenActivityOverlay,
        "Activity log overlay",
        false,
    ),
    p(
        "sc",
        Chord::Char('c'),
        's',
        KeyCtx::Global,
        KeyAction::OpenConfigFile,
        "Open config.toml in $EDITOR",
        false,
    ),
    p(
        "sf",
        Chord::Char('f'),
        's',
        KeyCtx::Global,
        KeyAction::OpenLogFile,
        "Open log file in $EDITOR",
        false,
    ),
    // The blocked senders (PERSO-261): one list for every account, so it is
    // a system setting beside the config and the log, live in every view.
    p(
        "sb",
        Chord::Char('b'),
        's',
        KeyCtx::Global,
        KeyAction::OpenBlockedSenders,
        "Blocked senders (unblock one)",
        false,
    ),
    // View switcher leader (#0033): Space opens the leader, then m/c/a picks a
    // view. Manual (view-agnostic) so it works from every pane and view. The
    // short labels are the names the hint bar gives the views (PERSO-361).
    leader(' ', KeyCtx::Global, KeyAction::Manual),
    short(
        row(
            "Space m",
            Chord::Char('m'),
            Some(' '),
            KeyCtx::Global,
            Guard::None,
            KeyAction::SwitchView,
            "Switch to Mail view",
            true,
        ),
        "Mail",
    ),
    short(
        row(
            "Space c",
            Chord::Char('c'),
            Some(' '),
            KeyCtx::Global,
            Guard::None,
            KeyAction::SwitchView,
            "Switch to Contacts view",
            true,
        ),
        "Contacts",
    ),
    short(
        row(
            "Space a",
            Chord::Char('a'),
            Some(' '),
            KeyCtx::Global,
            Guard::None,
            KeyAction::SwitchView,
            "Switch to Calendar view",
            true,
        ),
        "Calendar",
    ),
    // -- MESSAGE (list, headers, body) ------------------------------------
    // Actions on the current message, live in all three reading panes so
    // acting on what you are reading never needs a focus hop (#0092). The
    // dispatcher tries this context after the focused pane's own context, so a
    // pane keeps its scroll keys (`j`/`k`) while sharing every message action.
    short(
        bg(
            "J/K",
            Chord::Char('J'),
            KeyCtx::Message,
            Guard::NonEmptyList,
            KeyAction::NextMessage,
            "Next / previous message",
            true,
        ),
        "Next/prev",
    ),
    bg(
        "",
        Chord::Char('K'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::PrevMessage,
        "",
        false,
    ),
    // `Enter` reads, `e` edits (PERSO-92): the TUI and the desktop client
    // agree that `Enter` on a list row moves the keyboard into the message
    // body, and that `$EDITOR` is the explicit `e` (a draft opens writable,
    // received mail as its read-only Markdown rendition, #0075).
    short(
        bg(
            "Enter",
            Chord::Code(SpecialCode::Enter),
            KeyCtx::Message,
            Guard::NonEmptyList,
            KeyAction::FocusBody,
            "Read (focus the body pane)",
            true,
        ),
        "Read",
    ),
    short(
        bg(
            "e",
            Chord::Char('e'),
            KeyCtx::Message,
            Guard::NonEmptyList,
            KeyAction::OpenEditor,
            "Open in editor (mail read-only)",
            true,
        ),
        "Editor",
    ),
    bg(
        "r",
        Chord::Char('r'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::Reply,
        "Reply",
        true,
    ),
    bg(
        "a",
        Chord::Char('a'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::Archive,
        "Archive",
        true,
    ),
    bg(
        "d",
        Chord::Char('d'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::Delete,
        "Delete",
        true,
    ),
    bg(
        "u",
        Chord::Char('u'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::ToggleRead,
        "Toggle read/unread",
        false,
    ),
    bg(
        "*",
        Chord::Char('*'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::ToggleFlag,
        "Toggle flag/star",
        false,
    ),
    bg(
        "M",
        Chord::Char('M'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::MovePicker,
        "Move to mailbox (fuzzy picker)",
        false,
    ),
    bg(
        "y",
        Chord::Char('y'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::CopyMessageRef,
        "Copy selector (mp://)",
        false,
    ),
    // A note for the coding agent on the message, the draft or the
    // selection (PERSO-315): a one-line prompt over the list with the
    // daemon's presets.
    bg(
        "n",
        Chord::Char('n'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::NoteMessage,
        "Note for the agent (a preset, or Space for free text)",
        false,
    ),
    // PERSO-261: `B` is bound in no context of either client.
    bg(
        "B",
        Chord::Char('B'),
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::BlockSender,
        "Block the sender (address or @domain), its mail to Junk",
        false,
    ),
    short(
        b(
            "Esc",
            Chord::Code(SpecialCode::Esc),
            KeyCtx::Message,
            KeyAction::EscMessage,
            "Clear selection / return to list",
            true,
        ),
        "Back",
    ),
    // `g` go-family continuations that apply to every reading pane.
    p(
        "gj / gk",
        Chord::Char('j'),
        'g',
        KeyCtx::Message,
        KeyAction::NextMessage,
        "Next / previous message",
        false,
    ),
    p(
        "",
        Chord::Char('k'),
        'g',
        KeyCtx::Message,
        KeyAction::PrevMessage,
        "",
        false,
    ),
    // `f` find family: narrow the current list (metadata, incremental).
    p(
        "fm",
        Chord::Char('m'),
        'f',
        KeyCtx::Message,
        KeyAction::FilterMetadata,
        "Filter the current list",
        false,
    ),
    // `c` compose family (message-scoped continuations).
    pg(
        "cr",
        Chord::Char('r'),
        'c',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::Reply,
        "Reply",
        false,
    ),
    pg(
        "ca",
        Chord::Char('a'),
        'c',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::ReplyAll,
        "Reply all",
        false,
    ),
    pg(
        "cf",
        Chord::Char('f'),
        'c',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::Forward,
        "Forward",
        false,
    ),
    // An uppercase continuation, as the draft-status trio's: the forward's
    // own letter, carrying the message whole.
    pg(
        "cF",
        Chord::Char('F'),
        'c',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::ForwardAsAttachment,
        "Forward as attachment (.eml)",
        false,
    ),
    // `t` thread / attachment family.
    pg(
        "tt",
        Chord::Char('t'),
        't',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::OpenThread,
        "Show conversation (thread)",
        false,
    ),
    // `tc` flips the account between the conversation list and the flat list
    // and remembers it in `tui.json` (#0142); no guard, since an empty mailbox
    // can be switched as well.
    pg(
        "tc",
        Chord::Char('c'),
        't',
        KeyCtx::Message,
        Guard::None,
        KeyAction::ToggleConversationMode,
        "Conversation view on / off for this account",
        false,
    ),
    pg(
        "to",
        Chord::Char('o'),
        't',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::OpenAttachment,
        "Open attachment",
        false,
    ),
    pg(
        "ts",
        Chord::Char('s'),
        't',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::SaveAttachment,
        "Save attachment to disk",
        false,
    ),
    pg(
        "te",
        Chord::Char('e'),
        't',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::ExportMessage,
        "Export message as .eml",
        false,
    ),
    pg(
        "tb",
        Chord::Char('b'),
        't',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::OpenInBrowser,
        "Open HTML in browser",
        false,
    ),
    pg(
        "tv",
        Chord::Char('v'),
        't',
        KeyCtx::Message,
        Guard::NonEmptyList,
        KeyAction::Rsvp,
        "RSVP to invitation (Accept/Tentative/Decline)",
        false,
    ),
    // -- SIDEBAR ----------------------------------------------------------
    b(
        "j/k",
        Chord::CharOrCode('j', SpecialCode::Down),
        KeyCtx::Sidebar,
        KeyAction::SidebarDown,
        "Navigate mailboxes",
        true,
    ),
    b(
        "",
        Chord::CharOrCode('k', SpecialCode::Up),
        KeyCtx::Sidebar,
        KeyAction::SidebarUp,
        "",
        false,
    ),
    b(
        "Enter",
        Chord::Code(SpecialCode::Enter),
        KeyCtx::Sidebar,
        KeyAction::SidebarSelect,
        "Select mailbox",
        true,
    ),
    // -- EMAIL LIST -------------------------------------------------------
    // List-only affordances: cursor motion, selection, the go-family jumps and
    // the two find-family list filters. Every message action lives in the
    // shared MESSAGE context above, so this section is just what only the list
    // can do. Most rows guard on a non-empty list (the old empty-list early
    // return); the flagged filter does not, since it can empty the list itself.
    short(
        bg(
            "j/k",
            Chord::CharOrCode('j', SpecialCode::Down),
            KeyCtx::List,
            Guard::NonEmptyList,
            KeyAction::ListDown,
            "Navigate emails",
            true,
        ),
        "Navigate",
    ),
    bg(
        "",
        Chord::CharOrCode('k', SpecialCode::Up),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListUp,
        "",
        false,
    ),
    row(
        "",
        Chord::Char('g'),
        Some('g'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListTop,
        "",
        false,
    ),
    bg(
        "gg / G",
        Chord::Char('G'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListBottom,
        "Jump to top / bottom",
        false,
    ),
    // Paging by the list pane's visible height. Ctrl+d / Ctrl+u match the body
    // pane's half-page keys; bare `d`/`u` stay delete / toggle-read (MESSAGE).
    bg(
        "Ctrl+d / Ctrl+u",
        Chord::CtrlChar('d'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListHalfDown,
        "Half-page down / up",
        false,
    ),
    bg(
        "",
        Chord::CtrlChar('u'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListHalfUp,
        "",
        false,
    ),
    bg(
        "PgDn / PgUp",
        Chord::Code(SpecialCode::PageDown),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListPageDown,
        "Page down / up",
        false,
    ),
    bg(
        "",
        Chord::Code(SpecialCode::PageUp),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListPageUp,
        "",
        false,
    ),
    bg(
        "",
        Chord::Code(SpecialCode::Home),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListTop,
        "",
        false,
    ),
    bg(
        "Home / End",
        Chord::Code(SpecialCode::End),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ListBottom,
        "Jump to top / bottom",
        false,
    ),
    // `gt` ("go to date") rather than `gd`: `d` is delete in the message
    // context, and `gd` resolving against a mistyped delete is exactly what
    // `no_duplicate_live_dispatch_per_context` refuses.
    row(
        "gt",
        Chord::Char('t'),
        Some('g'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::JumpToDate,
        "Jump to date (e.g. last week)",
        false,
    ),
    short(
        bg(
            "v",
            Chord::Char('v'),
            KeyCtx::List,
            Guard::NonEmptyList,
            KeyAction::ToggleSelect,
            "Toggle selection",
            true,
        ),
        "Select",
    ),
    bg(
        "Ctrl+a",
        Chord::CtrlChar('a'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::SelectAllVisible,
        "Select all visible",
        false,
    ),
    // `l` / `h` expand and fold a conversation row (#0142). Free in the list:
    // the file picker overlay reads its own `h` / `l` before any KEYMAP row,
    // and `sl` is a chord under the `s` leader. Both do nothing in a flat list.
    bg(
        "l",
        Chord::Char('l'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::ExpandConversation,
        "Expand the conversation (conversation view)",
        false,
    ),
    bg(
        "h",
        Chord::Char('h'),
        KeyCtx::List,
        Guard::NonEmptyList,
        KeyAction::CollapseConversation,
        "Collapse the conversation (conversation view)",
        false,
    ),
    // `ce` edit recipients, in Drafts or on a conversation's draft member
    // (the compose family's list-scoped tail; PERSO-146).
    pg(
        "ce",
        Chord::Char('e'),
        'c',
        KeyCtx::List,
        Guard::DraftsOnly,
        KeyAction::EditRecipients,
        "Edit recipients (in Drafts or a conversation)",
        false,
    ),
    // `ta` attach-file, Drafts only (the thread/attachment family's list tail,
    // #0098): prompts for a path and appends it to the draft's `attachments:`.
    pg(
        "ta",
        Chord::Char('a'),
        't',
        KeyCtx::List,
        Guard::DraftsOnly,
        KeyAction::AttachFile,
        "Attach file to draft (Drafts only)",
        false,
    ),
    // The draft-status trio, restored to the compose family after #0092
    // dropped the flat `A`/`D`/`X` keys. Uppercase continuations so they stay
    // clear of the lowercase compose surface (`cn`/`cr`/`ca`/`cf`/`ce`) and
    // still echo the letters they had before the redesign. All three are
    // List + DraftsOnly: they act on the cursor draft (or, when a selection is
    // live, on the batch, via the confirm dialog in `keys.rs`). `cA` and `cD`
    // also reach a draft member of an expanded conversation (PERSO-146);
    // `cX` stays Drafts only.
    pg(
        "cA",
        Chord::Char('A'),
        'c',
        KeyCtx::List,
        Guard::DraftsOnly,
        KeyAction::Approve,
        "Approve draft (in Drafts or a conversation)",
        false,
    ),
    pg(
        "cD",
        Chord::Char('D'),
        'c',
        KeyCtx::List,
        Guard::DraftsOnly,
        KeyAction::MarkDraft,
        "Unapprove, back to draft (in Drafts or a conversation)",
        false,
    ),
    pg(
        "cX",
        Chord::Char('X'),
        'c',
        KeyCtx::List,
        Guard::DraftsOnly,
        KeyAction::SendAll,
        "Send all approved drafts (Drafts only)",
        false,
    ),
    // The hand resolve of a drafts-mirror conflict (PERSO-395), uppercase
    // beside the status trio: `cL` keeps the local text (the conflict copy),
    // `cS` the server's (the draft). Both act on the cursor row only and
    // confirm first, since the other text goes to `drafts/.retired/`.
    pg(
        "cL",
        Chord::Char('L'),
        'c',
        KeyCtx::List,
        Guard::DraftsOnly,
        KeyAction::ResolveKeepLocal,
        "Resolve conflict, keep local text (Drafts only)",
        false,
    ),
    pg(
        "cS",
        Chord::Char('S'),
        'c',
        KeyCtx::List,
        Guard::DraftsOnly,
        KeyAction::ResolveKeepServer,
        "Resolve conflict, keep server text (Drafts only)",
        false,
    ),
    // `fF` flagged-only filter (the find family's list-scoped tail). No
    // NonEmptyList guard: the filter can empty the list and must be able to
    // undo that.
    p(
        "fF",
        Chord::Char('F'),
        'f',
        KeyCtx::List,
        KeyAction::ToggleFlaggedFilter,
        "Show flagged only (toggle)",
        false,
    ),
    // `fN` beside it (PERSO-315): the mail that carries a note, any state.
    p(
        "fN",
        Chord::Char('N'),
        'f',
        KeyCtx::List,
        KeyAction::ToggleNotedFilter,
        "Show noted only (toggle)",
        false,
    ),
    // -- SERVER SEARCH (overlay-internal; hand-dispatched) ----------------
    manual("j/k", KeyCtx::ServerSearch, "Navigate results", true),
    manual(
        "gg / G",
        KeyCtx::ServerSearch,
        "Jump to top / bottom",
        false,
    ),
    manual("d/u", KeyCtx::ServerSearch, "Half-page down / up", false),
    short(
        manual("Enter", KeyCtx::ServerSearch, "Open in the mail list", true),
        "Open",
    ),
    manual(
        "e",
        KeyCtx::ServerSearch,
        "Open read-only in $EDITOR",
        false,
    ),
    manual(
        "y",
        KeyCtx::ServerSearch,
        "Copy the Markdown rendition path",
        false,
    ),
    manual(
        "f",
        KeyCtx::ServerSearch,
        "Fetch a server-only hit into the store",
        false,
    ),
    manual("r / R", KeyCtx::ServerSearch, "Reply / Reply-all", false),
    manual("w", KeyCtx::ServerSearch, "Forward", false),
    manual(
        "cF",
        KeyCtx::ServerSearch,
        "Forward as attachment (.eml)",
        false,
    ),
    manual("te", KeyCtx::ServerSearch, "Export message as .eml", false),
    manual("a", KeyCtx::ServerSearch, "Archive", false),
    manual(
        "B",
        KeyCtx::ServerSearch,
        "Block the sender of a hit in the store",
        false,
    ),
    manual("b", KeyCtx::ServerSearch, "Open HTML in browser", false),
    manual("o", KeyCtx::ServerSearch, "Open attachment", false),
    manual("O", KeyCtx::ServerSearch, "Save attachment to disk", false),
    // The order of the hits (PERSO-273), the desktop's `S` and its results
    // header's order button: bare `S` is free in every mail context of both
    // clients, where `s` is the sync family's prefix.
    manual(
        "S",
        KeyCtx::ServerSearch,
        "Order the results: newest, oldest, best match first",
        false,
    ),
    manual("Tab", KeyCtx::ServerSearch, "Switch focus", true),
    manual("Esc", KeyCtx::ServerSearch, "Close overlay", true),
    // -- NOTES (overlay-internal; hand-dispatched, PERSO-315) -------------
    // The notes of every account, newest first. `a` and `e` open the note
    // prompt over the list, which takes the keyboard until Enter or Esc.
    short(
        manual("j/k", KeyCtx::Notes, "Navigate notes", true),
        "Navigate",
    ),
    short(
        manual(
            "Enter",
            KeyCtx::Notes,
            "Open the mail (a note for a new email: edit it)",
            true,
        ),
        "Open",
    ),
    manual(
        "a",
        KeyCtx::Notes,
        "New note asking for a new email (this account)",
        false,
    ),
    manual("e", KeyCtx::Notes, "Edit the note", false),
    manual("d", KeyCtx::Notes, "Drop the note", false),
    manual("D", KeyCtx::Notes, "Clear every done note", false),
    manual(
        "y",
        KeyCtx::Notes,
        "Copy the batch prompt of the open notes",
        false,
    ),
    short(
        manual(
            "x",
            KeyCtx::Notes,
            "Send the open notes to the agent ([agent] open_in)",
            true,
        ),
        "Send to agent",
    ),
    manual(
        "Ctrl+S",
        KeyCtx::Notes,
        "In the note prompt: save, then send the open notes to the agent (a preset: its capital letter)",
        false,
    ),
    short(
        manual("Esc / q", KeyCtx::Notes, "Close the list", true),
        "Close",
    ),
    // -- CONTACTS (#0033) -------------------------------------------------
    // Read-only list + fuzzy search + detail. Live only in the Contacts view;
    // dispatched via the pane context like the Mail list. The `/` search input
    // itself is hand-dispatched (free-text) once armed by ContactsSearch.
    short(
        b(
            "j/k",
            Chord::CharOrCode('j', SpecialCode::Down),
            KeyCtx::Contacts,
            KeyAction::ContactsDown,
            "Navigate contacts",
            true,
        ),
        "Navigate",
    ),
    b(
        "",
        Chord::CharOrCode('k', SpecialCode::Up),
        KeyCtx::Contacts,
        KeyAction::ContactsUp,
        "",
        false,
    ),
    row(
        "",
        Chord::PrefixLeader('g'),
        None,
        KeyCtx::Contacts,
        Guard::None,
        KeyAction::Manual,
        "",
        false,
    ),
    // Named, so the `g` leader's hints list it as the mail view's list its
    // continuations; the help shows it in the `gg / G` row below.
    row(
        "gg",
        Chord::Char('g'),
        Some('g'),
        KeyCtx::Contacts,
        Guard::None,
        KeyAction::ContactsTop,
        "Jump to top",
        false,
    ),
    b(
        "gg / G",
        Chord::Char('G'),
        KeyCtx::Contacts,
        KeyAction::ContactsBottom,
        "Jump to top / bottom",
        false,
    ),
    short(
        b(
            "/",
            Chord::Char('/'),
            KeyCtx::Contacts,
            KeyAction::ContactsSearch,
            "Fuzzy search",
            true,
        ),
        "Search",
    ),
    short(
        b(
            "Enter / n",
            Chord::Code(SpecialCode::Enter),
            KeyCtx::Contacts,
            KeyAction::ContactsCompose,
            "Compose to contact",
            true,
        ),
        "Compose",
    ),
    b(
        "",
        Chord::Char('n'),
        KeyCtx::Contacts,
        KeyAction::ContactsCompose,
        "",
        false,
    ),
    short(
        b(
            "v",
            Chord::Char('v'),
            KeyCtx::Contacts,
            KeyAction::ContactsVcard,
            "Send contact as vCard",
            true,
        ),
        "vCard",
    ),
    // `c` is free in this context: the Global `c` is a leader continuation
    // (`Space c`), and the mail-list `c` (edit recipients) is KeyCtx::List.
    short(
        b(
            "c",
            Chord::Char('c'),
            KeyCtx::Contacts,
            KeyAction::ContactsCopyEmail,
            "Copy email address",
            true,
        ),
        "Copy",
    ),
    short(
        b(
            "r",
            Chord::Char('r'),
            KeyCtx::Contacts,
            KeyAction::ContactsRefresh,
            "Refresh contact index",
            true,
        ),
        "Refresh",
    ),
    // -- CALENDAR (#0034, PERSO-200) --------------------------------------
    // The events of every account in an agenda, a day grid or a week grid.
    // Live only in the Calendar view; dispatched via the pane context like the
    // Contacts list. `V` is the same respond mnemonic as the mail list / body
    // panes (separate context row), and `gt` the list's jump-to-date.
    short(
        b(
            "j/k",
            Chord::CharOrCode('j', SpecialCode::Down),
            KeyCtx::Calendar,
            KeyAction::CalendarDown,
            "Navigate events",
            true,
        ),
        "Events",
    ),
    b(
        "",
        Chord::CharOrCode('k', SpecialCode::Up),
        KeyCtx::Calendar,
        KeyAction::CalendarUp,
        "",
        false,
    ),
    short(
        b(
            "h/l",
            Chord::CharOrChar('h', '['),
            KeyCtx::Calendar,
            KeyAction::CalendarPrev,
            "Previous / next day or week (also [ and ])",
            true,
        ),
        "Day/week",
    ),
    b(
        "",
        Chord::CharOrChar('l', ']'),
        KeyCtx::Calendar,
        KeyAction::CalendarNext,
        "",
        false,
    ),
    row(
        "",
        Chord::PrefixLeader('g'),
        None,
        KeyCtx::Calendar,
        Guard::None,
        KeyAction::Manual,
        "",
        false,
    ),
    row(
        "",
        Chord::Char('g'),
        Some('g'),
        KeyCtx::Calendar,
        Guard::None,
        KeyAction::CalendarTop,
        "",
        false,
    ),
    b(
        "gg / G",
        Chord::Char('G'),
        KeyCtx::Calendar,
        KeyAction::CalendarBottom,
        "Jump to top / bottom",
        false,
    ),
    b(
        "t",
        Chord::Char('t'),
        KeyCtx::Calendar,
        KeyAction::CalendarToday,
        "Go to today",
        false,
    ),
    row(
        "gt",
        Chord::Char('t'),
        Some('g'),
        KeyCtx::Calendar,
        Guard::None,
        KeyAction::CalendarJumpToDate,
        "Jump to date (e.g. 2026-07-06)",
        false,
    ),
    short(
        b(
            "a/d/w",
            Chord::Char('a'),
            KeyCtx::Calendar,
            KeyAction::CalendarAgenda,
            "Agenda / day / week layout",
            true,
        ),
        "Layout",
    ),
    b(
        "",
        Chord::Char('d'),
        KeyCtx::Calendar,
        KeyAction::CalendarDay,
        "",
        false,
    ),
    b(
        "",
        Chord::Char('w'),
        KeyCtx::Calendar,
        KeyAction::CalendarWeek,
        "",
        false,
    ),
    short(
        b(
            "Enter",
            Chord::Code(SpecialCode::Enter),
            KeyCtx::Calendar,
            KeyAction::CalendarOpenCard,
            "Open the event card",
            true,
        ),
        "Card",
    ),
    b(
        "e",
        Chord::Char('e'),
        KeyCtx::Calendar,
        KeyAction::CalendarOpenSource,
        "Open the invitation's .ics in $EDITOR",
        false,
    ),
    short(
        b(
            "V",
            Chord::Char('V'),
            KeyCtx::Calendar,
            KeyAction::CalendarRsvp,
            "Respond (accept / tentative / decline, comment)",
            true,
        ),
        "Respond",
    ),
    short(
        b(
            "c",
            Chord::Char('c'),
            KeyCtx::Calendar,
            KeyAction::CalendarCalendars,
            "Show or hide calendars",
            true,
        ),
        "Calendars",
    ),
    short(
        b(
            "n",
            Chord::Char('n'),
            KeyCtx::Calendar,
            KeyAction::CalendarNewEvent,
            "New event (the event form, on the cursor's day)",
            true,
        ),
        "New",
    ),
    b(
        "E",
        Chord::Char('E'),
        KeyCtx::Calendar,
        KeyAction::CalendarEditEvent,
        "Edit the event (the event form with its values)",
        false,
    ),
    b(
        "D",
        Chord::Char('D'),
        KeyCtx::Calendar,
        KeyAction::CalendarRemoveEvent,
        "Cancel the meeting (tells the attendees) or delete the event",
        false,
    ),
    b(
        "r",
        Chord::Char('r'),
        KeyCtx::Calendar,
        KeyAction::CalendarRefresh,
        "Read the events again",
        false,
    ),
    // -- EVENT CARD (PERSO-255) -------------------------------------------
    // Every key the card overlay takes, the CALENDAR keys it shares
    // included; hand-dispatched by `handle_event_card_key`, and named in its
    // footer and the hint bar by `EventCardOverlay::key_hints`, which gates
    // them on the event.
    manual(
        "V",
        KeyCtx::EventCard,
        "Respond to this event (accept / tentative / decline, comment)",
        false,
    ),
    manual(
        "E",
        KeyCtx::EventCard,
        "Edit this event (the event form with its values)",
        false,
    ),
    manual(
        "D",
        KeyCtx::EventCard,
        "Cancel this meeting (tells the attendees) or delete this event",
        false,
    ),
    manual(
        "p",
        KeyCtx::EventCard,
        "Use the marked proposed time (organizer only)",
        false,
    ),
    manual(
        "Tab",
        KeyCtx::EventCard,
        "Mark the next proposed time",
        false,
    ),
    manual("m", KeyCtx::EventCard, "Open the invitation mail", false),
    manual(
        "e",
        KeyCtx::EventCard,
        "Open the invitation's .ics in $EDITOR",
        false,
    ),
    manual("j/k", KeyCtx::EventCard, "Scroll the card", false),
    manual(
        "Esc / q / Enter",
        KeyCtx::EventCard,
        "Close the card",
        false,
    ),
    // -- HEADERS ----------------------------------------------------------
    // The headers pane scrolls; every message action (open attachment, browser,
    // reply, triage, next/prev, Esc) comes from the shared MESSAGE context, so
    // there are no longer hidden pane-local rows here (#0092).
    b(
        "j/k",
        Chord::CharOrCode('j', SpecialCode::Down),
        KeyCtx::Headers,
        KeyAction::HeadersDown,
        "Scroll headers",
        true,
    ),
    b(
        "",
        Chord::CharOrCode('k', SpecialCode::Up),
        KeyCtx::Headers,
        KeyAction::HeadersUp,
        "",
        false,
    ),
    // -- BODY -------------------------------------------------------------
    // Bare `j`/`k` scroll the body; bare `d`/`u` are delete / toggle-read from
    // the MESSAGE context, so half-page scroll moved to Ctrl+d / Ctrl+u (#0092).
    short(
        b(
            "j/k",
            Chord::CharOrCode('j', SpecialCode::Down),
            KeyCtx::Preview,
            KeyAction::PreviewDown,
            "Scroll line by line",
            true,
        ),
        "Scroll",
    ),
    b(
        "",
        Chord::CharOrCode('k', SpecialCode::Up),
        KeyCtx::Preview,
        KeyAction::PreviewUp,
        "",
        false,
    ),
    b(
        "Ctrl+d / Ctrl+u",
        Chord::CtrlChar('d'),
        KeyCtx::Preview,
        KeyAction::PreviewHalfDown,
        "Half-page down / up",
        false,
    ),
    b(
        "",
        Chord::CtrlChar('u'),
        KeyCtx::Preview,
        KeyAction::PreviewHalfUp,
        "",
        false,
    ),
    b(
        "T",
        Chord::Char('T'),
        KeyCtx::Preview,
        KeyAction::ToggleQuotes,
        "Fold / unfold quoted lines",
        false,
    ),
    // -- ACTIVITY LOG (overlay-internal; hand-dispatched) -----------------
    manual("j/k", KeyCtx::Activity, "Scroll line by line", true),
    manual("d/u", KeyCtx::Activity, "Half-page down / up", false),
    manual("gg / G", KeyCtx::Activity, "Jump to top / bottom", false),
    manual("/", KeyCtx::Activity, "Filter entries", false),
    manual(
        "l",
        KeyCtx::Activity,
        "Cycle level: all, warnings, errors",
        false,
    ),
    manual("Esc", KeyCtx::Activity, "Close overlay", true),
];

/// Resolve a pressed key to a live [`KeyAction`] for the Normal-mode surface.
///
/// `guard_ok` evaluates a [`Guard`] against live app state (Drafts mailbox,
/// account count, non-empty list); guarded rows only match when it returns
/// true. `prefix_pending` gates leader continuations. Rows are tried in table
/// order, so `KEYMAP` ordering is the dispatch precedence.
///
/// Returns `None` when no live binding matches (the caller then leaves state
/// untouched, exactly like the old `_ => {}` arms).
pub fn resolve(
    ctx: KeyCtx,
    key: KeyEvent,
    prefix_pending: Option<char>,
    guard_ok: &impl Fn(Guard) -> bool,
) -> Option<KeyAction> {
    for kb in KEYMAP {
        if kb.ctx != ctx || matches!(kb.chord, Chord::Manual) {
            continue;
        }
        // Strict prefix mode (#0092): while a prefix is pending, ONLY that
        // family's continuations are eligible; a flat (non-prefixed) row is
        // inert until the prefix is cleared. This is which-key semantics: a
        // key that is not a continuation of the pending family cancels the
        // chord instead of firing a flat binding, so an accidental `s` then
        // `x` cannot send. When nothing is pending only flat rows match; the
        // `PrefixLeader` rows (also non-prefixed) then arm the family.
        match (kb.prefix, prefix_pending) {
            (Some(p), Some(pending)) if p == pending => {}
            (None, None) => {}
            _ => continue,
        }
        if !guard_ok(kb.guard) {
            continue;
        }
        if kb.chord.matches(key, prefix_pending) {
            return Some(kb.action);
        }
    }
    None
}

/// Build the help-overlay sections from `KEYMAP`, in `HELP_ORDER`.
///
/// Rows whose `keys` is empty are skipped; synonym-only rows (e.g. the bare
/// `k`/up navigation split out for dispatch) are folded away by suppressing
/// duplicate `keys` within a section so the help copy stays as before.
pub fn help_sections() -> Vec<(&'static str, Vec<(&'static str, &'static str)>)> {
    KeyCtx::HELP_ORDER
        .iter()
        .map(|&ctx| {
            let mut entries: Vec<(&'static str, &'static str)> = Vec::new();
            for kb in KEYMAP.iter().filter(|kb| kb.ctx == ctx) {
                // Skip pure dispatch-helper rows: the leader key itself and the
                // "up" synonym rows share their display slot with the combined
                // `j/k` / `gg` row already emitted.
                if kb.keys.is_empty()
                    || matches!(kb.chord, Chord::PrefixLeader(_))
                    || entries.iter().any(|(k, _)| *k == kb.keys)
                    || part_of_a_combined_row(kb)
                {
                    continue;
                }
                entries.push((kb.keys, kb.desc));
            }
            (ctx.group_title(), entries)
        })
        .filter(|(_, entries)| !entries.is_empty())
        .collect()
}

/// Whether another row of `kb`'s context names `kb`'s keys as one part of
/// its combined keys, as `gg / G` names `gg`: the help and the palette show
/// `kb` there, while a pending leader's hints name it on its own.
fn part_of_a_combined_row(kb: &KeyBinding) -> bool {
    KEYMAP.iter().any(|other| {
        other.ctx == kb.ctx
            && other.keys != kb.keys
            && other.keys.split(" / ").any(|part| part == kb.keys)
    })
}

/// Bindings live in `ctx` that opt into the hint bar, in table order. Skips
/// leader-helper and synonym rows so the one-line bar stays readable.
pub fn hint_bindings(ctx: KeyCtx) -> impl Iterator<Item = &'static KeyBinding> {
    KEYMAP.iter().filter(move |kb| {
        kb.ctx == ctx
            && kb.hint
            && kb.prefix.is_none()
            && !matches!(kb.chord, Chord::PrefixLeader(_))
    })
}

/// The rows that change the view (`Space m/c/a`), in table order: the keys
/// the hint bar ends on.
pub fn view_switch_bindings() -> impl Iterator<Item = &'static KeyBinding> {
    KEYMAP
        .iter()
        .filter(|kb| kb.action == KeyAction::SwitchView)
}

/// Continuations of leader `prefix` live in `ctx` (for the pending-prefix hint
/// bar), in table order.
pub fn prefix_continuations(
    ctx: KeyCtx,
    prefix: char,
) -> impl Iterator<Item = &'static KeyBinding> {
    KEYMAP
        .iter()
        .filter(move |kb| kb.ctx == ctx && kb.prefix == Some(prefix))
}

/// The command-palette catalogue, derived from `KEYMAP` (#0100).
///
/// One `(action, label)` per runnable [`KeyAction`], deduplicated across the
/// several rows that can share an action (e.g. `Reply` is both the flat `r` and
/// the `cr` compose chord). Table order is preserved and the first row wins, so
/// the flat binding's description is the one shown. Rows the palette cannot run
/// ([`KeyAction::palette_runnable`] is false) and the display-only synonym rows
/// (empty `desc`) are skipped. This is the only place the palette gets its
/// entries, so it cannot drift from the keymap the help/hint surfaces read.
pub fn palette_actions() -> Vec<(KeyAction, &'static str)> {
    let mut out: Vec<(KeyAction, &'static str)> = Vec::new();
    for kb in KEYMAP {
        if kb.desc.is_empty() || !kb.action.palette_runnable() || part_of_a_combined_row(kb) {
            continue;
        }
        if out.iter().any(|(a, _)| *a == kb.action) {
            continue;
        }
        out.push((kb.action, kb.desc));
    }
    out
}

/// The `KEYMAP` row the command palette takes `action`'s label from (the
/// first runnable row with a description, as [`palette_actions`] picks it),
/// and with it the section the palette lists the action under and the keys
/// it shows beside the label (PERSO-429).
pub fn palette_row(action: KeyAction) -> Option<&'static KeyBinding> {
    KEYMAP
        .iter()
        .find(|kb| kb.action == action && !kb.desc.is_empty() && kb.action.palette_runnable())
}

/// The text the command palette scores a query against for `action`: its
/// section, label and keys, `"{section} {label} {keys}"`, the value the
/// desktop palette gives its row (CommandPalette.tsx), so a query ranks the
/// same actions first in both clients. The row is the one
/// [`palette_actions`] takes the label from, and its keys are those of every
/// row of that section with the same description (`:` and `Ctrl+p`).
pub fn palette_match_text(action: KeyAction) -> String {
    let Some(first) = palette_row(action) else {
        return String::new();
    };
    let keys: Vec<&str> = KEYMAP
        .iter()
        .filter(|kb| kb.ctx == first.ctx && kb.desc == first.desc)
        .map(|kb| kb.keys)
        .collect();
    format!(
        "{} {} {}",
        first.ctx.group_title(),
        first.desc,
        keys.join(" ")
    )
    .trim()
    .to_string()
}

/// Machine-readable dump of `KEYMAP` for regenerating the website key table
/// (`mp util dump-keys`). Emitted as a Markdown table grouped by context so the
/// output is diff-friendly and human-auditable.
pub fn dump_markdown() -> String {
    let mut out = String::new();
    out.push_str("# mailypoppins TUI key bindings\n\n");
    out.push_str(
        "<!-- Generated by `mp util dump-keys`. Do not edit by hand; edit\n     \
         clients/tui/src/app/keymap.rs::KEYMAP and re-run. -->\n\n",
    );
    for &ctx in KeyCtx::HELP_ORDER {
        let sections = help_sections();
        let Some((title, entries)) = sections.iter().find(|(t, _)| *t == ctx.group_title()) else {
            continue;
        };
        out.push_str(&format!("## {}\n\n", title));
        out.push_str("| Key | Action |\n|-----|--------|\n");
        for (keys, desc) in entries {
            // A literal backtick can't sit inside a `code` span; use the
            // double-backtick + spaces form so Markdown renders it verbatim.
            let cell = if keys.contains('`') {
                format!("`` {} ``", keys)
            } else {
                format!("`{}`", keys)
            };
            out.push_str(&format!("| {} | {} |\n", cell, desc));
        }
        out.push('\n');
    }
    out
}

/// Machine-readable JSON dump of `KEYMAP`, grouped by help section, for the
/// website (`mp util dump-keys --json`). Rendered by hand (no serde dep) so the
/// crate keeps its lean dependency set; the shape is
/// `[{"title": "...", "bindings": [{"key": "...", "action": "..."}]}]`.
pub fn dump_json() -> String {
    fn esc(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }
    let sections = help_sections();
    let mut out = String::from("[\n");
    for (si, (title, entries)) in sections.iter().enumerate() {
        out.push_str("  {\n");
        out.push_str(&format!("    \"title\": \"{}\",\n", esc(title)));
        out.push_str("    \"bindings\": [\n");
        for (bi, (key, action)) in entries.iter().enumerate() {
            out.push_str(&format!(
                "      {{ \"key\": \"{}\", \"action\": \"{}\" }}",
                esc(key),
                esc(action)
            ));
            out.push_str(if bi + 1 < entries.len() { ",\n" } else { "\n" });
        }
        out.push_str("    ]\n");
        out.push_str(if si + 1 < sections.len() {
            "  },\n"
        } else {
            "  }\n"
        });
    }
    out.push_str("]\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    fn key(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
    }
    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }
    fn allow(_: Guard) -> bool {
        true
    }

    /// #0078: a binding with no short label falls back to `desc`, so only the
    /// rows that need one carry one and no row can end up label-less.
    #[test]
    fn a_binding_without_a_short_label_falls_back_to_its_description() {
        let plain = b(
            "q",
            Chord::Char('q'),
            KeyCtx::Global,
            KeyAction::Quit,
            "Quit",
            true,
        );
        assert_eq!(plain.short, "");
        assert_eq!(plain.hint_label(), "Quit");

        let labelled = short(plain, "Bye");
        assert_eq!(labelled.desc, "Quit", "the long description is untouched");
        assert_eq!(labelled.hint_label(), "Bye");

        for kb in KEYMAP {
            if kb.desc.is_empty() {
                continue;
            }
            assert!(
                !kb.hint_label().is_empty(),
                "{:?} has no hint label",
                kb.keys
            );
            assert!(
                kb.short.is_empty() || kb.short.len() < kb.desc.len(),
                "{:?}: the short label {:?} is not shorter than {:?}",
                kb.keys,
                kb.short,
                kb.desc
            );
        }
    }

    /// The short label is the hint bar's alone: the help overlay and
    /// `mp util dump-keys` (hence the website table) read `desc` (#0078).
    #[test]
    fn only_hinted_rows_carry_a_short_label() {
        for kb in KEYMAP {
            assert!(
                kb.short.is_empty() || kb.hint,
                "{:?} carries a short label but is never hinted",
                kb.keys
            );
        }
    }

    /// No context's own hints exceed the golden 120-column width behind the
    /// widest badge, which is what used to make ratatui clip the last binding
    /// mid-word (#0078). The view keys the bar ends on come on top, and the
    /// renderer drops whole hints for them.
    #[test]
    fn every_contexts_hint_row_fits_the_golden_width_after_the_short_labels() {
        for ctx in [
            KeyCtx::Global,
            KeyCtx::Message,
            KeyCtx::Sidebar,
            KeyCtx::List,
            KeyCtx::Headers,
            KeyCtx::Preview,
            KeyCtx::ServerSearch,
            KeyCtx::Contacts,
            KeyCtx::Calendar,
            KeyCtx::EventCard,
            KeyCtx::Activity,
            KeyCtx::Notes,
            KeyCtx::Help,
        ] {
            // ` 2 SELECTED ` is the widest badge, plus its two trailing
            // spaces; the hint bar renders after it.
            let mut width = " 2 SELECTED ".len() + 2;
            for (i, kb) in hint_bindings(ctx).enumerate() {
                width += usize::from(i > 0) * 2 + kb.keys.len() + 1 + kb.hint_label().len();
            }
            // `List` is still over budget at 120 and is truncated cleanly by
            // the renderer; every other context fits.
            if ctx != KeyCtx::List {
                assert!(width <= 120, "{ctx:?} hint row is {width} columns");
            }
        }
    }

    /// The help lists every key the event card takes right after the
    /// CALENDAR section, and none of them reaches the resolver.
    #[test]
    fn the_help_lists_the_event_cards_own_keys_after_the_calendar() {
        let sections = help_sections();
        let titles: Vec<&str> = sections.iter().map(|(title, _)| *title).collect();
        let calendar = titles.iter().position(|t| *t == "CALENDAR").unwrap();
        assert_eq!(titles.get(calendar + 1), Some(&"EVENT CARD"));
        let keys: Vec<&str> = sections[calendar + 1].1.iter().map(|(k, _)| *k).collect();
        assert_eq!(
            keys,
            [
                "V",
                "E",
                "D",
                "p",
                "Tab",
                "m",
                "e",
                "j/k",
                "Esc / q / Enter"
            ]
        );
        assert!(KEYMAP
            .iter()
            .filter(|kb| kb.ctx == KeyCtx::EventCard)
            .all(|kb| kb.action == KeyAction::Manual));
    }

    /// No two live bindings share the same (context, keys, prefix) triple:
    /// a duplicate would mean two rows fight to document the same chord.
    #[test]
    fn no_duplicate_bindings_in_same_context() {
        let mut seen = std::collections::HashSet::new();
        for kb in KEYMAP {
            if kb.keys.is_empty() {
                continue;
            }
            let dup = !seen.insert((kb.ctx, kb.keys, kb.prefix));
            assert!(
                !dup,
                "duplicate binding {:?} in {:?} (prefix {:?})",
                kb.keys, kb.ctx, kb.prefix
            );
        }
    }

    /// No two live *dispatch* rows in the same context match the same key with
    /// the same prefix state: two rows fighting to dispatch a key would be a
    /// latent behavior bug.
    #[test]
    fn no_duplicate_live_dispatch_per_context() {
        let probes: Vec<KeyEvent> = ('!'..='~')
            .map(key)
            .chain(('a'..='z').map(ctrl))
            .chain([
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::BackTab, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Up, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::PageUp, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::Home, KeyModifiers::NONE),
                KeyEvent::new(KeyCode::End, KeyModifiers::NONE),
            ])
            .collect();
        for &ctx in KeyCtx::HELP_ORDER {
            for &pending in &[
                None,
                Some('g'),
                Some(' '),
                Some('f'),
                Some('c'),
                Some('t'),
                Some('s'),
            ] {
                for &ev in &probes {
                    let mut hits = KEYMAP.iter().filter(|kb| {
                        kb.ctx == ctx
                            && !matches!(kb.chord, Chord::Manual)
                            && match (kb.prefix, pending) {
                                (Some(p), Some(q)) => p == q,
                                (None, None) => true,
                                _ => false,
                            }
                            && kb.chord.matches(ev, pending)
                    });
                    let first = hits.next();
                    if let Some(second) = hits.next() {
                        panic!(
                            "key {:?} (pending {:?}) matches two rows in {:?}: {:?} and {:?}",
                            ev,
                            pending,
                            ctx,
                            first.unwrap().keys,
                            second.keys
                        );
                    }
                }
            }
        }
    }

    /// The quoted-lines fold (PERSO-429) is a reader key the help overlay
    /// and the palette both list.
    #[test]
    fn the_quote_fold_key_is_in_the_body_help_and_the_palette() {
        let sections = help_sections();
        let body = sections
            .iter()
            .find(|(title, _)| *title == "BODY")
            .expect("a BODY section");
        assert!(
            body.1.contains(&("T", "Fold / unfold quoted lines")),
            "{:?}",
            body.1
        );
        assert!(
            palette_actions()
                .iter()
                .any(|(action, _)| *action == KeyAction::ToggleQuotes),
            "the palette lists the fold"
        );
    }

    #[test]
    fn help_sections_are_non_empty() {
        let sections = help_sections();
        assert!(!sections.is_empty(), "help must have at least one section");
        for (title, entries) in &sections {
            assert!(!entries.is_empty(), "section {title} must have entries");
        }
    }

    #[test]
    fn every_context_with_bindings_appears_in_help_order() {
        for kb in KEYMAP {
            assert!(
                KeyCtx::HELP_ORDER.contains(&kb.ctx) || kb.ctx == KeyCtx::Help,
                "context {:?} is not in HELP_ORDER",
                kb.ctx
            );
        }
    }

    #[test]
    fn dump_markdown_parses_as_table() {
        let dump = dump_markdown();
        assert!(dump.contains("## GLOBAL"));
        assert!(dump.contains("## EMAIL LIST"));
        let rows = dump.lines().filter(|l| l.starts_with("| `")).count();
        assert!(
            rows >= 30,
            "expected the full keymap in the dump, got {rows} rows"
        );
        for line in dump.lines().filter(|l| l.starts_with("| `")) {
            assert_eq!(line.matches('|').count(), 3, "malformed table row: {line}");
        }
    }

    /// Guards live in the data model, not ad-hoc code.
    #[test]
    fn context_guards_are_modeled() {
        // `ce` edit-recipients is Drafts-only (the compose family's list tail).
        let ce = KEYMAP
            .iter()
            .find(|kb| kb.keys == "ce" && kb.ctx == KeyCtx::List)
            .expect("edit-recipients binding present");
        assert_eq!(ce.guard, Guard::DraftsOnly);

        // `ga` switch-account is multi-account only (#0092, replaced `` ` ``).
        let ga = KEYMAP
            .iter()
            .find(|kb| kb.keys == "ga")
            .expect("account switch binding present");
        assert_eq!(ga.guard, Guard::MultiAccount);
    }

    #[test]
    fn leader_prefix_is_first_class_data() {
        // Both leaders (g for list jumps, Space for the view switcher) are
        // catalogued as prefixed continuation data plus a PrefixLeader row.
        for leader in [' ', 'f', 'c', 'g', 't', 's'] {
            let combos: Vec<_> = KEYMAP
                .iter()
                .filter(|kb| kb.prefix == Some(leader))
                .collect();
            assert!(
                !combos.is_empty(),
                "leader {leader:?} must be represented as prefixed data"
            );
            assert!(
                KEYMAP
                    .iter()
                    .any(|kb| matches!(kb.chord, Chord::PrefixLeader(p) if p == leader)),
                "the bare {leader:?} leader must be a first-class chord row"
            );
        }
    }

    /// The hint bar merges the view rows behind the leader word they share
    /// and tells the view the user is in by its chord, so each view has one
    /// row, `Space` and its switch key, with a short name.
    #[test]
    fn each_view_has_one_space_row_with_a_short_name() {
        let rows: Vec<_> = view_switch_bindings().collect();
        assert_eq!(rows.len(), crate::app::View::ALL.len());
        for (kb, view) in rows.iter().zip(crate::app::View::ALL) {
            let key = view.switch_key();
            assert_eq!(kb.chord, Chord::Char(key), "{:?}", kb.keys);
            assert_eq!(kb.prefix, Some(' '), "{:?}", kb.keys);
            assert_eq!(kb.keys, format!("Space {key}"));
            assert!(!kb.short.is_empty(), "{:?} has no short name", kb.keys);
            assert!(kb.desc.contains(kb.short), "{:?}: {:?}", kb.keys, kb.short);
        }
    }

    /// The two leaders never cross-arm: while Space is pending, the g
    /// continuations do not fire, and vice versa. (The dispatch-time analogue
    /// of the view-switcher-on-Space decision.)
    #[test]
    fn only_the_system_family_leader_is_view_agnostic() {
        assert!(
            leader_is_view_agnostic('s'),
            "`s` carries config/log/activity"
        );
        for l in ['f', 'c', 'g', 't'] {
            assert!(
                !leader_is_view_agnostic(l),
                "family `{l}` must stay Mail-only"
            );
        }
    }

    #[test]
    fn leaders_do_not_cross_arm() {
        // Space pending -> the view-switch continuation `m` fires (Global),
        // but the list `g` continuation does NOT (strict prefix mode).
        assert_eq!(
            resolve(KeyCtx::Global, key('m'), Some(' '), &allow),
            Some(KeyAction::SwitchView)
        );
        assert_eq!(resolve(KeyCtx::List, key('g'), Some(' '), &allow), None);
        // g pending -> the list `g` continuation fires; the go-family global
        // jump `gm` fires; the Space view switch does NOT.
        assert_eq!(
            resolve(KeyCtx::List, key('g'), Some('g'), &allow),
            Some(KeyAction::ListTop)
        );
        assert_eq!(
            resolve(KeyCtx::Global, key('m'), Some('g'), &allow),
            Some(KeyAction::GoMailbox)
        );
        // Strict prefix: a flat key does not fire while a prefix is pending, so
        // `s` then `x` cannot send (the accidental-destructive case #0092
        // guards against); it is the sync family's own `sx`, which cancels
        // the running sync (PERSO-321).
        assert_eq!(
            resolve(KeyCtx::Global, key('x'), Some('s'), &allow),
            Some(KeyAction::CancelSync)
        );
        // Same in the Calendar pane context (#0034), which owns `gg`/`G` too.
        assert_eq!(resolve(KeyCtx::Calendar, key('g'), Some(' '), &allow), None);
        assert_eq!(
            resolve(KeyCtx::Calendar, key('g'), Some('g'), &allow),
            Some(KeyAction::CalendarTop)
        );
        // A bare Space with nothing pending arms the view leader (Manual).
        assert_eq!(
            resolve(KeyCtx::Global, key(' '), None, &allow),
            Some(KeyAction::Manual)
        );
        // A bare family leader with nothing pending arms its prefix.
        assert_eq!(
            resolve(KeyCtx::Global, key('s'), None, &allow),
            Some(KeyAction::ArmPrefix)
        );
    }

    /// The Normal-mode surface resolves through the table: representative keys
    /// map to the expected actions, proving dispatch is data-driven.
    #[test]
    fn resolve_dispatches_through_table() {
        // Global quit.
        assert_eq!(
            resolve(KeyCtx::Global, key('q'), None, &allow),
            Some(KeyAction::Quit)
        );
        // Message-context reply (flat `r`) is shared by every reading pane;
        // reply-all is the `ca` compose-family chord.
        assert_eq!(
            resolve(KeyCtx::Message, key('r'), None, &allow),
            Some(KeyAction::Reply)
        );
        assert_eq!(
            resolve(KeyCtx::Message, key('a'), Some('c'), &allow),
            Some(KeyAction::ReplyAll)
        );
        // The system family carries config/log opens (`sc`, `sf`), replacing
        // the old Ctrl+e / Ctrl+l flat keys.
        assert_eq!(
            resolve(KeyCtx::Global, key('c'), Some('s'), &allow),
            Some(KeyAction::OpenConfigFile)
        );
        // `e` opens the message in $EDITOR from any reading pane, and `Enter`
        // focuses the body pane instead (PERSO-92).
        assert_eq!(
            resolve(KeyCtx::Message, key('e'), None, &allow),
            Some(KeyAction::OpenEditor)
        );
        assert_eq!(
            resolve(
                KeyCtx::Message,
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                None,
                &allow
            ),
            Some(KeyAction::FocusBody)
        );
        // Leader: g pending, then g -> list top.
        assert_eq!(
            resolve(KeyCtx::List, key('g'), Some('g'), &allow),
            Some(KeyAction::ListTop)
        );
        // The family leaders arm from the Global context (bare g, nothing
        // pending, is the go-family leader).
        assert_eq!(
            resolve(KeyCtx::Global, key('g'), None, &allow),
            Some(KeyAction::ArmPrefix)
        );
        // The find-family search entry.
        assert_eq!(
            resolve(KeyCtx::Global, key('f'), Some('f'), &allow),
            Some(KeyAction::ServerSearch)
        );
    }

    /// `tt` opens the conversation overlay from any reading pane (#0008/#0092).
    #[test]
    fn thread_chord_resolves_in_the_message_context() {
        assert_eq!(
            resolve(KeyCtx::Message, key('t'), Some('t'), &allow),
            Some(KeyAction::OpenThread)
        );
    }

    /// The command palette opens on `:` and `Ctrl+p` from the Normal-mode
    /// surface (#0100).
    #[test]
    fn command_palette_opens_on_colon_and_ctrl_p() {
        assert_eq!(
            resolve(KeyCtx::Global, key(':'), None, &allow),
            Some(KeyAction::OpenPalette)
        );
        assert_eq!(
            resolve(KeyCtx::Global, ctrl('p'), None, &allow),
            Some(KeyAction::OpenPalette)
        );
    }

    /// The palette catalogue derives from `KEYMAP` (#0100): every entry is a
    /// runnable action, no action appears twice, and the non-runnable rows
    /// (leaders, view/digit jumps, the palette opener, hand-dispatched Manual)
    /// are held back.
    #[test]
    fn palette_actions_derive_from_the_keymap_without_duplicates() {
        let actions = palette_actions();
        assert!(!actions.is_empty(), "the palette must expose some actions");

        let mut seen: Vec<KeyAction> = Vec::new();
        for (action, label) in &actions {
            assert!(
                action.palette_runnable(),
                "{action:?} is not palette-runnable but was catalogued"
            );
            assert!(!label.is_empty(), "{action:?} has an empty palette label");
            assert!(
                !seen.contains(action),
                "{action:?} appears twice in the palette"
            );
            seen.push(*action);
        }

        // The held-back actions never leak into the catalogue.
        for excluded in [
            KeyAction::Manual,
            KeyAction::ArmPrefix,
            KeyAction::SwitchView,
            KeyAction::JumpMailbox,
            KeyAction::OpenPalette,
        ] {
            assert!(
                !actions.iter().any(|(a, _)| *a == excluded),
                "{excluded:?} must not be palette-runnable"
            );
        }

        // A representative message action is present exactly once, labelled by
        // its flat row (not the `cr` compose chord).
        let reply: Vec<_> = actions
            .iter()
            .filter(|(a, _)| *a == KeyAction::Reply)
            .collect();
        assert_eq!(reply.len(), 1, "Reply must be catalogued once");
        assert_eq!(reply[0].1, "Reply");
    }

    /// The list paging keys resolve in the List context: Ctrl+d / Ctrl+u
    /// half-page, PgDn / PgUp a full page, Home / End reuse the gg / G jumps.
    #[test]
    fn list_paging_chords_resolve_in_the_list_context() {
        let code = |c| KeyEvent::new(c, KeyModifiers::NONE);
        for (ev, want) in [
            (ctrl('d'), KeyAction::ListHalfDown),
            (ctrl('u'), KeyAction::ListHalfUp),
            (code(KeyCode::PageDown), KeyAction::ListPageDown),
            (code(KeyCode::PageUp), KeyAction::ListPageUp),
            (code(KeyCode::Home), KeyAction::ListTop),
            (code(KeyCode::End), KeyAction::ListBottom),
        ] {
            assert_eq!(
                resolve(KeyCtx::List, ev, None, &allow),
                Some(want),
                "{ev:?}"
            );
            // Nothing earlier in the dispatch order shadows them.
            assert_eq!(resolve(KeyCtx::Global, ev, None, &allow), None, "{ev:?}");
        }
        // An empty list leaves them inert like the other cursor keys.
        let non_empty_denied = |g: Guard| g != Guard::NonEmptyList;
        assert_eq!(
            resolve(KeyCtx::List, ctrl('d'), None, &non_empty_denied),
            None
        );
    }

    /// Guarded rows respect the live guard evaluation.
    #[test]
    fn resolve_respects_guards() {
        let deny_drafts = |g: Guard| g != Guard::DraftsOnly;
        // `ce` is guarded to Drafts; when the guard denies, it does not resolve.
        assert_eq!(
            resolve(KeyCtx::List, key('e'), Some('c'), &deny_drafts),
            None
        );
        // When allowed, it resolves.
        assert_eq!(
            resolve(KeyCtx::List, key('e'), Some('c'), &allow),
            Some(KeyAction::EditRecipients)
        );
    }
}
